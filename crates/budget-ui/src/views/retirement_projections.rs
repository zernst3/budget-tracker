//! Read-only "Projections" section of the Retirement goals card
//! (`docs/PORTFOLIO_REVIEW_REDESIGN.md` §7, stage 3).
//!
//! Every number comes from the server, computed in code from what the owner
//! entered (no AI). A blank cell shows "—" with what it needs in its tooltip,
//! and the missing-data list below names every input still to fill in. Uses
//! the existing card and table classes only.

use dioxus::prelude::*;

use crate::services::retirement_projections::{
    AgeDto, CellDto, ProjectionDto, get_retirement_projection,
};

/// The section. Re-fetches whenever `goals_saved` (a goals save) or
/// `profiles_saved` (an account profile save) changes.
#[component]
#[must_use]
pub fn ProjectionsSection(goals_saved: Signal<u32>, profiles_saved: Signal<u32>) -> Element {
    let data = use_resource(move || {
        let _ = (goals_saved(), profiles_saved());
        async move { get_retirement_projection().await }
    });
    rsx! {
        h3 { class: "account-card__title", style: "margin-top: 1.5rem;", "Projections" }
        p { class: "account-card__hint",
            "Computed in code from what you entered above, the latest saved account values and the "
            "ledger's average savings. Nothing is filled in for you: a blank cell (—) says what it "
            "needs when you hover over it. Withdrawals are a share of the balance at the time, so a "
            "market drop lowers income instead of running the balance down."
        }
        p { class: "account-card__hint",
            strong { "Best estimates, not predictions. " }
            "Returns, inflation, taxes and the rules can all change over the coming decades, so "
            "projected amounts are rounded (≈) to show the overall picture, not a precise forecast."
        }
        match &*data.read() {
            None => rsx! { p { class: "loading-text", "Computing projections…" } },
            Some(Err(e)) => rsx! {
                p { class: "account-card__error", role: "alert", "Could not compute projections: {e}" }
            },
            Some(Ok(dto)) => rsx! { ProjectionBody { dto: dto.clone() } },
        }
    }
}

