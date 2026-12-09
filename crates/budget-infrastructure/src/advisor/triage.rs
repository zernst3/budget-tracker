//! Gemini + deterministic offline auto-fill for the Pending Triage inbox
//! (`SPEC §7`, `BUDGET-TRANSFER-EXCLUDE-1`, `BUDGET-POINTS-INCOME-1`,
//! `BUDGET-PLAID-TOKEN-VAULT-1`, `ORCH-MODEL-TIERING-1`).
//!
//! Produces **suggestions only** — never mutates database state. The user
//! reviews the pre-filled drafts in `/pending` and confirms each row manually.
//!
//! ## Safety & Policy Guardrails
//!
//! Both live Gemini responses and offline heuristic suggestions pass through the
//! same deterministic validator ([`validate_and_normalize_suggestions`]):
//! - Every `transaction_id`, `category_id`, and `fund_id` is checked against the
//!   caller's real IDs (hallucinated IDs are stripped, never trusted).
//! - Ordinary everyday expenses default to `PayDirectly`.
//! - Rent / mortgage / housing payments are NEVER suggested for
//!   `SpreadOverMonths` or `PayFromSavings` even when large.
//! - Only large non-rent outflows (`>= $500` or `> 1.5x` a non-fixed category's
//!   monthly budget when `>= $200`) may be suggested for `SpreadOverMonths` or
//!   `PayFromSavings`.
//! - `PayFromSavings` requires a real fund with a positive balance (`> $0`);
//!   empty `$0` savings funds fall back to `SpreadOverMonths` (if a buffer fund
//!   exists) or `PayDirectly`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;

use budget_domain::auth::SecretVault;
use budget_domain::money::Money;
use budget_domain::portfolio::AdvisorError;

use super::gemini::{GEMINI_API_BASE, GEMINI_API_KEY_SECRET};
use super::wire::GeminiResponse;

/// Outflows at or above this exact dollar amount ($500.00) are eligible to be
/// flagged as large non-rent expenses for spreading or paying from savings.
const LARGE_EXPENSE_ABSOLUTE_THRESHOLD: i64 = 500;

/// Minimum dollar amount ($200.00) before a category-budget ratio (> 1.5x) can
/// flag a non-fixed expense as large.
const LARGE_EXPENSE_RELATIVE_FLOOR: i64 = 200;

/// Maximum pending rows sent in a single Gemini `generateContent` request so
/// large backlogs stay well within output-token limits.
const MAX_ROWS_PER_BATCH: usize = 50;

/// One pending transaction fed into the triage suggester.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriagePromptRow {
    /// Stable transaction id (UUID string).
    pub id: String,
    /// ISO `YYYY-MM-DD` transaction date.
    pub date: String,
    /// Exact signed amount (`Money`; negative = expense, positive = inflow).
    pub amount: Money,
    /// Scrubbed merchant/bank description.
    pub description: String,
    /// Deterministic transfer hint from Plaid/CSV ingestion.
    pub suggested_transfer: bool,
    /// Deterministic cashback/points income hint from Plaid/CSV ingestion.
    pub suggested_income: bool,
}

/// One user category available for triage assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriagePromptCategory {
    /// Stable category id (UUID string).
    pub id: String,
    /// Display name (e.g. `"Rent"`, `"Groceries"`, `"Other"`).
    pub name: String,
    /// `true` for fixed-bill categories (`CategoryGrp::Fixed`).
    pub is_fixed: bool,
    /// `true` for the single rolling `"Other"` bucket.
    pub is_rollover: bool,
    /// Monthly budgeted amount (exact `Money`).
    pub monthly_budget: Money,
}

/// One user fund available for `PayFromSavings` or `SpreadOverMonths`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriagePromptFund {
    /// Stable fund id (UUID string).
    pub id: String,
    /// Display name.
    pub name: String,
    /// `true` for buffer funds (valid for `SpreadOverMonths`).
    pub is_buffer: bool,
    /// Current exact fund balance (`Money`).
    pub balance: Money,
}

/// One user-confirmed or manually-corrected merchant classification learned
/// from the user's own settled transaction history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageLearnedExample {
    /// Scrubbed merchant/bank description.
    pub description: String,
    /// Confirmed category id (`None` for transfer / income).
    pub category_id: Option<String>,
    /// Confirmed category display name (`None` for transfer / income).
    pub category_name: Option<String>,
    /// Confirmed treatment label (`pay_directly`, `transfer`, `count_as_income`, `budgeted_income`).
    pub treatment: String,
}

/// One OPEN charge already in the ledger (a `Pending` row or an unmatched
/// `Expected` placeholder) that a closed pending-inbox row may settle
/// (`BUDGET-NO-DOUBLE-CHARGE-1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriagePromptOpenPending {
    /// Stable transaction id (UUID string).
    pub id: String,
    /// ISO `YYYY-MM-DD` date.
    pub date: String,
    /// Exact signed amount (`Money`; negative = expense).
    pub amount: Money,
    /// Scrubbed merchant / order description.
    pub description: String,
}

/// One validated closed-row -> open-charge match proposed by Gemini. SUGGESTION
/// ONLY: the UI pre-selects it and the user confirms on Triage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriagePendingMatch {
    /// The closed (settled) inbox row.
    pub transaction_id: String,
    /// The open charge (from the supplied open list) it most likely settles.
    pub matched_pending_id: String,
}

/// Suggestions plus validated pending-charge matches for one auto-fill run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TriageSuggestionBatch {
    /// Validated per-row category / treatment suggestions.
    pub suggestions: Vec<TriageSuggestion>,
    /// Validated, one-to-one closed -> open pending-charge matches.
    pub pending_matches: Vec<TriagePendingMatch>,
}

/// Normalize a scrubbed merchant/bank description into a stable matching key
/// so recurring charges with varying confirmation numbers or store numbers
/// (e.g. `"Zelle payment to Singing Teacher Conf# btd7i9"` vs
/// `"Zelle payment to Singing Teacher Conf# x9k2m1"`) match reliably.
#[must_use]
pub fn normalize_merchant_key(raw: &str) -> String {
    let lower = raw.to_ascii_lowercase();
    let without_conf = lower
        .split("conf#")
        .next()
        .unwrap_or(&lower)
        .split("ref#")
        .next()
        .unwrap_or(&lower);
    let cleaned = without_conf.replace("[redacted]", " ");
    let words: Vec<String> = cleaned
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty() && !tok.chars().all(|c| c.is_ascii_digit()))
        .map(str::to_owned)
        .collect();
    words.join(" ")
}

/// Normalized triage treatment suggested for a pending row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuggestedTreatment {
    /// Normal in-month expense (default).
    PayDirectly,
    /// Draw from a funded savings/surplus pool.
    PayFromSavings,
    /// Buffer-financed spread over N monthly installments.
    SpreadOverMonths,
    /// Credit card payment or internal account transfer (not an expense).
    Transfer,
    /// Cashback / points / unplanned income inflow (`IncomeKind::New`).
    CountAsIncome,
    /// Regular paycheck / budgeted payroll deposit (`IncomeKind::Budgeted`).
    BudgetedIncome,
}

/// One validated triage suggestion for a single pending transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageSuggestion {
    /// Target transaction id.
    pub transaction_id: String,
    /// Validated category id (`None` for `Transfer` / `CountAsIncome`, or when
    /// no confident category matched).
    pub category_id: Option<String>,
    /// Validated treatment choice.
    pub treatment: SuggestedTreatment,
    /// Validated fund id (set only for `PayFromSavings` / `SpreadOverMonths`).
    pub fund_id: Option<String>,
    /// Validated installment count (set only for `SpreadOverMonths`, `2..=12`).
    pub months: Option<i32>,
    /// Optional short suggested comment.
    pub comment: Option<String>,
    /// Short human-readable rationale displayed as a UI hint.
    pub reason: Option<String>,
}

