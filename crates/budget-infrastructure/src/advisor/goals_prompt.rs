//! The goals part of the portfolio-review prompt
//! (`docs/PORTFOLIO_REVIEW_REDESIGN.md` §2, §3, §4, §7, §8; stage 4).
//!
//! Rendered only when the snapshot carries a
//! [`ReviewGoals`](budget_domain::review_goals::ReviewGoals) block. It gives
//! the model:
//! - the owner's withdrawal approach;
//! - what each cash bucket is for;
//! - the rounded projection figures, each citable only as `[fig:ID]`;
//! - what could not be computed;
//! - each account's access by retirement age;
//! - a fixed set of questions in place of open-ended "recommendations".
//!
//! Deterministic for a fixed snapshot: the text is hashed into `prompt_hash`.

use std::fmt::Write as _;

use budget_domain::retirement_projection::OtherIncomeStatus;
use budget_domain::review_goals::ReviewGoals;

/// The titles of the fixed answers, in order. The two age questions name the
/// ages computed; with none computed they ask generally.
#[must_use]
pub fn question_titles(goals: &ReviewGoals) -> Vec<String> {
    let mut titles = vec![SUMMARY_TITLE.to_owned()];
    match goals.retirement_ages.as_slice() {
        [] => titles.push("On track to retire?".to_owned()),
        ages => titles.extend(ages.iter().map(|a| format!("On track to retire at {a}?"))),
    }
    titles.extend(
        ["Biggest risk", "Top 3 levers", "Missing or estimated data"]
            .into_iter()
            .map(str::to_owned),
    );
    titles
}

/// The first fixed question: one paragraph tying today's market and news to
/// the goals, so the review opens with a summary instead of a list of headlines.
pub const SUMMARY_TITLE: &str = "Today's market and your goals";

/// Append the goals block and the fixed questions to `prompt`.
pub fn render_goals(prompt: &mut String, goals: &ReviewGoals) {
    render_rules(prompt, goals);
    render_figures(prompt, goals);
    render_accounts(prompt, goals);
    render_questions(prompt, goals);
}

/// The framing: estimates, the withdrawal approach, the buckets, the basis.
fn render_rules(prompt: &mut String, goals: &ReviewGoals) {
    prompt.push_str(
        "\n=== OWNER'S GOALS AND PROJECTIONS ===\n\
         These figures are best estimates for the overall picture, not \
         predictions: returns, inflation, taxes and the rules can all change \
         over the coming decades. Speak in rough terms and direction \
         (\"roughly on track\", \"short by about [fig:ID]\"), never with more \
         precision than the figures have.\n\n\
         How the owner withdraws in retirement: a variable percentage of \
         whatever the balance is at the time (the withdrawal figures below, a \
         year). The amount rises and falls with the market, so the balance is \
         never drawn down by a fixed amount. This is NOT the 4% rule: never \
         call it a \"safe withdrawal rate\" and never suggest a fixed-dollar \
         withdrawal.\n\n\
         What the cash is for:\n\
         - Reserved cash (reserved=true above) is the emergency fund. The \
         owner has set no target number of months for it, so do not call it \
         too small and do not recommend adding to it; you may state how many \
         months of spending it covers.\n\
         - The budget's cash-savings line is a sinking fund for a planned \
         purchase. It is not an emergency fund and not investable money. \
         Never recommend growing it as a safety measure.\n\
         - Income counts only once it has posted. A pending deposit is not \
         income.\n",
    );
    let basis = if goals.after_tax {
        "after the tax rate entered"
    } else {
        "BEFORE tax: no retirement tax rate was entered"
    };
    let base = goals
        .base_year
        .map_or_else(|| "the base year".to_owned(), |y| y.to_string());
    let _ = writeln!(
        prompt,
        "Income figures are {basis}. \"Base-year $\" means {base} dollars.\n"
    );
}

/// The citable figures and the ones that could not be computed.
fn render_figures(prompt: &mut String, goals: &ReviewGoals) {
    prompt.push_str(
        "-- figures (cite ONLY as [fig:ID]; never write the number yourself, \
         the app fills it in; never cite an id not listed here) --\n",
    );
    if goals.figures.is_empty() {
        prompt.push_str("  (none)\n");
    }
    for f in &goals.figures {
        let _ = writeln!(prompt, "  [fig:{}] {} = {}", f.id, f.label, f.display());
    }

    prompt.push_str(
        "\n-- not computed (answer \"not enough data\" for these and name what \
         is missing) --\n",
    );
    if goals.not_computed.is_empty() {
        prompt.push_str("  (none)\n");
    }
    for n in &goals.not_computed {
        let _ = writeln!(prompt, "  {}: {}", n.label, n.reason);
    }
}

