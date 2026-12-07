//! Morgan Stanley & Brokerage Portfolio Intake panel (`RUST-DIOXUS-1`,
//! `SPIRIT-FILE-SIZE-1`).
//!
//! Two clean Propose -> 1-click Confirm workflows for `/portfolio`:
//! 1. **Replace Account Baseline** — paste CSV, Morgan Stanley Online table, or
//!    PDF holdings text -> review exact Added / Updated / Removed diff +
//!    preserved DRIP toggles + optional Cash Sweep update -> Confirm.
//! 2. **Paste Trade / Transfer Email** — paste buy / sell / DRIP / deposit /
//!    withdrawal confirmation -> Gemini extracts exact share & cash deltas ->
//!    review -> Confirm.

use dioxus::prelude::*;

use crate::services::portfolio_intake::{
    BaselineProposalDto, TradeProposalDto, apply_trade_confirmation, propose_account_baseline,
    propose_trade_confirmation,
};
use crate::services::portfolio_review::{
    AccountUploadDto, CashBalanceDto, PortfolioSnapshotDto, PositionDto, scan_portfolio_csv_folder,
    upload_account_positions, upsert_cash_balance,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum IntakeTab {
    Baseline,
    TradeEmail,
}

/// Props for [`PortfolioIntakePanel`].
#[derive(Props, Clone, PartialEq)]
pub struct PortfolioIntakePanelProps {
    /// Positions resource to restart on confirm.
    pub positions: Resource<Result<Vec<PositionDto>, ServerFnError>>,
    /// Cash balances resource to restart on confirm.
    pub balances: Resource<Result<Vec<CashBalanceDto>, ServerFnError>>,
    /// Priced snapshot resource to restart on confirm.
    pub snapshot: Resource<Result<PortfolioSnapshotDto, ServerFnError>>,
}

/// Morgan Stanley & Brokerage Intake panel (Propose -> 1-click Confirm).
#[component]
#[must_use]
pub fn PortfolioIntakePanel(props: PortfolioIntakePanelProps) -> Element {
    let mut tab = use_signal(|| IntakeTab::Baseline);
    let mut account_label = use_signal(|| "Morgan Stanley".to_owned());
    let mut account_type = use_signal(|| "investment".to_owned());
    let mut raw_text = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut message = use_signal(|| None::<Result<String, String>>);

    let mut baseline_proposal = use_signal(|| None::<BaselineProposalDto>);
    let mut apply_cash_with_baseline = use_signal(|| true);
    let mut trade_proposal = use_signal(|| None::<TradeProposalDto>);
    let mut file_input_key = use_signal(|| 1_u64);

    let positions_res = props.positions;
    let balances_res = props.balances;
    let snapshot_res = props.snapshot;

    let on_upload_csv_file = move |evt: FormEvent| {
        let files = evt.files();
        if files.is_empty() {
            return;
        }
        busy.set(true);
        message.set(None);
        baseline_proposal.set(None);
        let default_ty = account_type.read().clone();
        let default_acct = account_label.read().clone();
        let mut pos = positions_res;
        let mut bal = balances_res;
        let mut snap = snapshot_res;

        if files.len() == 1 {
            let Some(file) = files.into_iter().next() else {
                busy.set(false);
                return;
            };
            let filename = file.name();
            spawn(async move {
                match file.read_string().await {
                    Ok(content) if !content.trim().is_empty() => {
                        let (inst, mask) = budget_domain::account::detect_institution_and_mask(
                            &filename, &content,
                        );
                        if let Some(label) = budget_domain::account::format_institution_mask_label(
                            inst.as_deref(),
                            mask.as_deref(),
                        ) {
                            account_label.set(label);
                        }
                        raw_text.set(content);
                        tab.set(IntakeTab::Baseline);
                        let acct = account_label.read().clone();
                        let ty = account_type.read().clone();
                        let text = raw_text.read().clone();
                        match propose_account_baseline(acct, ty, text).await {
                            Ok(prop) => {
                                apply_cash_with_baseline.set(prop.proposed_cash_balance.is_some());
                                baseline_proposal.set(Some(prop));
                                message.set(Some(Ok(format!(
                                    "Loaded '{filename}' — review the diff below and click Confirm."
                                ))));
                            }
                            Err(e) => message.set(Some(Err(format!(
                                "Loaded '{filename}', but baseline preview failed: {e}"
                            )))),
                        }
                    }
                    Ok(_) => message.set(Some(Err(format!("'{filename}' is empty.")))),
                    Err(e) => message.set(Some(Err(format!("Could not read '{filename}': {e}")))),
                }
                let next_key = *file_input_key.read() + 1;
                file_input_key.set(next_key);
                busy.set(false);
            });
            return;
        }

        // Multi-file upload: parse & reconcile each selected CSV sequentially,
        // auto-detecting institution & 3–5 digit account mask per file so
        // holdings stay separated by account.
        spawn(async move {
            let mut uploaded_accounts: Vec<String> = Vec::new();
            let mut errors: Vec<String> = Vec::new();
            let mut files_ok = 0usize;

            for file in files {
                let filename = file.name();
                let content = match file.read_string().await {
                    Ok(c) if !c.trim().is_empty() => c,
                    Ok(_) => {
                        errors.push(format!("{filename}: empty file"));
                        continue;
                    }
                    Err(e) => {
                        errors.push(format!("{filename}: read error ({e})"));
                        continue;
                    }
                };

                let (inst, mask) =
                    budget_domain::account::detect_institution_and_mask(&filename, &content);
                let acct = budget_domain::account::format_institution_mask_label(
                    inst.as_deref(),
                    mask.as_deref(),
                )
                .unwrap_or_else(|| {
                    let stem = filename
                        .rsplit_once('.')
                        .map_or(filename.as_str(), |(s, _)| s)
                        .replace(['_', '-'], " ");
                    let trimmed = stem.trim();
                    if trimmed.is_empty() {
                        default_acct.clone()
                    } else {
                        trimmed.to_owned()
                    }
                });

                let prop = match propose_account_baseline(acct.clone(), default_ty.clone(), content)
                    .await
                {
                    Ok(p) => p,
                    Err(e) => {
                        errors.push(format!("{filename}: {e}"));
                        continue;
                    }
                };

                let payload = AccountUploadDto {
                    account_label: prop.account_label.clone(),
                    account_type: prop.account_type.clone(),
                    positions: prop.positions_to_upload,
                };
                match upload_account_positions(payload).await {
                    Ok(_) => {
                        if let Some(cash_str) = prop.proposed_cash_balance {
                            let cb = CashBalanceDto {
                                id: None,
                                account_label: prop.account_label.clone(),
                                balance: cash_str,
                                reserved: false,
                            };
                            if let Err(e) = upsert_cash_balance(cb).await {
                                errors.push(format!("{} cash: {e}", prop.account_label));
                            }
                        }
                        if !uploaded_accounts.contains(&prop.account_label) {
                            uploaded_accounts.push(prop.account_label);
                        }
                        files_ok += 1;
                    }
                    Err(e) => errors.push(format!("{filename}: {e}")),
                }
            }

            if files_ok > 0 {
                pos.restart();
                bal.restart();
                snap.restart();
            }

            let acct_summary = if uploaded_accounts.is_empty() {
                "none".to_owned()
            } else {
                uploaded_accounts.join(", ")
            };
            if errors.is_empty() {
                message.set(Some(Ok(format!(
                    "Uploaded {files_ok} CSV file(s) across [{acct_summary}]."
                ))));
            } else {
                message.set(Some(Err(format!(
                    "Uploaded {files_ok} CSV file(s) across [{acct_summary}]. Errors: {}",
                    errors.join(" | ")
                ))));
            }

            let next_key = *file_input_key.read() + 1;
            file_input_key.set(next_key);
            busy.set(false);
        });
    };

    let on_scan_folder = move |_| {
        if *busy.read() {
            return;
        }
        busy.set(true);
        message.set(Some(Ok("Scanning ./imports/portfolio/ folder…".to_owned())));
        let mut pos = positions_res;
        let mut snap = snapshot_res;
        spawn(async move {
            match scan_portfolio_csv_folder().await {
                Ok(r) => {
                    let accts = if r.accounts_updated.is_empty() {
                        "none".to_owned()
                    } else {
                        r.accounts_updated.join(", ")
                    };
                    let mut msg = format!(
                        "Scanned {}: {} file(s), updated [{}] ({} total holdings).",
                        r.folder, r.files_processed, accts, r.total_positions
                    );
                    if !r.errors.is_empty() {
                        msg.push_str(&format!(" Errors: {}", r.errors.join(" | ")));
                        message.set(Some(Err(msg)));
                    } else {
                        message.set(Some(Ok(msg)));
                    }
                    pos.restart();
                    snap.restart();
                }
                Err(e) => message.set(Some(Err(format!("Folder scan failed: {e}")))),
            }
            busy.set(false);
        });
    };

    let on_preview_baseline = move |_| {
        if *busy.read() {
            return;
        }
        busy.set(true);
        message.set(None);
        baseline_proposal.set(None);
        let acct = account_label.read().clone();
        let ty = account_type.read().clone();
        let text = raw_text.read().clone();
        spawn(async move {
            match propose_account_baseline(acct, ty, text).await {
                Ok(prop) => {
                    apply_cash_with_baseline.set(prop.proposed_cash_balance.is_some());
                    baseline_proposal.set(Some(prop));
                }
                Err(e) => message.set(Some(Err(e.to_string()))),
            }
            busy.set(false);
        });
    };

    let on_confirm_baseline = move |_| {
        if *busy.read() {
            return;
        }
        let Some(prop) = baseline_proposal.read().clone() else {
            return;
        };
        let include_cash = *apply_cash_with_baseline.read();
        busy.set(true);
        message.set(None);
        let mut pos = positions_res;
        let mut bal = balances_res;
        let mut snap = snapshot_res;
        spawn(async move {
            let payload = AccountUploadDto {
                account_label: prop.account_label.clone(),
                account_type: prop.account_type.clone(),
                positions: prop.positions_to_upload,
            };
            match upload_account_positions(payload).await {
                Ok(rows) => {
                    let mut cash_note = String::new();
                    if include_cash && let Some(cash_str) = prop.proposed_cash_balance {
                        let cb = CashBalanceDto {
                            id: None,
                            account_label: prop.account_label.clone(),
                            balance: cash_str.clone(),
                            reserved: false,
                        };
                        match upsert_cash_balance(cb).await {
                            Ok(_) => {
                                cash_note = format!(" Cash balance set to ${cash_str}.");
                            }
                            Err(e) => {
                                cash_note = format!(" (Cash update failed: {e})");
                            }
                        }
                    }
                    baseline_proposal.set(None);
                    raw_text.set(String::new());
                    message.set(Some(Ok(format!(
                        "Baseline replaced for {} ({} total portfolio holding(s)).{cash_note}",
                        prop.account_label,
                        rows.len()
                    ))));
                    pos.restart();
                    bal.restart();
                    snap.restart();
                }
                Err(e) => message.set(Some(Err(e.to_string()))),
            }
            busy.set(false);
        });
    };

    let on_propose_trade = move |_| {
        if *busy.read() {
            return;
        }
        busy.set(true);
        message.set(None);
        trade_proposal.set(None);
        let acct = account_label.read().clone();
        let ty = account_type.read().clone();
        let text = raw_text.read().clone();
        spawn(async move {
            match propose_trade_confirmation(acct, ty, text).await {
                Ok(prop) => trade_proposal.set(Some(prop)),
                Err(e) => message.set(Some(Err(e.to_string()))),
            }
            busy.set(false);
        });
    };

    let on_confirm_trade = move |_| {
        if *busy.read() {
            return;
        }
        let Some(prop) = trade_proposal.read().clone() else {
            return;
        };
        busy.set(true);
        message.set(None);
        let mut pos = positions_res;
        let mut bal = balances_res;
        let mut snap = snapshot_res;
        spawn(async move {
            match apply_trade_confirmation(
                prop.account_label,
                prop.account_type,
                prop.actions,
                prop.proposed_cash_balance,
            )
            .await
            {
                Ok(res) => {
                    trade_proposal.set(None);
                    raw_text.set(String::new());
                    message.set(Some(Ok(res.message)));
                    pos.restart();
                    bal.restart();
                    snap.restart();
                }
                Err(e) => message.set(Some(Err(e.to_string()))),
            }
            busy.set(false);
        });
    };

    let active_tab = *tab.read();

    rsx! {
        div { class: "upload-account-form",
            div { class: "pull-bar",
                label {
                    class: "pull-btn",
                    style: "cursor: pointer; display: inline-flex; align-items: center;",
                    "Upload Holdings CSV(s)"
                    input {
                        key: "{file_input_key}",
                        r#type: "file",
                        accept: ".csv,.txt",
                        multiple: true,
                        style: "display: none;",
                        disabled: *busy.read(),
                        onchange: on_upload_csv_file,
                    }
                }
                button {
                    class: "btn--ghost",
                    disabled: *busy.read(),
                    onclick: on_scan_folder,
                    "Scan Folder"
                }
                span { class: "pull-status",
                    "Upload one or more brokerage CSVs (auto-detects institution & 3–5 digit account mask from filename/header so per-account DRIP & holdings stay separated)."
                }
            }

            div { class: "intake-tabs",
                button {
                    class: if active_tab == IntakeTab::Baseline { "btn btn--primary" } else { "btn btn--ghost" },
                    onclick: move |_| {
                        tab.set(IntakeTab::Baseline);
                        trade_proposal.set(None);
                        message.set(None);
                    },
                    "Replace Account Baseline"
                }
                button {
                    class: if active_tab == IntakeTab::TradeEmail { "btn btn--primary" } else { "btn btn--ghost" },
                    onclick: move |_| {
                        tab.set(IntakeTab::TradeEmail);
                        baseline_proposal.set(None);
                        message.set(None);
                    },
                    "Paste Trade / Transfer Email"
                }
            }

            div { class: "upload-controls",
                label { r#for: "intake-account-label", "Account: " }
                input {
                    id: "intake-account-label",
                    r#type: "text",
                    placeholder: "Morgan Stanley",
                    value: "{account_label}",
                    disabled: *busy.read(),
                    oninput: move |e| account_label.set(e.value()),
                }
                label { r#for: "intake-account-type", "Type: " }
                select {
                    id: "intake-account-type",
                    value: "{account_type}",
                    disabled: *busy.read(),
                    onchange: move |e| account_type.set(e.value()),
                    option { value: "investment", "investment" }
                    option { value: "savings", "savings" }
                    option { value: "checking", "checking" }
                    option { value: "other", "other" }
                }
            }

            if active_tab == IntakeTab::Baseline {
                p { class: "upload-help",
                    "Paste a Morgan Stanley Online holdings table (tab-separated or CSV), PDF holdings text, or "
                    code { "TICKER, SHARES[, COST_BASIS]" }
                    " lines. Account numbers are stripped automatically; existing DRIP toggles are preserved."
                }
                textarea {
                    class: "upload-textarea",
                    rows: "6",
                    placeholder: "Symbol / CUSIP\tDescription\tQuantity\tPrice\tMarket Value\tTotal Cost\nVTI\tVanguard Total Stock\t125.5\t$285.00\t$35,767.50\t$30,100.00",
                    value: "{raw_text}",
                    disabled: *busy.read(),
                    oninput: move |e| raw_text.set(e.value()),
                }
                div { class: "intake-actions",
                    button {
                        class: "btn btn--primary",
                        disabled: *busy.read(),
                        onclick: on_preview_baseline,
                        if *busy.read() { "Parsing…" } else { "Preview Baseline Diff" }
                    }
                }

                if let Some(prop) = baseline_proposal.read().clone() {
                    div { class: "intake-proposal",
                        h3 { "Proposed Baseline Replacement — {prop.account_label}" }
                        p { class: "intake-summary", "{prop.summary}" }
                        table { class: "positions-table",
                            thead {
                                tr {
                                    th { "Change" }
                                    th { "Ticker" }
                                    th { "Before" }
                                    th { "After" }
                                    th { "Cost Basis" }
                                    th { "DRIP" }
                                }
                            }
                            tbody {
                                for row in prop.rows.iter() {
                                    tr { key: "diff-{row.ticker}",
                                        td { class: "intake-badge intake-badge--{row.status}", "{row.status}" }
                                        td { "{row.ticker}" }
                                        td { {row.old_shares.clone().unwrap_or_else(|| "—".to_owned())} }
                                        td { {row.new_shares.clone().unwrap_or_else(|| "—".to_owned())} }
                                        td { {row.new_cost_basis.clone().unwrap_or_else(|| "—".to_owned())} }
                                        td { {if row.drip_preserved { "Preserved" } else { "Off" }} }
                                    }
                                }
                            }
                        }
                        if let Some(cash) = prop.proposed_cash_balance.clone() {
                            label { class: "intake-checkbox",
                                input {
                                    r#type: "checkbox",
                                    checked: *apply_cash_with_baseline.read(),
                                    onchange: move |e| apply_cash_with_baseline.set(e.checked()),
                                }
                                span {
                                    " Also update {prop.account_label} cash balance to ${cash}"
                                    if let Some(cur) = prop.current_cash_balance.clone() {
                                        " (currently ${cur})"
                                    }
                                }
                            }
                        }
                        div { class: "intake-actions",
                            button {
                                class: "btn btn--primary",
                                disabled: *busy.read(),
                                onclick: on_confirm_baseline,
                                if *busy.read() { "Applying…" } else { "Confirm & Replace Baseline" }
                            }
                            button {
                                class: "btn btn--ghost",
                                onclick: move |_| baseline_proposal.set(None),
                                "Cancel"
                            }
                        }
                    }
                }
            } else {
                p { class: "upload-help",
                    "Paste a buy, sell, reinvested dividend (DRIP), deposit, or withdrawal confirmation email. Account numbers are scrubbed before Gemini parses exact share & cash deltas."
                }
                textarea {
                    class: "upload-textarea",
                    rows: "5",
                    placeholder: "e.g. Confirmation: Bought 12.5 shares of VTI for $3,500.00 in Morgan Stanley account.",
                    value: "{raw_text}",
                    disabled: *busy.read(),
                    oninput: move |e| raw_text.set(e.value()),
                }
                div { class: "intake-actions",
                    button {
                        class: "btn btn--primary",
                        disabled: *busy.read(),
                        onclick: on_propose_trade,
                        if *busy.read() { "Parsing with Gemini…" } else { "Parse Trade / Transfer" }
                    }
                }

                if let Some(prop) = trade_proposal.read().clone() {
                    div { class: "intake-proposal",
                        h3 { "Proposed Trade / Cash Update — {prop.account_label}" }
                        p { class: "intake-summary", "{prop.summary} (model: {prop.model_used})" }
                        for (wi, warn) in prop.warnings.iter().enumerate() {
                            p { key: "tw-{wi}", class: "error-text", "{warn}" }
                        }
                        if !prop.actions.is_empty() {
                            table { class: "positions-table",
                                thead {
                                    tr {
                                        th { "Action" }
                                        th { "Ticker" }
                                        th { "Shares Delta" }
                                        th { "Resulting Shares" }
                                        th { "Cash Delta" }
                                        th { "Note" }
                                    }
                                }
                                tbody {
                                    for (ai, act) in prop.actions.iter().enumerate() {
                                        tr { key: "act-{ai}",
                                            td { "{act.kind}" }
                                            td { {act.ticker.clone().unwrap_or_else(|| "—".to_owned())} }
                                            td { {act.shares_delta.clone().unwrap_or_else(|| "—".to_owned())} }
                                            td { {act.new_shares.clone().unwrap_or_else(|| "—".to_owned())} }
                                            td { {act.cash_delta.clone().unwrap_or_else(|| "—".to_owned())} }
                                            td { "{act.note}" }
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(new_cash) = prop.proposed_cash_balance.clone() {
                            p { class: "intake-summary",
                                "Account cash balance: "
                                {prop.current_cash_balance.clone().map_or_else(|| "$0".to_owned(), |c| format!("${c}"))}
                                " → ${new_cash}"
                            }
                        }
                        div { class: "intake-actions",
                            button {
                                class: "btn btn--primary",
                                disabled: *busy.read() || prop.actions.is_empty(),
                                onclick: on_confirm_trade,
                                if *busy.read() { "Applying…" } else { "Confirm & Apply Update" }
                            }
                            button {
                                class: "btn btn--ghost",
                                onclick: move |_| trade_proposal.set(None),
                                "Discard"
                            }
                        }
                    }
                }
            }

            {match &*message.read() {
                None => rsx! {},
                Some(Ok(msg)) => rsx! { p { class: "banner-ok", "{msg}" } },
                Some(Err(msg)) => rsx! { p { class: "error-text", "{msg}" } },
            }}
        }
    }
}