/// Real Gemini-backed pending-triage suggester.
pub struct GeminiTriageSuggester {
    vault: Arc<dyn SecretVault>,
    model_id: String,
    http: reqwest::Client,
}

impl GeminiTriageSuggester {
    /// Construct a suggester reading its API key from `vault` at call time and
    /// targeting the config-resolved `model_id` (`ORCH-TRAINING-CUTOFF-1`).
    #[must_use]
    pub fn new(vault: Arc<dyn SecretVault>, model_id: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_mins(1))
            .build()
            .unwrap_or_default();
        Self {
            vault,
            model_id,
            http,
        }
    }

    /// Ask Gemini to suggest categories and treatments for `rows`, then apply
    /// deterministic Rust guardrails before returning.
    ///
    /// # Errors
    /// Returns [`AdvisorError`] on vault, network, HTTP, rate-limit, or JSON
    /// decode failure. Never includes the API key in any error string.
    pub async fn suggest(
        &self,
        rows: &[TriagePromptRow],
        categories: &[TriagePromptCategory],
        funds: &[TriagePromptFund],
    ) -> Result<Vec<TriageSuggestion>, AdvisorError> {
        self.suggest_with_history(rows, categories, funds, &[])
            .await
    }

    /// Ask Gemini to suggest categories and treatments for `rows`, grounded by
    /// the user's previously confirmed/manually-corrected merchant history, then
    /// apply deterministic Rust guardrails before returning.
    ///
    /// # Errors
    /// Returns [`AdvisorError`] on vault, network, HTTP, rate-limit, or JSON
    /// decode failure. Never includes the API key in any error string.
    pub async fn suggest_with_history(
        &self,
        rows: &[TriagePromptRow],
        categories: &[TriagePromptCategory],
        funds: &[TriagePromptFund],
        learned_examples: &[TriageLearnedExample],
    ) -> Result<Vec<TriageSuggestion>, AdvisorError> {
        Ok(self
            .suggest_with_pending(rows, categories, funds, learned_examples, &[])
            .await?
            .suggestions)
    }

    /// Like [`Self::suggest_with_history`], and additionally ask Gemini which of
    /// the user's OPEN charges (`open_pending`) each closed row settles. Every
    /// returned match is validated against the supplied ids and made one-to-one.
    ///
    /// # Errors
    /// Returns [`AdvisorError`] on vault, network, HTTP, rate-limit, or JSON
    /// decode failure. Never includes the API key in any error string.
    pub async fn suggest_with_pending(
        &self,
        rows: &[TriagePromptRow],
        categories: &[TriagePromptCategory],
        funds: &[TriagePromptFund],
        learned_examples: &[TriageLearnedExample],
        open_pending: &[TriagePromptOpenPending],
    ) -> Result<TriageSuggestionBatch, AdvisorError> {
        if rows.is_empty() {
            return Ok(TriageSuggestionBatch::default());
        }

        let api_key = self
            .vault
            .get_secret(GEMINI_API_KEY_SECRET)
            .await
            .map_err(|e| AdvisorError::SecretVault(e.to_string()))?;

        let mut out = TriageSuggestionBatch {
            suggestions: Vec::with_capacity(rows.len()),
            pending_matches: Vec::new(),
        };
        for batch in rows.chunks(MAX_ROWS_PER_BATCH) {
            let prompt =
                render_triage_prompt_full(batch, categories, funds, learned_examples, open_pending);
            let envelope = self.call_gemini_batch(&api_key, &prompt).await?;
            out.suggestions.extend(validate_and_normalize_suggestions(
                envelope.suggestions,
                batch,
                categories,
                funds,
            ));
            out.pending_matches
                .extend(
                    envelope
                        .pending_matches
                        .into_iter()
                        .map(|m| TriagePendingMatch {
                            transaction_id: m.transaction_id,
                            matched_pending_id: m.matched_pending_id,
                        }),
                );
        }
        // Validate across ALL batches so one open charge is never claimed twice.
        out.pending_matches = validate_pending_matches(out.pending_matches, rows, open_pending);
        Ok(out)
    }

    async fn call_gemini_batch(
        &self,
        api_key: &str,
        prompt: &str,
    ) -> Result<WireTriageEnvelope, AdvisorError> {
        let body = json!({
            "systemInstruction": { "parts": [{ "text": super::NO_FABRICATION_RULE }] },
            "contents": [{
                "parts": [{ "text": prompt }]
            }],
            "generationConfig": {
                "responseMimeType": "application/json",
                "responseSchema": triage_response_schema(),
            }
        });

        let url = format!(
            "{base}/{model}:generateContent",
            base = GEMINI_API_BASE,
            model = self.model_id,
        );
        let raw_body = super::post_gemini_json_with_retry(
            &self.http,
            &url,
            api_key,
            &self.model_id,
            "triage",
            &body,
        )
        .await?;
        parse_triage_gemini_envelope(&raw_body)
    }
}

/// Keep only matches whose closed row is one of `rows`, whose open charge is one
/// of `open_pending`, that are not self-matches, and that are one-to-one (first
/// claim wins). Gemini can hallucinate ids; nothing unvalidated reaches the UI.
#[must_use]
pub fn validate_pending_matches(
    raw: Vec<TriagePendingMatch>,
    rows: &[TriagePromptRow],
    open_pending: &[TriagePromptOpenPending],
) -> Vec<TriagePendingMatch> {
    let row_ids: HashSet<&str> = rows.iter().map(|r| r.id.as_str()).collect();
    let open_ids: HashSet<&str> = open_pending.iter().map(|p| p.id.as_str()).collect();
    let mut used_rows: HashSet<String> = HashSet::new();
    let mut used_open: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for m in raw {
        let row = m.transaction_id.trim().to_owned();
        let open = m.matched_pending_id.trim().to_owned();
        if row == open
            || !row_ids.contains(row.as_str())
            || !open_ids.contains(open.as_str())
            || used_rows.contains(&row)
            || used_open.contains(&open)
        {
            continue;
        }
        used_rows.insert(row.clone());
        used_open.insert(open.clone());
        out.push(TriagePendingMatch {
            transaction_id: row,
            matched_pending_id: open,
        });
    }
    out
}

/// Wire shape returned inside Gemini's structured JSON output.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct WireTriageEnvelope {
    #[serde(default)]
    pub(crate) suggestions: Vec<WireTriageSuggestion>,
    /// Optional closed -> open pending-charge matches (absent when no open
    /// charges were supplied).
    #[serde(default)]
    pub(crate) pending_matches: Vec<WirePendingMatch>,
}

/// One wire pending-charge match emitted by Gemini.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct WirePendingMatch {
    pub(crate) transaction_id: String,
    pub(crate) matched_pending_id: String,
}

/// One wire suggestion entry emitted by Gemini.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct WireTriageSuggestion {
    pub(crate) transaction_id: String,
    #[serde(default)]
    pub(crate) category_id: Option<String>,
    pub(crate) treatment: String,
    #[serde(default)]
    pub(crate) fund_id: Option<String>,
    #[serde(default)]
    pub(crate) months: Option<i32>,
    #[serde(default)]
    pub(crate) comment: Option<String>,
    #[serde(default)]
    pub(crate) reason: Option<String>,
}