#[component]
fn ProjectionBody(dto: ProjectionDto) -> Element {
    let base = dto.base_year.clone();
    rsx! {
        for line in dto.input_lines.iter() {
            p { key: "{line}", class: "text-muted", style: "margin: 0.25rem 0;", "{line}" }
        }
        if !dto.missing.is_empty() {
            p { class: "account-card__hint", style: "margin-bottom: 0.25rem;",
                strong { "Missing data. " }
                "Figures that need these are left blank:"
            }
            ul { class: "text-muted", style: "margin-top: 0;",
                for m in dto.missing.iter() {
                    li { key: "{m}", "{m}" }
                }
            }
        }
        for age in dto.ages.iter() {
            AgeSection { key: "{age.heading}", age: age.clone(), base: base.clone(), tax: dto.tax_entered }
        }
        h4 { style: "margin: 1rem 0 0.25rem;", "Years to target at today's savings" }
        p { class: "account-card__hint", style: "margin-top: 0;",
            "The first month the projected balance reaches the target, with the target rising by "
            "inflation each January."
        }
        div { class: "envelope-table-wrap",
            table { class: "envelope-table",
                thead {
                    tr {
                        th { "Target" }
                        for s in dto.scenario_labels.iter() {
                            th { key: "{s}", "{s}" }
                        }
                    }
                }
                tbody {
                    for row in dto.years_rows.iter() {
                        tr { key: "{row.label}",
                            td { "{row.label}" }
                            for (i, c) in row.cells.iter().enumerate() {
                                {cell_td(&format!("{}-{i}", row.label), c)}
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn AgeSection(age: AgeDto, base: String, tax: bool) -> Element {
    if let Some(note) = &age.not_entered {
        return rsx! {
            h4 { style: "margin: 1rem 0 0.25rem;", "{age.heading}: {note}" }
        };
    }
    let total_heading = if tax {
        format!("With other income, after tax ({base} $)")
    } else {
        format!("With other income, before tax ({base} $)")
    };
    let drop_basis = if tax { "after tax" } else { "before tax" };
    rsx! {
        h4 { style: "margin: 1rem 0 0.25rem;", "{age.heading}" }
        div { class: "envelope-table-wrap",
            table { class: "envelope-table",
                thead {
                    tr {
                        th { "Return" }
                        th { "Withdrawal (a year)" }
                        th { "Balance at this age" }
                        th { "Income a month (that year's $)" }
                        th { "Income a month ({base} $)" }
                        th { "After tax ({base} $)" }
                        th { "{total_heading}" }
                        th { "If 20% lower ({base} $, {drop_basis})" }
                        th { "If 30% lower ({base} $, {drop_basis})" }
                    }
                }
                tbody {
                    for (i, r) in age.income_rows.iter().enumerate() {
                        tr { key: "{r.scenario}-{i}",
                            td { "{r.scenario}" }
                            {cell_td("rate", &r.rate)}
                            {cell_td("balance", &r.balance)}
                            {cell_td("nominal", &r.nominal)}
                            {cell_td("real", &r.real)}
                            {cell_td("after-tax", &r.after_tax)}
                            {cell_td("total", &r.total)}
                            {cell_td("drop-20", &r.drop_20)}
                            {cell_td("drop-30", &r.drop_30)}
                        }
                    }
                }
            }
        }
        div { class: "envelope-table-wrap", style: "margin-top: 0.5rem;",
            table { class: "envelope-table",
                thead {
                    tr {
                        th { "Target" }
                        th { "Balance needed ({base} $)" }
                        th { "Balance needed (that year's $)" }
                        for s in age.scenario_labels.iter() {
                            th { key: "gap-{s}", "Gap, {s}" }
                        }
                    }
                }
                tbody {
                    for t in age.target_rows.iter() {
                        tr { key: "{t.label}",
                            td { "{t.label}" }
                            {cell_td("real", &t.real)}
                            {cell_td("nominal", &t.nominal)}
                            for (i, c) in t.gaps.iter().enumerate() {
                                {cell_td(&format!("gap-{i}"), c)}
                            }
                        }
                    }
                }
            }
        }
        div { class: "envelope-table-wrap", style: "margin-top: 0.5rem;",
            table { class: "envelope-table",
                thead {
                    tr {
                        th { "Monthly saving needed by this age" }
                        for s in age.scenario_labels.iter() {
                            th { key: "need-{s}", "{s}: total (extra beyond today)" }
                        }
                    }
                }
                tbody {
                    for t in age.target_rows.iter() {
                        tr { key: "need-{t.label}",
                            td { "{t.label}" }
                            for (i, (need, extra)) in t.needed.iter().zip(t.extra.iter()).enumerate() {
                                {need_td(i, need, extra)}
                            }
                        }
                    }
                }
            }
        }
        div { class: "envelope-table-wrap", style: "margin-top: 0.5rem;",
            table { class: "envelope-table",
                thead {
                    tr {
                        th { "Bridge (that year's $)" }
                        th { "Reachable" }
                        th { "Roth (partly)" }
                        th { "Locked" }
                        th { "Unknown access" }
                        th { "New savings (account unknown)" }
                    }
                }
                tbody {
                    for b in age.bridge_rows.iter() {
                        tr { key: "bridge-{b.scenario}",
                            td { "{b.scenario}" }
                            {cell_td("reachable", &b.reachable)}
                            {cell_td("partly", &b.partly)}
                            {cell_td("locked", &b.locked)}
                            {cell_td("unknown", &b.unknown)}
                            {cell_td("new", &b.new_savings)}
                        }
                    }
                }
            }
        }
        if !age.access.is_empty() {
            ul { class: "text-muted", style: "margin-top: 0.25rem;",
                for a in age.access.iter() {
                    li { key: "{a.label}", "{a.label}: {a.access}" }
                }
            }
        }
    }
}

fn cell_td(key: &str, c: &CellDto) -> Element {
    let note = c.note.clone().unwrap_or_default();
    rsx! {
        td { key: "{key}", title: "{note}",
            if c.note.is_some() {
                span { class: "text-muted", "{c.text}" }
            } else {
                "{c.text}"
            }
        }
    }
}

fn need_td(i: usize, need: &CellDto, extra: &CellDto) -> Element {
    if need.note.is_some() || extra.note.is_some() {
        return cell_td(&format!("need-{i}"), need);
    }
    rsx! {
        td { key: "need-{i}", "{need.text} ({extra.text})" }
    }
}