/// Account access, other income, and estimated or left-out accounts.
fn render_accounts(prompt: &mut String, goals: &ReviewGoals) {
    prompt.push_str("\n-- account access by retirement age --\n");
    if goals.access.is_empty() {
        prompt.push_str("  (no ages computed)\n");
    }
    for a in &goals.access {
        let kind = a.account.kind.map_or(
            "kind not set",
            budget_domain::retirement::InvestmentAccountKind::label,
        );
        let _ = writeln!(
            prompt,
            "  at {age}: {label} ({kind}): {access}",
            age = a.age,
            label = a.account.label,
            access = a.account.access.describe(),
        );
    }

    prompt.push_str("\n-- other income in retirement --\n");
    if goals.other_income.is_empty() {
        prompt.push_str("  (none entered)\n");
    }
    for o in &goals.other_income {
        let status = match o.status {
            OtherIncomeStatus::Counted(m) => {
                format!("counted, {} a month (base-year $, untaxed)", m.as_decimal())
            }
            OtherIncomeStatus::MissingAmount => "to be counted, but no amount entered".to_owned(),
            OtherIncomeStatus::NotCounted => "not counted".to_owned(),
            OtherIncomeStatus::NotDecided => "not decided (not counted)".to_owned(),
        };
        let _ = writeln!(prompt, "  {}: {status}", o.source.label());
    }

    list(
        prompt,
        "estimated or partial account values",
        &goals.estimated_accounts,
    );
    list(
        prompt,
        "left out of the balance (not investment accounts)",
        &goals.not_investment_accounts,
    );
    list(
        prompt,
        "investment accounts with no saved value",
        &goals.accounts_without_value,
    );
}

/// The fixed questions, last.
fn render_questions(prompt: &mut String, goals: &ReviewGoals) {
    prompt.push_str(
        "\n=== ANSWER THESE QUESTIONS ===\n\
         Return exactly one recommendation per question below, in this order, \
         using the question as the title. In each rationale cite the figures \
         you rely on as [fig:ID]. Keep each answer to a few sentences and the \
         overall picture. When a question cannot be answered from the figures, \
         say \"not enough data\" and name what is missing. Never guess. Claims \
         are optional here: use them only for snapshot money figures as \
         described above.\n",
    );
    for (i, title) in question_titles(goals).iter().enumerate() {
        let what = match title.as_str() {
            SUMMARY_TITLE => {
                "one paragraph that sums up the review. Say whether the holdings \
                 moved up or down today, from the moves listed under MARKET \
                 CONTEXT (broad index funds among them show the market as a \
                 whole). Give the likely reasons ONLY from the news items, cited \
                 as [news:ID] or [market:ID] and worded as possible causes; when \
                 no item explains a move, say no news was found for it. Then say \
                 what it means for the retirement goals, citing [fig:ID]: one \
                 day or week of moves rarely changes the overall picture, so say \
                 so when that is the case"
            }
            "Biggest risk" => {
                "the single largest risk to the plan. Market news may be offered \
                 only as a possible cause"
            }
            "Top 3 levers" => {
                "the three changes with the most effect, ranked, one sentence \
                 each (e.g. saving more, retiring later, the withdrawal range, \
                 filling in missing profile data)"
            }
            "Missing or estimated data" => {
                "what is missing, estimated or not computed, and how it limits \
                 this review"
            }
            _ => {
                "yes, close or no, and roughly by how much, from the balance, \
                 target, gap and bridge figures for that age"
            }
        };
        let _ = writeln!(prompt, "  {n}. \"{title}\": {what}.", n = i + 1);
    }
}

fn list(prompt: &mut String, heading: &str, items: &[String]) {
    if items.is_empty() {
        return;
    }
    let _ = writeln!(prompt, "\n-- {heading} --\n  {}", items.join(", "));
}

#[cfg(test)]
mod tests;