/// Structured JSON schema sent to Gemini's `generationConfig.responseSchema`.
#[must_use]
fn triage_response_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "suggestions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "transaction_id": { "type": "string" },
                        "category_id": {
                            "type": "string",
                            "description": "Exact category id from the CATEGORIES list. Omit for transfer, count_as_income, or budgeted_income."
                        },
                        "treatment": {
                            "type": "string",
                            "enum": [
                                "pay_directly",
                                "pay_from_savings",
                                "spread_over_months",
                                "transfer",
                                "count_as_income",
                                "budgeted_income"
                            ]
                        },
                        "fund_id": {
                            "type": "string",
                            "description": "Exact fund id from FUNDS. Required for pay_from_savings (positive balance) or spread_over_months (buffer fund)."
                        },
                        "months": {
                            "type": "integer",
                            "description": "Installment count (2-12) when treatment is spread_over_months."
                        },
                        "comment": {
                            "type": "string",
                            "description": "Optional short human-readable note (empty or omitted if description is already clear)."
                        },
                        "reason": {
                            "type": "string",
                            "description": "One short sentence explaining the classification (especially why a large non-rent purchase is flagged to spread or pay from savings)."
                        }
                    },
                    "required": ["transaction_id", "treatment"]
                }
            },
            "pending_matches": {
                "type": "array",
                "description": "For CLOSED pending transactions that settle one of the OPEN PENDING CHARGES, the pair of ids. Omit rows with no confident match.",
                "items": {
                    "type": "object",
                    "properties": {
                        "transaction_id": {
                            "type": "string",
                            "description": "transaction_id from PENDING TRANSACTIONS."
                        },
                        "matched_pending_id": {
                            "type": "string",
                            "description": "Exact id from OPEN PENDING CHARGES."
                        }
                    },
                    "required": ["transaction_id", "matched_pending_id"]
                }
            }
        },
        "required": ["suggestions"]
    })
}

/// Render the grounding prompt for a batch of pending transactions.
#[must_use]
pub fn render_triage_prompt(
    rows: &[TriagePromptRow],
    categories: &[TriagePromptCategory],
    funds: &[TriagePromptFund],
) -> String {
    render_triage_prompt_with_history(rows, categories, funds, &[])
}

/// Render the grounding prompt for a batch of pending transactions, including
/// user-confirmed merchant history so past manual corrections guide future
/// categorizations.
#[must_use]
pub fn render_triage_prompt_with_history(
    rows: &[TriagePromptRow],
    categories: &[TriagePromptCategory],
    funds: &[TriagePromptFund],
    learned_examples: &[TriageLearnedExample],
) -> String {
    render_triage_prompt_full(rows, categories, funds, learned_examples, &[])
}

/// Render the full grounding prompt: categories, learned history, funds, the
/// pending batch, and (when non-empty) the user's OPEN pending charges so Gemini
/// can say which open charge each closed row settles (`BUDGET-NO-DOUBLE-CHARGE-1`).
#[must_use]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub fn render_triage_prompt_full(
    rows: &[TriagePromptRow],
    categories: &[TriagePromptCategory],
    funds: &[TriagePromptFund],
    learned_examples: &[TriageLearnedExample],
    open_pending: &[TriagePromptOpenPending],
) -> String {
    let mut out = String::new();
    out.push_str(
        "You are a personal budget triage assistant. Classify each pending bank/card \
         transaction into the user's exact category and treatment.\n\
         Rules:\n\
         1. Default treatment is `pay_directly` for ordinary expenses.\n\
         2. Use `transfer` ONLY for credit-card payments, autopay payoffs, or internal \
            transfers between the user's own accounts (leave category_id empty).\n\
         3. Use `budgeted_income` ONLY for regular employer paychecks / payroll direct \
            deposits (positive inflows; leave category_id empty) so they reconcile \
            against expected income without double-counting.\n\
         4. Use `count_as_income` for cashback, credit-card rewards/points redemptions, \
            interest, or unplanned positive inflows (leave category_id empty).\n\
         5. For LARGE one-off non-rent expenses (typically >= $500 or well above the \
            category's monthly budget), consider:\n\
            - `pay_from_savings` if a matching non-buffer savings fund in FUNDS has \
              balance > 0 that covers it; OR\n\
            - `spread_over_months` (2-6 months, using a buffer fund with is_buffer=true) \
              when it looks like a big discretionary/equipment/travel/furniture purchase.\n\
         6. NEVER suggest `spread_over_months` or `pay_from_savings` for Rent, Mortgage, \
            HOA, or regular fixed housing bills — those MUST be `pay_directly`.\n\
         7. Only use exact IDs from CATEGORIES and FUNDS. Never invent IDs.\n\
         8. HIGHEST PRIORITY: If a pending transaction matches a merchant/payee in \
            LEARNED MERCHANT HISTORY below, follow the user's confirmed category and \
            treatment unless the amount clearly indicates a different one-off event.\n\
         9. Keep `reason` under 100 characters.\n\n",
    );

    out.push_str("=== CATEGORIES ===\n");
    for cat in categories {
        let _ = writeln!(
            out,
            "- id={} name=\"{}\" fixed={} rollover={} monthly_budget={}",
            cat.id,
            sanitize_prompt_field(&cat.name),
            cat.is_fixed,
            cat.is_rollover,
            cat.monthly_budget.as_decimal()
        );
    }

    if !learned_examples.is_empty() {
        out.push_str("\n=== LEARNED MERCHANT HISTORY (USER-CONFIRMED) ===\n");
        for ex in learned_examples {
            let cat_str = ex
                .category_name
                .as_deref()
                .map_or("(none)".to_owned(), sanitize_prompt_field);
            let cat_id_str = ex.category_id.as_deref().unwrap_or("none");
            let _ = writeln!(
                out,
                "- merchant=\"{}\" -> category=\"{}\" (id={}) treatment={}",
                sanitize_prompt_field(&ex.description),
                cat_str,
                cat_id_str,
                ex.treatment
            );
        }
    }

    out.push_str("\n=== FUNDS ===\n");
    if funds.is_empty() {
        out.push_str("(none)\n");
    } else {
        for fund in funds {
            let _ = writeln!(
                out,
                "- id={} name=\"{}\" is_buffer={} balance={}",
                fund.id,
                sanitize_prompt_field(&fund.name),
                fund.is_buffer,
                fund.balance.as_decimal()
            );
        }
    }

    out.push_str("\n=== PENDING TRANSACTIONS ===\n");
    for row in rows {
        let _ = writeln!(
            out,
            "- transaction_id={} date={} amount={} description=\"{}\" hint_transfer={} hint_income={}",
            row.id,
            row.date,
            row.amount.as_decimal(),
            sanitize_prompt_field(&row.description),
            row.suggested_transfer,
            row.suggested_income
        );
    }

    if !open_pending.is_empty() {
        out.push_str(
            "\n=== OPEN PENDING CHARGES (ALREADY IN THE LEDGER) ===\n\
             These purchases were recorded before they posted. A CLOSED row above that is \
             the posted version of one of them goes in `pending_matches` as \
             {transaction_id, matched_pending_id}, so it is counted exactly once. Match on \
             the same merchant/order, a close amount (tips and fuel holds can change it), \
             and a date up to ~2 weeks earlier. Only use ids listed here; each open charge \
             matches at most one row; omit rows with no confident match.\n",
        );
        for p in open_pending {
            let _ = writeln!(
                out,
                "- id={} date={} amount={} description=\"{}\"",
                p.id,
                p.date,
                p.amount.as_decimal(),
                sanitize_prompt_field(&p.description)
            );
        }
    }

    out
}

fn sanitize_prompt_field(raw: &str) -> String {
    raw.chars()
        .map(|c| match c {
            '"' => '\'',
            '\r' | '\n' => ' ',
            _ => c,
        })
        .collect()
}

/// Parse a raw Gemini `generateContent` JSON body into wire triage suggestions,
/// skipping any `thought: true` reasoning parts.
///
/// # Errors
/// Returns [`AdvisorError::Parse`] if the envelope or inner JSON is malformed.
#[cfg(test)]
pub(crate) fn parse_triage_gemini_response(
    raw_body: &str,
) -> Result<Vec<WireTriageSuggestion>, AdvisorError> {
    Ok(parse_triage_gemini_envelope(raw_body)?.suggestions)
}

/// Parse a raw Gemini `generateContent` JSON body into the full wire envelope
/// (suggestions + optional pending matches), skipping `thought: true` parts.
///
/// # Errors
/// Returns [`AdvisorError::Parse`] if the envelope or inner JSON is malformed.
pub(crate) fn parse_triage_gemini_envelope(
    raw_body: &str,
) -> Result<WireTriageEnvelope, AdvisorError> {
    let envelope: GeminiResponse = serde_json::from_str(raw_body)
        .map_err(|e| AdvisorError::Parse(format!("gemini triage envelope decode failed: {e}")))?;

    let candidate = envelope.candidates.into_iter().next().ok_or_else(|| {
        AdvisorError::Parse("gemini triage response had no candidates".to_owned())
    })?;

    let text: String = candidate
        .content
        .parts
        .into_iter()
        .filter(|part| !part.thought && !part.text.trim().is_empty())
        .map(|part| part.text)
        .collect::<String>();

    if text.trim().is_empty() {
        return Err(AdvisorError::Parse(
            "gemini triage response contained no non-thought text part".to_owned(),
        ));
    }

    serde_json::from_str(&text)
        .map_err(|e| AdvisorError::Parse(format!("gemini triage JSON decode failed: {e}")))
}

/// Deterministic offline heuristic suggester used under `AI_MODE=mock` (and
/// unit tests). Passes through the exact same guardrail validator as live Gemini.
#[must_use]
pub fn suggest_triage_heuristic(
    rows: &[TriagePromptRow],
    categories: &[TriagePromptCategory],
    funds: &[TriagePromptFund],
) -> Vec<TriageSuggestion> {
    suggest_triage_heuristic_with_history(rows, categories, funds, &[])
}

/// Deterministic offline heuristic suggester grounded by the user's confirmed
/// merchant history (`TriageLearnedExample`).
#[must_use]
pub fn suggest_triage_heuristic_with_history(
    rows: &[TriagePromptRow],
    categories: &[TriagePromptCategory],
    funds: &[TriagePromptFund],
    learned_examples: &[TriageLearnedExample],
) -> Vec<TriageSuggestion> {
    let mut learned_map: HashMap<String, &TriageLearnedExample> = HashMap::new();
    for ex in learned_examples {
        let key = normalize_merchant_key(&ex.description);
        if !key.is_empty() {
            learned_map.entry(key).or_insert(ex);
        }
    }
    let wire: Vec<WireTriageSuggestion> = rows
        .iter()
        .map(|row| {
            let key = normalize_merchant_key(&row.description);
            if let Some(ex) = learned_map.get(&key) {
                return WireTriageSuggestion {
                    transaction_id: row.id.clone(),
                    category_id: ex.category_id.clone(),
                    treatment: ex.treatment.clone(),
                    fund_id: None,
                    months: None,
                    comment: None,
                    reason: Some("Matched your previous category for this merchant".to_owned()),
                };
            }
            heuristic_for_row(row, categories, funds)
        })
        .collect();
    validate_and_normalize_suggestions(wire, rows, categories, funds)
}

fn heuristic_for_row(
    row: &TriagePromptRow,
    categories: &[TriagePromptCategory],
    funds: &[TriagePromptFund],
) -> WireTriageSuggestion {
    if row.suggested_transfer || looks_like_transfer(&row.description) {
        return WireTriageSuggestion {
            transaction_id: row.id.clone(),
            category_id: None,
            treatment: "transfer".to_owned(),
            fund_id: None,
            months: None,
            comment: None,
            reason: Some("Looks like a card payment or internal transfer".to_owned()),
        };
    }

    if row.amount.is_positive() && looks_like_payroll(&row.description) {
        return WireTriageSuggestion {
            transaction_id: row.id.clone(),
            category_id: None,
            treatment: "budgeted_income".to_owned(),
            fund_id: None,
            months: None,
            comment: None,
            reason: Some(
                "Looks like a regular paycheck (reconciles against budgeted income)".to_owned(),
            ),
        };
    }

    if row.amount.is_positive() && (row.suggested_income || looks_like_income(&row.description)) {
        return WireTriageSuggestion {
            transaction_id: row.id.clone(),
            category_id: None,
            treatment: "count_as_income".to_owned(),
            fund_id: None,
            months: None,
            comment: None,
            reason: Some("Looks like cashback, rewards, or unplanned income".to_owned()),
        };
    }

    let matched_cat = match_category_heuristic(&row.description, categories);
    let cat_id = matched_cat.map(|c| c.id.clone());
    let abs_amount = row.amount.as_decimal().abs();

    // Large non-rent outflows can be proposed as PayFromSavings (if a funded
    // savings pool exists) or SpreadOverMonths (if a buffer fund exists).
    if row.amount.is_negative()
        && !is_rent_or_housing(matched_cat, &row.description)
        && is_large_expense(abs_amount, matched_cat)
    {
        if let Some(fund) = find_funded_savings(funds, abs_amount) {
            return WireTriageSuggestion {
                transaction_id: row.id.clone(),
                category_id: cat_id,
                treatment: "pay_from_savings".to_owned(),
                fund_id: Some(fund.id.clone()),
                months: None,
                comment: None,
                reason: Some(format!(
                    "Large non-rent expense — funded savings '{}' can cover it",
                    fund.name
                )),
            };
        }
        if let Some(buffer) = funds.iter().find(|f| f.is_buffer) {
            let months = default_spread_months(abs_amount);
            return WireTriageSuggestion {
                transaction_id: row.id.clone(),
                category_id: cat_id,
                treatment: "spread_over_months".to_owned(),
                fund_id: Some(buffer.id.clone()),
                months: Some(months),
                comment: None,
                reason: Some(format!(
                    "Large non-rent expense — consider spreading over {months} months"
                )),
            };
        }
    }

    let reason = matched_cat.map_or_else(
        || Some("Ordinary expense (default: pay directly)".to_owned()),
        |c| Some(format!("Matched category '{}' (pay directly)", c.name)),
    );
    WireTriageSuggestion {
        transaction_id: row.id.clone(),
        category_id: cat_id,
        treatment: "pay_directly".to_owned(),
        fund_id: None,
        months: None,
        comment: None,
        reason,
    }
}

/// Deterministic Rust guardrails applied to BOTH live Gemini output and offline
/// heuristics. Ensures every ID exists, enforces rent/large-expense policies,
/// and never suggests drawing from an empty `$0` fund.
#[must_use]
pub(crate) fn validate_and_normalize_suggestions(
    raw: Vec<WireTriageSuggestion>,
    rows: &[TriagePromptRow],
    categories: &[TriagePromptCategory],
    funds: &[TriagePromptFund],
) -> Vec<TriageSuggestion> {
    let row_by_id: HashMap<&str, &TriagePromptRow> =
        rows.iter().map(|r| (r.id.as_str(), r)).collect();
    let cat_by_id: HashMap<&str, &TriagePromptCategory> =
        categories.iter().map(|c| (c.id.as_str(), c)).collect();
    let fund_by_id: HashMap<&str, &TriagePromptFund> =
        funds.iter().map(|f| (f.id.as_str(), f)).collect();

    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(rows.len());

    for item in raw {
        let Some(row) = row_by_id.get(item.transaction_id.as_str()).copied() else {
            continue;
        };
        if !seen.insert(item.transaction_id.clone()) {
            continue;
        }

        out.push(normalize_one(item, row, &cat_by_id, &fund_by_id, funds));
    }

    out
}

fn normalize_one(
    item: WireTriageSuggestion,
    row: &TriagePromptRow,
    cat_by_id: &HashMap<&str, &TriagePromptCategory>,
    fund_by_id: &HashMap<&str, &TriagePromptFund>,
    funds: &[TriagePromptFund],
) -> TriageSuggestion {
    let mut treatment = parse_treatment(&item.treatment);
    let category = item
        .category_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|id| cat_by_id.get(id).copied());
    let mut reason = item
        .reason
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let comment = item
        .comment
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    // Both income treatments require strictly positive inflows (> $0).
    if matches!(
        treatment,
        SuggestedTreatment::CountAsIncome | SuggestedTreatment::BudgetedIncome
    ) && !row.amount.is_positive()
    {
        treatment = SuggestedTreatment::PayDirectly;
        reason = Some("Non-positive row — defaulted to pay directly".to_owned());
    }

    // Transfers and income carry no category or fund.
    if matches!(
        treatment,
        SuggestedTreatment::Transfer
            | SuggestedTreatment::CountAsIncome
            | SuggestedTreatment::BudgetedIncome
    ) {
        return TriageSuggestion {
            transaction_id: row.id.clone(),
            category_id: None,
            treatment,
            fund_id: None,
            months: None,
            comment,
            reason,
        };
    }

    let abs_amount = row.amount.as_decimal().abs();

    // Guard 1: Non-outflows cannot be spread or paid from savings.
    if !row.amount.is_negative()
        && matches!(
            treatment,
            SuggestedTreatment::PayFromSavings | SuggestedTreatment::SpreadOverMonths
        )
    {
        treatment = SuggestedTreatment::PayDirectly;
        reason = Some("Non-outflow transaction — paid directly".to_owned());
    }

    // Guard 2: Rent / mortgage / fixed housing bills NEVER spread or draw savings.
    if matches!(
        treatment,
        SuggestedTreatment::PayFromSavings | SuggestedTreatment::SpreadOverMonths
    ) && is_rent_or_housing(category, &row.description)
    {
        treatment = SuggestedTreatment::PayDirectly;
        reason = Some("Regular housing/rent expense — paid directly".to_owned());
    }

    // Guard 3: Everyday small or regular fixed bills default back to PayDirectly.
    if matches!(
        treatment,
        SuggestedTreatment::PayFromSavings | SuggestedTreatment::SpreadOverMonths
    ) && !is_large_expense(abs_amount, category)
    {
        treatment = SuggestedTreatment::PayDirectly;
        reason = Some("Everyday or budgeted fixed expense — paid directly".to_owned());
    }

    // Guard 4: Validate fund targets against real user funds & balances.
    let (treatment, fund_id, months, reason) = normalize_fund_treatment(
        treatment,
        item.fund_id.as_deref(),
        item.months,
        abs_amount,
        fund_by_id,
        funds,
        reason,
    );

    TriageSuggestion {
        transaction_id: row.id.clone(),
        category_id: category.map(|c| c.id.clone()),
        treatment,
        fund_id,
        months,
        comment,
        reason,
    }
}

/// Guard 4: validate `PayFromSavings` (non-buffer fund with balance >= expense)
/// and `SpreadOverMonths` (buffer fund + clamped months).
fn normalize_fund_treatment(
    treatment: SuggestedTreatment,
    raw_fund_id: Option<&str>,
    raw_months: Option<i32>,
    abs_amount: Decimal,
    fund_by_id: &HashMap<&str, &TriagePromptFund>,
    funds: &[TriagePromptFund],
    reason: Option<String>,
) -> (
    SuggestedTreatment,
    Option<String>,
    Option<i32>,
    Option<String>,
) {
    match treatment {
        SuggestedTreatment::PayFromSavings => {
            // Never draw a buffer fund as PayFromSavings (BUDGET-BUFFER-UNTRACKED-1)
            // and require the savings pool to actually cover the purchase.
            let valid_fund = raw_fund_id
                .map(str::trim)
                .and_then(|id| fund_by_id.get(id).copied())
                .filter(|f| !f.is_buffer && f.balance.as_decimal() >= abs_amount)
                .or_else(|| find_funded_savings(funds, abs_amount));

            if let Some(f) = valid_fund {
                (
                    SuggestedTreatment::PayFromSavings,
                    Some(f.id.clone()),
                    None,
                    reason,
                )
            } else if let Some(buf) = funds.iter().find(|f| f.is_buffer) {
                let m = default_spread_months(abs_amount);
                (
                    SuggestedTreatment::SpreadOverMonths,
                    Some(buf.id.clone()),
                    Some(m),
                    Some(format!(
                        "Large non-rent expense (no sufficiently funded savings pool) — consider spreading over {m} months"
                    )),
                )
            } else {
                (
                    SuggestedTreatment::PayDirectly,
                    None,
                    None,
                    Some(
                        "Large non-rent expense (no funded savings or buffer fund available)"
                            .to_owned(),
                    ),
                )
            }
        }
        SuggestedTreatment::SpreadOverMonths => {
            let valid_buffer = raw_fund_id
                .map(str::trim)
                .and_then(|id| fund_by_id.get(id).copied())
                .filter(|f| f.is_buffer)
                .or_else(|| funds.iter().find(|f| f.is_buffer));

            if let Some(buf) = valid_buffer {
                let m = raw_months
                    .unwrap_or_else(|| default_spread_months(abs_amount))
                    .clamp(2, 12);
                (
                    SuggestedTreatment::SpreadOverMonths,
                    Some(buf.id.clone()),
                    Some(m),
                    reason,
                )
            } else {
                (
                    SuggestedTreatment::PayDirectly,
                    None,
                    None,
                    Some("Large non-rent expense (no buffer fund configured)".to_owned()),
                )
            }
        }
        other => (other, None, None, reason),
    }
}

fn parse_treatment(raw: &str) -> SuggestedTreatment {
    match raw.trim().to_ascii_lowercase().as_str() {
        "pay_from_savings" | "savings" => SuggestedTreatment::PayFromSavings,
        "spread_over_months" | "spread" => SuggestedTreatment::SpreadOverMonths,
        "transfer" => SuggestedTreatment::Transfer,
        "count_as_income" | "income" => SuggestedTreatment::CountAsIncome,
        "budgeted_income" | "paycheck" => SuggestedTreatment::BudgetedIncome,
        _ => SuggestedTreatment::PayDirectly,
    }
}

fn is_large_expense(abs_amount: Decimal, category: Option<&TriagePromptCategory>) -> bool {
    // A regular fixed bill within its monthly budget (e.g. $700 car payment or
    // insurance) is an expected bill, not an irregular large purchase to spread.
    if let Some(cat) = category
        && cat.is_fixed
        && abs_amount <= cat.monthly_budget.as_decimal()
    {
        return false;
    }
    if abs_amount >= Decimal::from(LARGE_EXPENSE_ABSOLUTE_THRESHOLD) {
        return true;
    }
    if abs_amount < Decimal::from(LARGE_EXPENSE_RELATIVE_FLOOR) {
        return false;
    }
    if let Some(cat) = category
        && !cat.is_fixed
        && cat.monthly_budget.as_decimal() > Decimal::ZERO
    {
        let ratio_cutoff = cat.monthly_budget.as_decimal() * Decimal::new(15, 1);
        return abs_amount > ratio_cutoff;
    }
    false
}

fn is_rent_or_housing(category: Option<&TriagePromptCategory>, description: &str) -> bool {
    const HOUSING_WORDS: &[&str] = &[
        "rent",
        "mortgage",
        "mtg",
        "hoa",
        "lease",
        "landlord",
        "apartment",
        "apartments",
        "housing",
        "rentpayment",
        "bilt",
    ];
    if let Some(cat) = category
        && HOUSING_WORDS
            .iter()
            .any(|w| contains_whole_word(&cat.name, w))
    {
        return true;
    }
    HOUSING_WORDS
        .iter()
        .any(|w| contains_whole_word(description, w))
}

fn contains_whole_word(haystack: &str, needle: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| word.eq_ignore_ascii_case(needle))
}

fn find_funded_savings(
    funds: &[TriagePromptFund],
    abs_amount: Decimal,
) -> Option<&TriagePromptFund> {
    funds
        .iter()
        .find(|f| !f.is_buffer && f.balance.as_decimal() >= abs_amount)
}

fn default_spread_months(abs_amount: Decimal) -> i32 {
    if abs_amount >= Decimal::from(4000) {
        6
    } else if abs_amount >= Decimal::from(1500) {
        4
    } else {
        3
    }
}

fn looks_like_transfer(description: &str) -> bool {
    let lower = description.to_ascii_lowercase();
    lower.contains("credit crd")
        || lower.contains("credit card payment")
        || lower.contains("card autopay")
        || lower.contains("autopay payment")
        || lower.contains("payment thank you")
        || lower.contains("e-pay")
        || contains_whole_word(description, "epay")
        || (lower.contains("transfer") && !lower.contains("wire"))
}

fn looks_like_payroll(description: &str) -> bool {
    let lower = description.to_ascii_lowercase();
    lower.contains("payroll")
        || lower.contains("direct dep")
        || lower.contains("salary")
        || lower.contains("paycheck")
        || contains_whole_word(description, "adp")
        || contains_whole_word(description, "gusto")
        || contains_whole_word(description, "paychex")
        || contains_whole_word(description, "workday")
}

fn looks_like_income(description: &str) -> bool {
    let lower = description.to_ascii_lowercase();
    lower.contains("cashback")
        || lower.contains("cash back")
        || lower.contains("reward")
        || lower.contains("points redemption")
        || lower.contains("statement credit")
}

/// Offline merchant-hint -> category-hint table used under `AI_MODE=mock`.
const KEYWORD_GROUPS: &[(&[&str], &[&str])] = &[
    (
        &[
            "rent",
            "mortgage",
            "mtg",
            "apartments",
            "landlord",
            "bilt",
            "hoa",
        ],
        &["rent", "housing", "mortgage"],
    ),
    (
        &[
            "whole foods",
            "trader joe",
            "kroger",
            "safeway",
            "wegmans",
            "aldi",
            "costco",
            "grocery",
            "market",
        ],
        &["groceries", "grocery", "food"],
    ),
    (
        &[
            "starbucks",
            "coffee",
            "chipotle",
            "sweetgreen",
            "restaurant",
            "cafe",
            "doordash",
            "uber eats",
            "grubhub",
            "pizza",
            "sushi",
            "bar",
        ],
        &["dining", "restaurants", "eating out", "food"],
    ),
    (
        &[
            "uber", "lyft", "mta", "transit", "subway", "shell", "exxon", "chevron", "parking",
            "ezpass", "amtrak",
        ],
        &["transport", "transit", "commute", "auto", "gas", "travel"],
    ),
    (
        &[
            "coned",
            "con edison",
            "electric",
            "gas bill",
            "verizon",
            "at&t",
            "t-mobile",
            "comcast",
            "xfinity",
            "internet",
            "water",
        ],
        &["utilities", "phone", "internet", "bills"],
    ),
    (
        &[
            "spotify",
            "netflix",
            "hulu",
            "apple.com/bill",
            "icloud",
            "nyt",
            "gym",
            "equinox",
        ],
        &["subscriptions", "entertainment", "fitness", "gym"],
    ),
    (
        &[
            "delta",
            "united",
            "american air",
            "jetblue",
            "airbnb",
            "marriott",
            "hilton",
            "hotel",
            "airline",
        ],
        &["travel", "vacation"],
    ),
];

fn match_category_heuristic<'a>(
    description: &str,
    categories: &'a [TriagePromptCategory],
) -> Option<&'a TriagePromptCategory> {
    let lower = description.to_ascii_lowercase();

    // 1. Direct match on any category name appearing as a word in description.
    if let Some(cat) = categories
        .iter()
        .find(|c| !c.is_rollover && contains_whole_word(description, &c.name))
    {
        return Some(cat);
    }

    // 2. Common merchant -> category keyword mapping (whole-word for single tokens).
    for (merchant_hints, cat_hints) in KEYWORD_GROUPS {
        let matched = merchant_hints.iter().any(|m| {
            if m.contains(' ') || m.contains('.') || m.contains('&') || m.contains('-') {
                lower.contains(m)
            } else {
                contains_whole_word(description, m)
            }
        });
        if matched
            && let Some(cat) = categories.iter().find(|c| {
                let cname = c.name.to_ascii_lowercase();
                cat_hints.iter().any(|h| cname.contains(h))
            })
        {
            return Some(cat);
        }
    }

    // 3. Fallback to rollover ("Other") bucket if present.
    categories.iter().find(|c| c.is_rollover)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use rust_decimal::Decimal;

    use super::*;

    fn money(cents_str: &str) -> Money {
        Money::from_decimal(cents_str.parse::<Decimal>().expect("decimal"))
    }

    fn sample_categories() -> Vec<TriagePromptCategory> {
        vec![
            TriagePromptCategory {
                id: "cat-rent".to_owned(),
                name: "Rent".to_owned(),
                is_fixed: true,
                is_rollover: false,
                monthly_budget: money("3000.00"),
            },
            TriagePromptCategory {
                id: "cat-groceries".to_owned(),
                name: "Groceries".to_owned(),
                is_fixed: false,
                is_rollover: false,
                monthly_budget: money("600.00"),
            },
            TriagePromptCategory {
                id: "cat-other".to_owned(),
                name: "Other".to_owned(),
                is_fixed: false,
                is_rollover: true,
                monthly_budget: money("400.00"),
            },
        ]
    }

    fn sample_funds(savings_balance: &str) -> Vec<TriagePromptFund> {
        vec![
            TriagePromptFund {
                id: "fund-buffer".to_owned(),
                name: "Emergency Buffer".to_owned(),
                is_buffer: true,
                balance: money("15000.00"),
            },
            TriagePromptFund {
                id: "fund-piano".to_owned(),
                name: "Big Purchases".to_owned(),
                is_buffer: false,
                balance: money(savings_balance),
            },
        ]
    }

    #[test]
    fn large_rent_is_never_spread_or_paid_from_savings() {
        let rows = vec![TriagePromptRow {
            id: "tx-rent".to_owned(),
            date: "2026-12-01".to_owned(),
            amount: money("-3000.00"),
            description: "BILT RENT PAYMENT".to_owned(),
            suggested_transfer: false,
            suggested_income: false,
        }];
        let cats = sample_categories();
        let funds = sample_funds("5000.00");

        // Even if Gemini erroneously proposes SpreadOverMonths for rent, guard
        // clamps it back to PayDirectly.
        let raw = vec![WireTriageSuggestion {
            transaction_id: "tx-rent".to_owned(),
            category_id: Some("cat-rent".to_owned()),
            treatment: "spread_over_months".to_owned(),
            fund_id: Some("fund-buffer".to_owned()),
            months: Some(4),
            comment: None,
            reason: Some("Large expense".to_owned()),
        }];

        let out = validate_and_normalize_suggestions(raw, &rows, &cats, &funds);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].treatment, SuggestedTreatment::PayDirectly);
        assert_eq!(out[0].category_id.as_deref(), Some("cat-rent"));
        assert!(out[0].fund_id.is_none());
        assert!(out[0].months.is_none());
    }

    #[test]
    fn large_non_rent_piano_spreads_when_savings_is_zero() {
        let rows = vec![TriagePromptRow {
            id: "tx-piano".to_owned(),
            date: "2026-12-02".to_owned(),
            amount: money("-3000.00"),
            description: "SWEETWATER DIGITAL PIANO".to_owned(),
            suggested_transfer: false,
            suggested_income: false,
        }];
        let cats = sample_categories();
        let funds = sample_funds("0.00");

        // Gemini suggests PayFromSavings against a $0 fund -> guard detects $0
        // balance and falls back to SpreadOverMonths against the buffer fund.
        let raw = vec![WireTriageSuggestion {
            transaction_id: "tx-piano".to_owned(),
            category_id: Some("cat-other".to_owned()),
            treatment: "pay_from_savings".to_owned(),
            fund_id: Some("fund-piano".to_owned()),
            months: None,
            comment: None,
            reason: Some("Big purchase".to_owned()),
        }];

        let out = validate_and_normalize_suggestions(raw, &rows, &cats, &funds);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].treatment, SuggestedTreatment::SpreadOverMonths);
        assert_eq!(out[0].fund_id.as_deref(), Some("fund-buffer"));
        assert_eq!(out[0].months, Some(4));
    }

    #[test]
    fn large_non_rent_piano_can_pay_from_funded_savings() {
        let rows = vec![TriagePromptRow {
            id: "tx-piano".to_owned(),
            date: "2026-12-02".to_owned(),
            amount: money("-3000.00"),
            description: "SWEETWATER DIGITAL PIANO".to_owned(),
            suggested_transfer: false,
            suggested_income: false,
        }];
        let cats = sample_categories();
        let funds = sample_funds("3500.00");

        let out = suggest_triage_heuristic(&rows, &cats, &funds);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].treatment, SuggestedTreatment::PayFromSavings);
        assert_eq!(out[0].fund_id.as_deref(), Some("fund-piano"));
    }

    #[test]
    fn small_expense_clamps_back_to_pay_directly() {
        let rows = vec![TriagePromptRow {
            id: "tx-coffee".to_owned(),
            date: "2026-12-03".to_owned(),
            amount: money("-42.50"),
            description: "WHOLE FOODS MARKET".to_owned(),
            suggested_transfer: false,
            suggested_income: false,
        }];
        let cats = sample_categories();
        let funds = sample_funds("5000.00");

        let raw = vec![WireTriageSuggestion {
            transaction_id: "tx-coffee".to_owned(),
            category_id: Some("cat-groceries".to_owned()),
            treatment: "spread_over_months".to_owned(),
            fund_id: Some("fund-buffer".to_owned()),
            months: Some(3),
            comment: None,
            reason: None,
        }];

        let out = validate_and_normalize_suggestions(raw, &rows, &cats, &funds);
        assert_eq!(out[0].treatment, SuggestedTreatment::PayDirectly);
        assert!(out[0].fund_id.is_none());
        assert!(out[0].months.is_none());
    }

    #[test]
    fn hallucinated_ids_are_stripped_and_transfer_clears_category() {
        let rows = vec![
            TriagePromptRow {
                id: "tx-1".to_owned(),
                date: "2026-12-03".to_owned(),
                amount: money("-18.00"),
                description: "LOCAL SHOP".to_owned(),
                suggested_transfer: false,
                suggested_income: false,
            },
            TriagePromptRow {
                id: "tx-2".to_owned(),
                date: "2026-12-03".to_owned(),
                amount: money("-1200.00"),
                description: "CHASE CREDIT CRD AUTOPAY".to_owned(),
                suggested_transfer: true,
                suggested_income: false,
            },
        ];
        let cats = sample_categories();
        let funds = sample_funds("0.00");

        let raw = vec![
            WireTriageSuggestion {
                transaction_id: "tx-1".to_owned(),
                category_id: Some("cat-does-not-exist".to_owned()),
                treatment: "pay_directly".to_owned(),
                fund_id: None,
                months: None,
                comment: None,
                reason: None,
            },
            WireTriageSuggestion {
                transaction_id: "tx-2".to_owned(),
                category_id: Some("cat-other".to_owned()),
                treatment: "transfer".to_owned(),
                fund_id: None,
                months: None,
                comment: None,
                reason: Some("Card autopay".to_owned()),
            },
            WireTriageSuggestion {
                transaction_id: "tx-hallucinated".to_owned(),
                category_id: Some("cat-other".to_owned()),
                treatment: "pay_directly".to_owned(),
                fund_id: None,
                months: None,
                comment: None,
                reason: None,
            },
        ];

        let out = validate_and_normalize_suggestions(raw, &rows, &cats, &funds);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].transaction_id, "tx-1");
        assert!(out[0].category_id.is_none());
        assert_eq!(out[1].transaction_id, "tx-2");
        assert_eq!(out[1].treatment, SuggestedTreatment::Transfer);
        assert!(out[1].category_id.is_none());
    }

    #[test]
    fn car_rental_is_not_mistaken_for_housing_rent() {
        let rows = vec![TriagePromptRow {
            id: "tx-car".to_owned(),
            date: "2026-12-04".to_owned(),
            amount: money("-850.00"),
            description: "ENTERPRISE CAR RENTAL".to_owned(),
            suggested_transfer: false,
            suggested_income: false,
        }];
        let cats = sample_categories();
        let funds = sample_funds("0.00");

        let out = suggest_triage_heuristic(&rows, &cats, &funds);
        assert_eq!(out[0].treatment, SuggestedTreatment::SpreadOverMonths);
    }

    #[test]
    fn parse_triage_gemini_response_skips_thought_parts() {
        let raw = r#"{
            "candidates": [{
                "content": {
                    "parts": [
                        { "text": "Let me analyze these charges...", "thought": true },
                        { "text": "{\"suggestions\":[{\"transaction_id\":\"tx-1\",\"category_id\":\"cat-groceries\",\"treatment\":\"pay_directly\",\"reason\":\"Groceries\"}]}" }
                    ]
                },
                "finishReason": "STOP"
            }]
        }"#;
        let parsed = parse_triage_gemini_response(raw).expect("parses non-thought JSON");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].transaction_id, "tx-1");
        assert_eq!(parsed[0].category_id.as_deref(), Some("cat-groceries"));
        assert_eq!(parsed[0].treatment, "pay_directly");
    }

    #[test]
    fn parse_envelope_reads_optional_pending_matches() {
        let raw = r#"{
            "candidates": [{
                "content": {
                    "parts": [
                        { "text": "{\"suggestions\":[],\"pending_matches\":[{\"transaction_id\":\"tx-1\",\"matched_pending_id\":\"p-1\"}]}" }
                    ]
                }
            }]
        }"#;
        let env = parse_triage_gemini_envelope(raw).expect("parses");
        assert_eq!(env.pending_matches.len(), 1);
        assert_eq!(env.pending_matches[0].matched_pending_id, "p-1");

        // Older-shape responses without the field still parse (serde default).
        let legacy = r#"{"candidates":[{"content":{"parts":[{"text":"{\"suggestions\":[]}"}]}}]}"#;
        assert!(
            parse_triage_gemini_envelope(legacy)
                .expect("parses")
                .pending_matches
                .is_empty()
        );
    }

    #[test]
    fn pending_matches_drop_hallucinated_ids_self_matches_and_double_claims() {
        let row = |id: &str| TriagePromptRow {
            id: id.to_owned(),
            date: "2026-12-05".to_owned(),
            amount: money("-10.00"),
            description: "x".to_owned(),
            suggested_transfer: false,
            suggested_income: false,
        };
        let open = |id: &str| TriagePromptOpenPending {
            id: id.to_owned(),
            date: "2026-12-03".to_owned(),
            amount: money("-10.00"),
            description: "x".to_owned(),
        };
        let m = |t: &str, p: &str| TriagePendingMatch {
            transaction_id: t.to_owned(),
            matched_pending_id: p.to_owned(),
        };
        let rows = vec![row("tx-1"), row("tx-2"), row("tx-3")];
        let opens = vec![open("p-1"), open("p-2"), open("tx-3")];
        let out = validate_pending_matches(
            vec![
                m("tx-1", "p-1"),
                m("tx-2", "p-1"),      // p-1 already claimed
                m("tx-2", "invented"), // not in the open list
                m("tx-3", "tx-3"),     // self-match
                m("ghost", "p-2"),     // not a batch row
                m("tx-2", "p-2"),      // valid
            ],
            &rows,
            &opens,
        );
        assert_eq!(out, vec![m("tx-1", "p-1"), m("tx-2", "p-2")]);
    }

    #[test]
    fn full_prompt_lists_open_pending_charges_only_when_present() {
        let rows = vec![TriagePromptRow {
            id: "tx-1".to_owned(),
            date: "2026-12-05".to_owned(),
            amount: money("-23.99"),
            description: "AMZN Mktp".to_owned(),
            suggested_transfer: false,
            suggested_income: false,
        }];
        let without = render_triage_prompt_full(&rows, &[], &[], &[], &[]);
        assert!(!without.contains("OPEN PENDING CHARGES"));
        let with = render_triage_prompt_full(
            &rows,
            &[],
            &[],
            &[],
            &[TriagePromptOpenPending {
                id: "p-9".to_owned(),
                date: "2026-12-02".to_owned(),
                amount: money("-23.99"),
                description: "Amazon \"order\"".to_owned(),
            }],
        );
        assert!(with.contains("OPEN PENDING CHARGES"));
        assert!(with.contains("id=p-9"));
        assert!(with.contains("Amazon 'order'"), "quotes are sanitized");
    }

    #[test]
    fn buffer_fund_is_never_accepted_for_pay_from_savings() {
        let rows = vec![TriagePromptRow {
            id: "tx-piano".to_owned(),
            date: "2026-12-02".to_owned(),
            amount: money("-3000.00"),
            description: "SWEETWATER DIGITAL PIANO".to_owned(),
            suggested_transfer: false,
            suggested_income: false,
        }];
        let cats = sample_categories();
        let funds = sample_funds("0.00");

        // Gemini mistakenly points pay_from_savings at the buffer fund ID.
        let raw = vec![WireTriageSuggestion {
            transaction_id: "tx-piano".to_owned(),
            category_id: Some("cat-other".to_owned()),
            treatment: "pay_from_savings".to_owned(),
            fund_id: Some("fund-buffer".to_owned()),
            months: None,
            comment: None,
            reason: Some("Draw buffer".to_owned()),
        }];

        let out = validate_and_normalize_suggestions(raw, &rows, &cats, &funds);
        assert_eq!(out[0].treatment, SuggestedTreatment::SpreadOverMonths);
        assert_eq!(out[0].fund_id.as_deref(), Some("fund-buffer"));
        assert_eq!(out[0].months, Some(4));
    }

    #[test]
    fn zero_dollar_row_cannot_be_counted_as_income() {
        let rows = vec![TriagePromptRow {
            id: "tx-zero".to_owned(),
            date: "2026-12-02".to_owned(),
            amount: money("0.00"),
            description: "REWARD STATEMENT CREDIT".to_owned(),
            suggested_transfer: false,
            suggested_income: true,
        }];
        let cats = sample_categories();
        let funds = sample_funds("0.00");

        let out = suggest_triage_heuristic(&rows, &cats, &funds);
        assert_eq!(out[0].treatment, SuggestedTreatment::PayDirectly);
    }

    #[test]
    fn sweetwater_is_not_utilities_and_prepay_is_not_transfer() {
        let mut cats = sample_categories();
        cats.push(TriagePromptCategory {
            id: "cat-util".to_owned(),
            name: "Utilities".to_owned(),
            is_fixed: true,
            is_rollover: false,
            monthly_budget: money("200.00"),
        });
        cats.push(TriagePromptCategory {
            id: "cat-car".to_owned(),
            name: "Car Payment".to_owned(),
            is_fixed: true,
            is_rollover: false,
            monthly_budget: money("700.00"),
        });
        let funds = sample_funds("0.00");

        let rows = vec![
            TriagePromptRow {
                id: "tx-piano".to_owned(),
                date: "2026-12-02".to_owned(),
                amount: money("-3000.00"),
                description: "SWEETWATER DIGITAL PIANO".to_owned(),
                suggested_transfer: false,
                suggested_income: false,
            },
            TriagePromptRow {
                id: "tx-prepay".to_owned(),
                date: "2026-12-02".to_owned(),
                amount: money("-50.00"),
                description: "PREPAY TOLL PASS".to_owned(),
                suggested_transfer: false,
                suggested_income: false,
            },
            TriagePromptRow {
                id: "tx-car".to_owned(),
                date: "2026-12-02".to_owned(),
                amount: money("-650.00"),
                description: "AUTO LOAN CAR PAYMENT".to_owned(),
                suggested_transfer: false,
                suggested_income: false,
            },
        ];

        let out = suggest_triage_heuristic(&rows, &cats, &funds);
        assert_eq!(out[0].category_id.as_deref(), Some("cat-other"));
        assert_eq!(out[0].treatment, SuggestedTreatment::SpreadOverMonths);
        assert_eq!(out[1].treatment, SuggestedTreatment::PayDirectly);

        // Regular budgeted fixed bill ($650 <= $700) stays PayDirectly even if
        // Gemini proposes spreading it.
        let raw_car = vec![WireTriageSuggestion {
            transaction_id: "tx-car".to_owned(),
            category_id: Some("cat-car".to_owned()),
            treatment: "spread_over_months".to_owned(),
            fund_id: Some("fund-buffer".to_owned()),
            months: Some(3),
            comment: None,
            reason: Some("Large bill".to_owned()),
        }];
        let norm_car = validate_and_normalize_suggestions(raw_car, &rows, &cats, &funds);
        assert_eq!(norm_car[0].treatment, SuggestedTreatment::PayDirectly);
    }

    #[test]
    fn payroll_inflow_suggests_budgeted_income_and_rejects_outflow() {
        let cats = sample_categories();
        let funds = sample_funds("0.00");
        let rows = vec![
            TriagePromptRow {
                id: "tx-pay".to_owned(),
                date: "2026-12-01".to_owned(),
                amount: money("3000.00"),
                description: "ACME CORP PAYROLL DIRECT DEP".to_owned(),
                suggested_transfer: false,
                suggested_income: false,
            },
            TriagePromptRow {
                id: "tx-neg".to_owned(),
                date: "2026-12-01".to_owned(),
                amount: money("-50.00"),
                description: "ADP FEE".to_owned(),
                suggested_transfer: false,
                suggested_income: false,
            },
        ];

        let out = suggest_triage_heuristic(&rows, &cats, &funds);
        assert_eq!(out[0].treatment, SuggestedTreatment::BudgetedIncome);
        assert!(out[0].category_id.is_none());
        assert_eq!(out[1].treatment, SuggestedTreatment::PayDirectly);
    }

    #[test]
    fn learned_merchant_history_overrides_generic_guess_and_ignores_conf_numbers() {
        assert_eq!(
            normalize_merchant_key("Zelle payment to Singing Teacher Conf# btd7i9"),
            normalize_merchant_key("Zelle payment to Singing Teacher Conf# x9k2m1")
        );

        let cats = sample_categories();
        let funds = sample_funds("0.00");
        let learned = vec![TriageLearnedExample {
            description: "Zelle payment to Singing Teacher Conf# btd7i9".to_owned(),
            category_id: Some("cat-groceries".to_owned()),
            category_name: Some("Groceries".to_owned()),
            treatment: "pay_directly".to_owned(),
        }];
        let rows = vec![TriagePromptRow {
            id: "tx-sing".to_owned(),
            date: "2026-12-08".to_owned(),
            amount: money("-60.00"),
            description: "Zelle payment to Singing Teacher Conf# q8w9e0".to_owned(),
            suggested_transfer: false,
            suggested_income: false,
        }];

        let prompt = render_triage_prompt_with_history(&rows, &cats, &funds, &learned);
        assert!(prompt.contains("LEARNED MERCHANT HISTORY"));
        assert!(prompt.contains("Singing Teacher"));

        let out = suggest_triage_heuristic_with_history(&rows, &cats, &funds, &learned);
        assert_eq!(out[0].category_id.as_deref(), Some("cat-groceries"));
        assert_eq!(out[0].treatment, SuggestedTreatment::PayDirectly);
    }
}
