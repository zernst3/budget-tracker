//! Natural-language Budget Assistant (Propose -> 1-click Confirm)
//! (`SPEC §4.9`, `§4.10`, `BUDGET-FUND-EARMARK-1`, `BUDGET-SETTLE-ON-MATCH-1`,
//! `BUDGET-PLAID-TOKEN-VAULT-1`, `BUDGET-MONEY-1`).
//!
//! Turns a plain-English instruction (e.g. *"I'm buying a $3,000 piano
//! keyboard, charge this off over the next 4 months"* or *"Add a $450
//! placeholder on Dec 15"*) into a single validated [`AssistantProposal`].
//! **Never mutates database state** — the caller presents the proposal to the
//! user and executes only on explicit confirmation.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use chrono::NaiveDate;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;

use budget_domain::auth::SecretVault;
use budget_domain::money::Money;
use budget_domain::portfolio::AdvisorError;

use super::gemini::{GEMINI_API_BASE, GEMINI_API_KEY_SECRET};
use super::triage::{TriageLearnedExample, TriagePromptCategory, TriagePromptFund};
use super::wire::GeminiResponse;

/// Compact transaction summary passed into the assistant prompt so the user
/// can ask to match an existing expected placeholder to a settled charge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssistantTxnRef {
    /// Stable transaction id (UUID string).
    pub id: String,
    /// ISO `YYYY-MM-DD` date.
    pub date: String,
    /// Exact signed amount (`Money`).
    pub amount: Money,
    /// Scrubbed description.
    pub description: String,
    /// Assigned category name, if any.
    pub category_name: Option<String>,
}

/// Read-only budget context passed into the assistant so every proposed ID is
/// grounded against the user's real records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssistantContext {
    /// Today's calendar date in the user's home timezone (`America/New_York`).
    pub today: NaiveDate,
    /// Categories in the user's active budget version.
    pub categories: Vec<TriagePromptCategory>,
    /// User's existing buffer and surplus savings funds.
    pub funds: Vec<TriagePromptFund>,
    /// Currently unmatched `status='expected'` placeholders.
    pub open_placeholders: Vec<AssistantTxnRef>,
    /// Recent settled transactions eligible to match against placeholders.
    pub recent_settled: Vec<AssistantTxnRef>,
    /// User-confirmed / manually-corrected merchant classifications learned
    /// from settled history so pasted orders pick the user's preferred category.
    pub learned_examples: Vec<TriageLearnedExample>,
}

/// One validated pending/expected expense inside a batch paste proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPlaceholderItem {
    /// Target date (`YYYY-MM-DD`).
    pub date: NaiveDate,
    /// Positive magnitude (`Money`, exact Decimal).
    pub amount: Money,
    /// Scrubbed merchant/item description.
    pub description: String,
    /// Validated category id.
    pub category_id: String,
    /// Optional free-text comment.
    pub comment: Option<String>,
}

/// One validated budget action proposed by the assistant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssistantAction {
    /// Reserve a planned upcoming expense as a `status='expected'` placeholder.
    CreateExpectedPlaceholder {
        /// Target date (`YYYY-MM-DD`).
        date: NaiveDate,
        /// Positive magnitude (`Money`, exact Decimal).
        amount: Money,
        /// Scrubbed description.
        description: String,
        /// Validated category id.
        category_id: String,
        /// Optional free-text comment.
        comment: Option<String>,
    },
    /// Reserve a batch of unposted/pending expenses pasted from Bank of America,
    /// Synchrony, or order emails in one confirmation (`status='expected'`).
    CreateExpectedPlaceholders {
        /// Non-empty list of validated pending expenses.
        items: Vec<PendingPlaceholderItem>,
    },
    /// Record a large purchase financed from a buffer fund and repaid over N
    /// monthly installments (`SPEC §4.9` D7).
    RecordLargePurchaseSpread {
        /// Purchase date.
        date: NaiveDate,
        /// Positive total price (`Money`, exact Decimal).
        amount: Money,
        /// Scrubbed description.
        description: String,
        /// Validated buffer fund id (`is_buffer = true`).
        fund_id: String,
        /// Compulsory monthly installments (`2..=24`).
        months: i32,
    },
    /// Contribute money from the month's rolling Other into a savings/buffer
    /// fund (`BUDGET-FUND-EARMARK-1`).
    ContributeToFund {
        /// Contribution date.
        date: NaiveDate,
        /// Positive contribution magnitude (`Money`).
        amount: Money,
        /// Validated target fund id.
        fund_id: String,
    },
    /// Create a new `$0`-balance surplus savings fund (`BUDGET-FUND-EARMARK-1`).
    CreateSavingsFund {
        /// Display name for the new savings fund.
        name: String,
    },
    /// Match an open `expected` placeholder to a settled transaction
    /// (`BUDGET-SETTLE-ON-MATCH-1`).
    MatchPlaceholder {
        /// Validated open placeholder transaction id.
        placeholder_id: String,
        /// Validated settled transaction id.
        real_transaction_id: String,
    },
    /// Record a manual settled (`status='settled'`) expense so it counts in
    /// both **Actual (Closed Only)** and **Committed** immediately (e.g. a
    /// monthly share of a prepaid annual expense or cash purchase).
    CreateSettledTransaction {
        /// Transaction date (`YYYY-MM-DD`).
        date: NaiveDate,
        /// Positive magnitude (`Money`, exact Decimal).
        amount: Money,
        /// Scrubbed description.
        description: String,
        /// Validated category id.
        category_id: String,
        /// Optional free-text comment.
        comment: Option<String>,
    },
    /// Delete a user-owned non-rollover transaction in an open month (e.g.
    /// removing a duplicate or synthetic placeholder).
    DeleteTransaction {
        /// Validated transaction id present in the current month context.
        transaction_id: String,
        /// Description echoed for confirmation clarity.
        description: String,
        /// Signed amount echoed for confirmation clarity.
        amount: Money,
    },
    /// Direct plain-English answer to a user question grounded in the embedded
    /// User Guide, Technical Guide, and live budget context (read-only).
    AnswerQuestion {
        /// Plain-English answer.
        answer: String,
    },
    /// Instruction was ambiguous or missing a prerequisite — ask the user.
    Clarify {
        /// Plain-English clarification or answer.
        question: String,
    },
}

/// A validated proposal returned by the assistant for 1-click user review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssistantProposal {
    /// Plain-English summary of what Confirm will do.
    pub summary: String,
    /// The validated structured action (or `Clarify`).
    pub action: AssistantAction,
}

/// Real Gemini-backed natural-language budget assistant.
pub struct GeminiBudgetAssistant {
    vault: Arc<dyn SecretVault>,
    model_id: String,
    http: reqwest::Client,
}

impl GeminiBudgetAssistant {
    /// Construct from a `SecretVault` and config-resolved `model_id`
    /// (`ORCH-TRAINING-CUTOFF-1`).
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

    /// Interpret `instruction` against `ctx` using Gemini structured output and
    /// validate every returned ID/amount in Rust before returning.
    ///
    /// # Errors
    /// Returns [`AdvisorError`] on vault, network, HTTP, rate-limit, or JSON
    /// decode failure. Never leaks the API key.
    pub async fn propose(
        &self,
        instruction: &str,
        ctx: &AssistantContext,
    ) -> Result<AssistantProposal, AdvisorError> {
        let api_key = self
            .vault
            .get_secret(GEMINI_API_KEY_SECRET)
            .await
            .map_err(|e| AdvisorError::SecretVault(e.to_string()))?;

        let prompt = render_assistant_prompt(instruction, ctx);
        let body = json!({
            "systemInstruction": { "parts": [{ "text": super::NO_FABRICATION_RULE }] },
            "contents": [{ "parts": [{ "text": prompt }] }],
            "generationConfig": {
                "responseMimeType": "application/json",
                "responseSchema": assistant_response_schema(),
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
            api_key.as_str(),
            &self.model_id,
            "assistant",
            &body,
        )
        .await?;
        let wire = parse_assistant_gemini_response(&raw_body)?;
        Ok(validate_and_normalize_proposal(wire, ctx))
    }
}

/// One wire pending expense inside a `create_expected_placeholders` batch.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct WirePendingItem {
    #[serde(default)]
    pub(crate) date: Option<String>,
    #[serde(default)]
    pub(crate) amount: Option<String>,
    #[serde(default)]
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) category_id: Option<String>,
    #[serde(default)]
    pub(crate) comment: Option<String>,
}

/// Wire JSON shape emitted by Gemini for a single budget-assistant proposal.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(crate) struct WireAssistantProposal {
    pub(crate) action_type: String,
    #[serde(default)]
    pub(crate) summary: String,
    #[serde(default)]
    pub(crate) date: Option<String>,
    #[serde(default)]
    pub(crate) amount: Option<String>,
    #[serde(default)]
    pub(crate) description: Option<String>,
    #[serde(default)]
    pub(crate) category_id: Option<String>,
    #[serde(default)]
    pub(crate) fund_id: Option<String>,
    #[serde(default)]
    pub(crate) fund_name: Option<String>,
    #[serde(default)]
    pub(crate) months: Option<i32>,
    #[serde(default)]
    pub(crate) comment: Option<String>,
    #[serde(default)]
    pub(crate) placeholder_id: Option<String>,
    #[serde(default)]
    pub(crate) real_transaction_id: Option<String>,
    #[serde(default)]
    pub(crate) transaction_id: Option<String>,
    #[serde(default)]
    pub(crate) answer: Option<String>,
    #[serde(default)]
    pub(crate) question: Option<String>,
    #[serde(default)]
    pub(crate) items: Vec<WirePendingItem>,
}

/// Embedded User Guide and Technical Guide kept in sync with `docs/` at compile
/// time (`GEMINI.md` §5) so the in-app Budget Assistant can answer any question
/// about how the app works without needing external file paths.
const EMBEDDED_USER_GUIDE: &str = include_str!("../../../../docs/USER_GUIDE.md");
const EMBEDDED_TECHNICAL_GUIDE: &str = include_str!("../../../../docs/TECHNICAL_GUIDE.md");

#[must_use]
fn assistant_response_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "action_type": {
                "type": "string",
                "enum": [
                    "answer_question",
                    "create_expected_placeholder",
                    "create_expected_placeholders",
                    "create_settled_transaction",
                    "delete_transaction",
                    "record_large_purchase_spread",
                    "contribute_to_fund",
                    "create_savings_fund",
                    "match_placeholder",
                    "clarify"
                ]
            },
            "summary": { "type": "string" },
            "answer": {
                "type": "string",
                "description": "Clear, concise plain-English answer for answer_question grounded in APP DOCUMENTATION and live budget data."
            },
            "date": {
                "type": "string",
                "description": "ISO YYYY-MM-DD date. Default to today if unspecified."
            },
            "amount": {
                "type": "string",
                "description": "Positive decimal dollar amount string, e.g. \"3000.00\". No currency symbol."
            },
            "description": { "type": "string" },
            "category_id": { "type": "string" },
            "fund_id": { "type": "string" },
            "fund_name": { "type": "string" },
            "months": { "type": "integer" },
            "comment": { "type": "string" },
            "placeholder_id": { "type": "string" },
            "real_transaction_id": { "type": "string" },
            "transaction_id": {
                "type": "string",
                "description": "Exact transaction id from OPEN EXPECTED PLACEHOLDERS or RECENT SETTLED TRANSACTIONS for delete_transaction."
            },
            "question": { "type": "string" },
            "items": {
                "type": "array",
                "description": "List of pending expenses for create_expected_placeholders.",
                "items": {
                    "type": "object",
                    "properties": {
                        "date": { "type": "string", "description": "ISO YYYY-MM-DD date; use today if Pending/omitted." },
                        "amount": { "type": "string", "description": "Positive decimal dollar amount string, e.g. \"29.30\". Never use the running balance column." },
                        "description": { "type": "string", "description": "Clean merchant name (strip 'Expand transaction', 'Pending', 'Type Temporary Transactions')." },
                        "category_id": { "type": "string", "description": "Exact category id from CATEGORIES (prefer LEARNED MERCHANT HISTORY match)." },
                        "comment": { "type": "string" }
                    },
                    "required": ["amount", "description", "category_id"]
                }
            }
        },
        "required": ["action_type", "summary"]
    })
}

/// Render the grounding prompt for the natural-language budget assistant.
#[must_use]
pub fn render_assistant_prompt(instruction: &str, ctx: &AssistantContext) -> String {
    let mut out = String::new();
    out.push_str(
        "You are the built-in personal budget assistant for Budget Tracker. You have full access to \
         the app's User Guide, Technical Guide, and the user's live budget context below.\n\
         Convert the user's question, plain-English request, pasted order confirmation email, or \
         pasted bank pending-transactions table into ONE structured response using ONLY exact IDs \
         from the context below.\n\
         Actions:\n\
         - `answer_question`: Answer a question about how the app works, best practices (e.g. yearly prepaid expenses, Actual vs Committed, last-business-day rollover, Paste Pending on /pending), or explain the user's current numbers using APP DOCUMENTATION and live context. Put the full plain-English response in `answer`.\n\
         - `create_expected_placeholder`: Reserve ONE upcoming planned expense or single pending purchase (needs date, positive amount, description, category_id).\n\
         - `create_expected_placeholders`: Reserve MULTIPLE pending/unposted transactions at once (e.g. pasted Bank of America or Synchrony pending tables). Populate `items` with every pending transaction.\n\
         - `create_settled_transaction`: Record a manual SETTLED/CLOSED expense (status='settled') so it counts immediately in BOTH Actual (Closed Only) and Committed (needs date, positive amount, description, category_id).\n\
         - `delete_transaction`: Delete an existing non-rollover transaction in the current open month (needs exact `transaction_id` from OPEN EXPECTED PLACEHOLDERS or RECENT SETTLED TRANSACTIONS).\n\
         - `record_large_purchase_spread`: Record a large or annual purchase financed from a buffer fund (is_buffer=true) and repaid over N monthly installments (2-24).\n\
         - `contribute_to_fund`: Front-load money into an existing savings/buffer fund from rolling Other (needs date, positive amount, fund_id).\n\
         - `create_savings_fund`: Create a new $0-balance savings fund (needs fund_name).\n\
         - `match_placeholder`: Link an open expected placeholder to a settled transaction (needs placeholder_id, real_transaction_id).\n\
         - `clarify`: Use ONLY when required info (like amount or target fund) for a requested write action is genuinely missing.\n\
         Rules:\n\
         1. Format `amount` as an exact positive decimal string like \"29.30\" (no $ sign).\n\
         2. Format `date` as ISO YYYY-MM-DD using `today` below whenever a row says \"Pending\" or omits the date.\n\
         3. For pasted Bank of America / Synchrony pending tables: extract EVERY transaction into `create_expected_placeholders.items`. Use the transaction Amount column, NEVER the running Balance column.\n\
         4. For pasted order emails, extract the Grand Total / Order Total.\n\
         5. HIGHEST PRIORITY for `category_id`: match against LEARNED MERCHANT HISTORY first, otherwise pick the best-matching category (or the rollover Other bucket if unsure).\n\
         6. Never invent IDs. If the user asks a how-to or conceptual question, ALWAYS use `answer_question` (never `clarify`).\n\n\
         === APP DOCUMENTATION (USER GUIDE) ===\n",
    );
    out.push_str(EMBEDDED_USER_GUIDE);
    out.push_str("\n=== APP DOCUMENTATION (TECHNICAL GUIDE) ===\n");
    out.push_str(EMBEDDED_TECHNICAL_GUIDE);
    out.push('\n');

    let _ = writeln!(out, "today: {}\n\n=== CATEGORIES ===", ctx.today);
    for c in &ctx.categories {
        let _ = writeln!(
            out,
            "- id={} name=\"{}\" fixed={} rollover={} monthly_budget={}",
            c.id,
            clean_field(&c.name),
            c.is_fixed,
            c.is_rollover,
            c.monthly_budget.as_decimal()
        );
    }

    if !ctx.learned_examples.is_empty() {
        out.push_str("\n=== LEARNED MERCHANT HISTORY (USER-CONFIRMED) ===\n");
        for ex in &ctx.learned_examples {
            let cat_str = ex
                .category_name
                .as_deref()
                .map_or("(none)".to_owned(), clean_field);
            let cat_id_str = ex.category_id.as_deref().unwrap_or("none");
            let _ = writeln!(
                out,
                "- merchant=\"{}\" -> category=\"{}\" (id={}) treatment={}",
                clean_field(&ex.description),
                cat_str,
                cat_id_str,
                ex.treatment
            );
        }
    }

    out.push_str("\n=== FUNDS ===\n");
    for f in &ctx.funds {
        let _ = writeln!(
            out,
            "- id={} name=\"{}\" is_buffer={} balance={}",
            f.id,
            clean_field(&f.name),
            f.is_buffer,
            f.balance.as_decimal()
        );
    }

    out.push_str("\n=== OPEN EXPECTED PLACEHOLDERS ===\n");
    for p in &ctx.open_placeholders {
        let _ = writeln!(
            out,
            "- id={} date={} amount={} description=\"{}\"",
            p.id,
            p.date,
            p.amount.as_decimal(),
            clean_field(&p.description)
        );
    }

    out.push_str("\n=== RECENT SETTLED TRANSACTIONS ===\n");
    for r in &ctx.recent_settled {
        let _ = writeln!(
            out,
            "- id={} date={} amount={} description=\"{}\"",
            r.id,
            r.date,
            r.amount.as_decimal(),
            clean_field(&r.description)
        );
    }

    out.push_str("\n=== USER INSTRUCTION ===\n");
    out.push_str(&clean_field(instruction));
    out.push('\n');
    out
}

fn clean_field(raw: &str) -> String {
    raw.chars()
        .map(|c| match c {
            '"' => '\'',
            '\r' | '\n' => ' ',
            _ => c,
        })
        .collect()
}

/// Parse a raw Gemini `generateContent` JSON body into [`WireAssistantProposal`],
/// skipping any `thought: true` parts.
///
/// # Errors
/// Returns [`AdvisorError::Parse`] if the envelope or inner JSON is malformed.
pub(crate) fn parse_assistant_gemini_response(
    raw_body: &str,
) -> Result<WireAssistantProposal, AdvisorError> {
    let envelope: GeminiResponse = serde_json::from_str(raw_body).map_err(|e| {
        AdvisorError::Parse(format!("gemini assistant envelope decode failed: {e}"))
    })?;

    let candidate = envelope.candidates.into_iter().next().ok_or_else(|| {
        AdvisorError::Parse("gemini assistant response had no candidates".to_owned())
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
            "gemini assistant response contained no non-thought text part".to_owned(),
        ));
    }

    serde_json::from_str::<WireAssistantProposal>(&text)
        .map_err(|e| AdvisorError::Parse(format!("gemini assistant JSON decode failed: {e}")))
}

/// Deterministic Rust guardrails applied to BOTH live Gemini output and offline
/// heuristic proposals. Invalid/hallucinated IDs or missing required fields
/// safely downgrade to [`AssistantAction::Clarify`].
#[must_use]
pub(crate) fn validate_and_normalize_proposal(
    wire: WireAssistantProposal,
    ctx: &AssistantContext,
) -> AssistantProposal {
    let cat_by_id: HashMap<&str, &TriagePromptCategory> =
        ctx.categories.iter().map(|c| (c.id.as_str(), c)).collect();
    let fund_by_id: HashMap<&str, &TriagePromptFund> =
        ctx.funds.iter().map(|f| (f.id.as_str(), f)).collect();
    let date = wire
        .date
        .as_deref()
        .and_then(|s| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok())
        .unwrap_or(ctx.today);
    let amount = wire.amount.as_deref().and_then(parse_positive_money);

    match wire.action_type.trim().to_ascii_lowercase().as_str() {
        "answer_question" => {
            let answer = wire
                .answer
                .as_deref()
                .and_then(non_empty)
                .or_else(|| non_empty(&wire.summary))
                .unwrap_or_else(|| "I can help answer questions about how Budget Tracker works — what would you like to know?".to_owned());
            AssistantProposal {
                summary: answer.clone(),
                action: AssistantAction::AnswerQuestion { answer },
            }
        }
        "create_expected_placeholder" => {
            normalize_placeholder(&wire, date, amount, &cat_by_id, ctx)
        }
        "create_expected_placeholders" => normalize_placeholders(&wire, &cat_by_id, ctx),
        "create_settled_transaction" => normalize_settled(&wire, date, amount, &cat_by_id, ctx),
        "delete_transaction" => normalize_delete(&wire, ctx),
        "record_large_purchase_spread" => normalize_spread(&wire, date, amount, &fund_by_id, ctx),
        "contribute_to_fund" => normalize_contribute(&wire, date, amount, &fund_by_id),
        "create_savings_fund" => normalize_create_fund(&wire),
        "match_placeholder" => normalize_match(&wire, ctx),
        _ => clarify(
            wire.question
                .or_else(|| non_empty(&wire.summary))
                .unwrap_or_else(|| {
                    "Could you clarify the amount, date, or target fund for this action?".to_owned()
                }),
        ),
    }
}

fn normalize_settled(
    wire: &WireAssistantProposal,
    date: NaiveDate,
    amount: Option<Money>,
    cat_by_id: &HashMap<&str, &TriagePromptCategory>,
    ctx: &AssistantContext,
) -> AssistantProposal {
    let Some(amount) = amount else {
        return clarify(
            "Please include a positive dollar amount for the settled expense.".to_owned(),
        );
    };
    let description =
        non_empty_opt(wire.description.as_deref()).unwrap_or_else(|| "Manual expense".to_owned());
    let category = wire
        .category_id
        .as_deref()
        .map(str::trim)
        .and_then(|id| cat_by_id.get(id).copied())
        .or_else(|| ctx.categories.iter().find(|c| c.is_rollover))
        .or_else(|| ctx.categories.first());

    let Some(cat) = category else {
        return clarify("No budget categories exist yet — set up a budget first.".to_owned());
    };

    let summary = format!(
        "Record settled expense '${}' for '{description}' in {} on {date}",
        amount.as_decimal(),
        cat.name
    );
    AssistantProposal {
        summary,
        action: AssistantAction::CreateSettledTransaction {
            date,
            amount,
            description,
            category_id: cat.id.clone(),
            comment: non_empty_opt(wire.comment.as_deref()),
        },
    }
}

fn normalize_delete(wire: &WireAssistantProposal, ctx: &AssistantContext) -> AssistantProposal {
    let target_id = wire.transaction_id.as_deref().map(str::trim);
    let found = target_id.and_then(|id| {
        ctx.open_placeholders
            .iter()
            .chain(ctx.recent_settled.iter())
            .find(|t| t.id == id)
    });
    let Some(txn) = found else {
        return clarify(
            "Which transaction should I delete? I could not match that to a current-month transaction.".to_owned(),
        );
    };
    let summary = format!(
        "Delete transaction '{}' ({}) on {}",
        txn.description,
        txn.amount.as_decimal(),
        txn.date
    );
    AssistantProposal {
        summary,
        action: AssistantAction::DeleteTransaction {
            transaction_id: txn.id.clone(),
            description: txn.description.clone(),
            amount: txn.amount,
        },
    }
}

fn normalize_placeholder(
    wire: &WireAssistantProposal,
    date: NaiveDate,
    amount: Option<Money>,
    cat_by_id: &HashMap<&str, &TriagePromptCategory>,
    ctx: &AssistantContext,
) -> AssistantProposal {
    let Some(amount) = amount else {
        return clarify("Please include a positive dollar amount for the placeholder.".to_owned());
    };
    let description =
        non_empty_opt(wire.description.as_deref()).unwrap_or_else(|| "Planned expense".to_owned());
    let category = wire
        .category_id
        .as_deref()
        .map(str::trim)
        .and_then(|id| cat_by_id.get(id).copied())
        .or_else(|| ctx.categories.iter().find(|c| c.is_rollover))
        .or_else(|| ctx.categories.first());

    let Some(cat) = category else {
        return clarify("No budget categories exist yet — set up a budget first.".to_owned());
    };

    // Always build the confirmation headline deterministically in Rust from the
    // validated/normalized fields (never surface untrusted LLM `summary` text).
    let summary = format!(
        "Add expected placeholder '${}' for '{description}' in {} on {date}",
        amount.as_decimal(),
        cat.name
    );
    AssistantProposal {
        summary,
        action: AssistantAction::CreateExpectedPlaceholder {
            date,
            amount,
            description,
            category_id: cat.id.clone(),
            comment: non_empty_opt(wire.comment.as_deref()),
        },
    }
}

/// Maximum pending items allowed in a single batch paste confirmation.
const MAX_BATCH_PENDING_ITEMS: usize = 50;

fn normalize_placeholders(
    wire: &WireAssistantProposal,
    cat_by_id: &HashMap<&str, &TriagePromptCategory>,
    ctx: &AssistantContext,
) -> AssistantProposal {
    let fallback_cat = ctx
        .categories
        .iter()
        .find(|c| c.is_rollover)
        .or_else(|| ctx.categories.first());
    let Some(fallback) = fallback_cat else {
        return clarify("No budget categories exist yet — set up a budget first.".to_owned());
    };

    let mut items = Vec::new();
    let mut total = Money::ZERO;
    for raw in wire.items.iter().take(MAX_BATCH_PENDING_ITEMS) {
        let Some(amount) = raw.amount.as_deref().and_then(parse_positive_money) else {
            continue;
        };
        let description = non_empty_opt(raw.description.as_deref())
            .unwrap_or_else(|| "Pending expense".to_owned());
        let date = raw
            .date
            .as_deref()
            .and_then(|s| NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d").ok())
            .unwrap_or(ctx.today);
        let cat = raw
            .category_id
            .as_deref()
            .map(str::trim)
            .and_then(|id| cat_by_id.get(id).copied())
            .unwrap_or(fallback);
        total += amount;
        items.push(PendingPlaceholderItem {
            date,
            amount,
            description,
            category_id: cat.id.clone(),
            comment: non_empty_opt(raw.comment.as_deref()),
        });
    }

    if items.is_empty() {
        return clarify(
            "Could not extract any pending transactions with positive dollar amounts.".to_owned(),
        );
    }
    if items.len() == 1 {
        let single = items.remove(0);
        let cat_name = cat_by_id
            .get(single.category_id.as_str())
            .map_or(fallback.name.as_str(), |c| c.name.as_str());
        let summary = format!(
            "Add pending expense '${}' for '{}' in {} on {}",
            single.amount.as_decimal(),
            single.description,
            cat_name,
            single.date
        );
        return AssistantProposal {
            summary,
            action: AssistantAction::CreateExpectedPlaceholder {
                date: single.date,
                amount: single.amount,
                description: single.description,
                category_id: single.category_id,
                comment: single.comment,
            },
        };
    }

    let summary = format!(
        "Add {} pending transactions totaling '${}'",
        items.len(),
        total.as_decimal()
    );
    AssistantProposal {
        summary,
        action: AssistantAction::CreateExpectedPlaceholders { items },
    }
}

fn normalize_spread(
    wire: &WireAssistantProposal,
    date: NaiveDate,
    amount: Option<Money>,
    fund_by_id: &HashMap<&str, &TriagePromptFund>,
    ctx: &AssistantContext,
) -> AssistantProposal {
    let Some(amount) = amount else {
        return clarify(
            "Please include a positive dollar amount for the spread purchase.".to_owned(),
        );
    };
    let description =
        non_empty_opt(wire.description.as_deref()).unwrap_or_else(|| "Large purchase".to_owned());
    let buffer = wire
        .fund_id
        .as_deref()
        .map(str::trim)
        .and_then(|id| fund_by_id.get(id).copied())
        .filter(|f| f.is_buffer)
        .or_else(|| ctx.funds.iter().find(|f| f.is_buffer));

    let Some(buf) = buffer else {
        return clarify(
            "Spreading a purchase requires a buffer fund, and none is configured yet.".to_owned(),
        );
    };
    let months = wire.months.unwrap_or(3).clamp(2, 24);
    let summary = format!(
        "Record '${}' for '{description}' on {date} financed from '{}' over {months} monthly installments",
        amount.as_decimal(),
        buf.name
    );
    AssistantProposal {
        summary,
        action: AssistantAction::RecordLargePurchaseSpread {
            date,
            amount,
            description,
            fund_id: buf.id.clone(),
            months,
        },
    }
}

fn normalize_contribute(
    wire: &WireAssistantProposal,
    date: NaiveDate,
    amount: Option<Money>,
    fund_by_id: &HashMap<&str, &TriagePromptFund>,
) -> AssistantProposal {
    let Some(amount) = amount else {
        return clarify("Please include a positive dollar amount to contribute.".to_owned());
    };
    let Some(fund) = wire
        .fund_id
        .as_deref()
        .map(str::trim)
        .and_then(|id| fund_by_id.get(id).copied())
    else {
        return clarify(
            "I couldn't find that savings fund yet — would you like me to create it first?"
                .to_owned(),
        );
    };
    let summary = format!(
        "Contribute '${}' from rolling Other into '{}' on {date}",
        amount.as_decimal(),
        fund.name
    );
    AssistantProposal {
        summary,
        action: AssistantAction::ContributeToFund {
            date,
            amount,
            fund_id: fund.id.clone(),
        },
    }
}

fn normalize_create_fund(wire: &WireAssistantProposal) -> AssistantProposal {
    let Some(name) = non_empty_opt(wire.fund_name.as_deref())
        .or_else(|| non_empty_opt(wire.description.as_deref()))
    else {
        return clarify("What name should the new savings fund have?".to_owned());
    };
    let summary = format!("Create new $0.00 savings fund '{name}'");
    AssistantProposal {
        summary,
        action: AssistantAction::CreateSavingsFund { name },
    }
}

fn normalize_match(wire: &WireAssistantProposal, ctx: &AssistantContext) -> AssistantProposal {
    let placeholder = wire
        .placeholder_id
        .as_deref()
        .map(str::trim)
        .and_then(|id| ctx.open_placeholders.iter().find(|p| p.id == id));
    let real = wire
        .real_transaction_id
        .as_deref()
        .map(str::trim)
        .and_then(|id| ctx.recent_settled.iter().find(|r| r.id == id));

    match (placeholder, real) {
        (Some(p), Some(r)) if p.id != r.id => {
            let summary = format!(
                "Match expected placeholder '{}' ({}) to settled charge '{}' ({})",
                p.description,
                p.amount.as_decimal(),
                r.description,
                r.amount.as_decimal()
            );
            AssistantProposal {
                summary,
                action: AssistantAction::MatchPlaceholder {
                    placeholder_id: p.id.clone(),
                    real_transaction_id: r.id.clone(),
                },
            }
        }
        _ => clarify(
            "I couldn't uniquely match an open placeholder to a settled transaction — please specify which ones."
                .to_owned(),
        ),
    }
}

/// Deterministic offline heuristic parser used under `AI_MODE=mock` and tests.
/// Runs through [`validate_and_normalize_proposal`] so its guarantees match
/// live Gemini.
#[must_use]
pub fn propose_budget_action_heuristic(
    instruction: &str,
    ctx: &AssistantContext,
) -> AssistantProposal {
    let lower = instruction.to_ascii_lowercase();
    let amount = extract_order_total_or_first_amount(instruction);
    let date = extract_iso_date(instruction).unwrap_or_else(|| ctx.today.to_string());
    let wire = heuristic_wire_proposal(instruction, &lower, amount, date, ctx);
    validate_and_normalize_proposal(wire, ctx)
}

fn empty_wire(action_type: &str) -> WireAssistantProposal {
    WireAssistantProposal {
        action_type: action_type.to_owned(),
        summary: String::new(),
        date: None,
        amount: None,
        description: None,
        category_id: None,
        fund_id: None,
        fund_name: None,
        months: None,
        comment: None,
        placeholder_id: None,
        real_transaction_id: None,
        transaction_id: None,
        answer: None,
        question: None,
        items: Vec::new(),
    }
}

fn heuristic_wire_proposal(
    instruction: &str,
    lower: &str,
    amount: Option<String>,
    date: String,
    ctx: &AssistantContext,
) -> WireAssistantProposal {
    if lower.contains("create") && lower.contains("fund") {
        let mut w = empty_wire("create_savings_fund");
        w.fund_name = extract_fund_name_hint(instruction);
        return w;
    }
    if lower.contains("match") && lower.contains("placeholder") {
        let mut w = empty_wire("match_placeholder");
        w.placeholder_id = ctx.open_placeholders.first().map(|x| x.id.clone());
        w.real_transaction_id = ctx.recent_settled.first().map(|x| x.id.clone());
        return w;
    }
    if lower.contains("spread")
        || lower.contains("charge this off")
        || lower.contains("installment")
        || lower.contains("over the next")
    {
        let mut w = empty_wire("record_large_purchase_spread");
        w.date = Some(date);
        w.amount = amount;
        w.description = Some(clean_field(instruction).chars().take(60).collect());
        w.fund_id = ctx.funds.iter().find(|f| f.is_buffer).map(|f| f.id.clone());
        w.months = Some(extract_months(instruction).unwrap_or(4));
        return w;
    }
    if lower.contains("contribute")
        || (lower.contains("put") && lower.contains("fund"))
        || lower.contains("savings fund")
    {
        let mut w = empty_wire("contribute_to_fund");
        w.date = Some(date);
        w.amount = amount;
        w.fund_id = ctx
            .funds
            .iter()
            .find(|f| lower.contains(&f.name.to_ascii_lowercase()))
            .or_else(|| ctx.funds.iter().find(|f| !f.is_buffer))
            .map(|f| f.id.clone());
        return w;
    }
    if lower.contains("placeholder")
        || lower.contains("reserve")
        || lower.contains("expect")
        || lower.contains("pending")
        || lower.contains("order")
    {
        let mut w = empty_wire("create_expected_placeholder");
        w.date = Some(date);
        w.amount = amount;
        w.description = Some(clean_field(instruction).chars().take(60).collect());
        w.category_id = ctx
            .categories
            .iter()
            .find(|c| !c.is_rollover && lower.contains(&c.name.to_ascii_lowercase()))
            .or_else(|| ctx.categories.iter().find(|c| c.is_rollover))
            .map(|c| c.id.clone());
        return w;
    }
    let mut w = empty_wire("clarify");
    w.question = Some(
        "Try asking to add a placeholder, spread a large purchase over N months, create/contribute to a savings fund, or match a placeholder."
            .to_owned(),
    );
    w
}

fn parse_positive_money(raw: &str) -> Option<Money> {
    let cleaned: String = raw
        .trim()
        .trim_start_matches('$')
        .replace(',', "")
        .trim()
        .to_owned();
    let dec = Decimal::from_str(&cleaned).ok()?;
    if dec <= Decimal::ZERO {
        return None;
    }
    Some(Money::from_decimal(dec.round_dp(2)))
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_owned())
    }
}

fn non_empty_opt(s: Option<&str>) -> Option<String> {
    s.and_then(non_empty)
}

fn clarify(question: String) -> AssistantProposal {
    AssistantProposal {
        summary: question.clone(),
        action: AssistantAction::Clarify { question },
    }
}

/// Prefer an explicit `Grand Total` / `Order Total` / `Total` line in a pasted
/// multi-line order confirmation email before falling back to the first `$`
/// amount in the prompt.
fn extract_order_total_or_first_amount(s: &str) -> Option<String> {
    for line in s.lines() {
        let lower = line.to_ascii_lowercase();
        if (lower.contains("grand total")
            || lower.contains("order total")
            || lower.contains("total:"))
            && !lower.contains("subtotal")
            && let Some(amt) = extract_first_dollar_amount(line)
        {
            return Some(amt);
        }
    }
    extract_first_dollar_amount(s)
}

fn extract_first_dollar_amount(s: &str) -> Option<String> {
    for token in s.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| !c.is_ascii_digit() && c != '$' && c != '.');
        if let Some(rest) = trimmed.strip_prefix('$') {
            let cleaned = rest.replace(',', "");
            if Decimal::from_str(&cleaned).is_ok() {
                return Some(cleaned);
            }
        }
    }
    None
}

fn extract_iso_date(s: &str) -> Option<String> {
    for token in s.split_whitespace() {
        let trimmed = token.trim_matches(|c: char| !c.is_ascii_digit() && c != '-');
        if trimmed.len() == 10 && NaiveDate::parse_from_str(trimmed, "%Y-%m-%d").is_ok() {
            return Some(trimmed.to_owned());
        }
    }
    None
}

fn extract_months(s: &str) -> Option<i32> {
    let words: Vec<String> = s
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    for pair in words.windows(2) {
        if pair[1].starts_with("month") {
            if let Ok(n) = pair[0].parse::<i32>() {
                return Some(n);
            }
            let word_num = match pair[0].as_str() {
                "two" => Some(2),
                "three" => Some(3),
                "four" => Some(4),
                "five" => Some(5),
                "six" => Some(6),
                "twelve" => Some(12),
                _ => None,
            };
            if word_num.is_some() {
                return word_num;
            }
        }
    }
    None
}

fn extract_fund_name_hint(s: &str) -> Option<String> {
    let lower = s.to_ascii_lowercase();
    let idx = lower.find("fund")?;
    let prefix = s[..idx].trim();
    let words: Vec<&str> = prefix
        .split_whitespace()
        .filter(|w| {
            !matches!(
                w.to_ascii_lowercase().as_str(),
                "create" | "add" | "start" | "make" | "a" | "an" | "new" | "my" | "savings"
            )
        })
        .collect();
    if words.is_empty() {
        None
    } else {
        Some(words.join(" "))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

    use super::*;

    fn money(s: &str) -> Money {
        Money::from_decimal(Decimal::from_str(s).expect("decimal"))
    }

    fn sample_ctx() -> AssistantContext {
        AssistantContext {
            today: NaiveDate::from_ymd_opt(2026, 12, 1).expect("date"),
            categories: vec![
                TriagePromptCategory {
                    id: "cat-groceries".to_owned(),
                    name: "Groceries".to_owned(),
                    is_fixed: false,
                    is_rollover: false,
                    monthly_budget: money("500.00"),
                },
                TriagePromptCategory {
                    id: "cat-other".to_owned(),
                    name: "Other".to_owned(),
                    is_fixed: false,
                    is_rollover: true,
                    monthly_budget: money("400.00"),
                },
            ],
            funds: vec![
                TriagePromptFund {
                    id: "fund-buffer".to_owned(),
                    name: "Emergency Buffer".to_owned(),
                    is_buffer: true,
                    balance: money("15000.00"),
                },
                TriagePromptFund {
                    id: "fund-piano".to_owned(),
                    name: "Piano".to_owned(),
                    is_buffer: false,
                    balance: money("0.00"),
                },
            ],
            open_placeholders: vec![AssistantTxnRef {
                id: "tx-ph-1".to_owned(),
                date: "2026-12-15".to_owned(),
                amount: money("-3000.00"),
                description: "Piano placeholder".to_owned(),
                category_name: Some("Other".to_owned()),
            }],
            recent_settled: vec![AssistantTxnRef {
                id: "tx-real-1".to_owned(),
                date: "2026-12-16".to_owned(),
                amount: money("-2985.00"),
                description: "SWEETWATER DIGITAL PIANO".to_owned(),
                category_name: None,
            }],
            learned_examples: Vec::new(),
        }
    }

    #[test]
    fn heuristic_parses_piano_spread_over_four_months() {
        let ctx = sample_ctx();
        let prop = propose_budget_action_heuristic(
            "I am about to buy a $3,000 piano keyboard, charge this off over the next four months",
            &ctx,
        );
        match prop.action {
            AssistantAction::RecordLargePurchaseSpread {
                amount,
                fund_id,
                months,
                ..
            } => {
                assert_eq!(amount, money("3000.00"));
                assert_eq!(fund_id, "fund-buffer");
                assert_eq!(months, 4);
            }
            other => panic!("expected RecordLargePurchaseSpread, got {other:?}"),
        }
    }

    #[test]
    fn heuristic_parses_placeholder_contribution_create_and_match() {
        let ctx = sample_ctx();

        let ph = propose_budget_action_heuristic(
            "Add a $450.50 placeholder on 2026-12-15 for Groceries",
            &ctx,
        );
        assert!(matches!(
            ph.action,
            AssistantAction::CreateExpectedPlaceholder {
                date,
                amount,
                ref category_id,
                ..
            } if date == NaiveDate::from_ymd_opt(2026, 12, 15).unwrap()
                && amount == money("450.50")
                && category_id == "cat-groceries"
        ));

        let contrib = propose_budget_action_heuristic("Put $400 into my Piano savings fund", &ctx);
        assert!(matches!(
            contrib.action,
            AssistantAction::ContributeToFund {
                amount,
                ref fund_id,
                ..
            } if amount == money("400.00") && fund_id == "fund-piano"
        ));

        let create = propose_budget_action_heuristic("Create a new Travel savings fund", &ctx);
        assert!(matches!(
            create.action,
            AssistantAction::CreateSavingsFund { ref name } if name == "Travel"
        ));

        let matched =
            propose_budget_action_heuristic("Match placeholder to Sweetwater charge", &ctx);
        assert!(matches!(
            matched.action,
            AssistantAction::MatchPlaceholder {
                ref placeholder_id,
                ref real_transaction_id,
            } if placeholder_id == "tx-ph-1" && real_transaction_id == "tx-real-1"
        ));
    }

    #[test]
    fn validator_rejects_hallucinated_ids_and_non_buffer_spread() {
        let ctx = sample_ctx();

        // Non-buffer fund ID on spread redirects to real buffer fund, clamps
        // months, and ignores spoofed LLM summary text.
        let spread = validate_and_normalize_proposal(
            WireAssistantProposal {
                action_type: "record_large_purchase_spread".to_owned(),
                summary: "Spoofed summary: charge $1.00 over 99 months".to_owned(),
                date: Some("2026-12-05".to_owned()),
                amount: Some("1200.00".to_owned()),
                description: Some("Desk".to_owned()),
                category_id: None,
                fund_id: Some("fund-piano".to_owned()),
                fund_name: None,
                months: Some(99),
                comment: None,
                placeholder_id: None,
                real_transaction_id: None,
                transaction_id: None,
                answer: None,
                question: None,
                items: Vec::new(),
            },
            &ctx,
        );
        assert!(spread.summary.contains("1200.00"));
        assert!(spread.summary.contains("24 monthly installments"));
        assert!(spread.summary.contains("Emergency Buffer"));
        assert!(matches!(
            spread.action,
            AssistantAction::RecordLargePurchaseSpread {
                ref fund_id,
                months: 24,
                ..
            } if fund_id == "fund-buffer"
        ));

        // Hallucinated fund ID on contribute downgrades safely to Clarify.
        let bad_contrib = validate_and_normalize_proposal(
            WireAssistantProposal {
                action_type: "contribute_to_fund".to_owned(),
                summary: String::new(),
                date: None,
                amount: Some("200.00".to_owned()),
                description: None,
                category_id: None,
                fund_id: Some("fund-nonexistent".to_owned()),
                fund_name: None,
                months: None,
                comment: None,
                placeholder_id: None,
                real_transaction_id: None,
                transaction_id: None,
                answer: None,
                question: None,
                items: Vec::new(),
            },
            &ctx,
        );
        assert!(matches!(
            bad_contrib.action,
            AssistantAction::Clarify { .. }
        ));
    }

    #[test]
    fn parse_assistant_response_skips_thought_parts() {
        let raw = r#"{
            "candidates": [{
                "content": {
                    "parts": [
                        { "text": "thinking...", "thought": true },
                        { "text": "{\"action_type\":\"create_savings_fund\",\"summary\":\"Create Piano fund\",\"fund_name\":\"Piano\"}" }
                    ]
                }
            }]
        }"#;
        let wire = parse_assistant_gemini_response(raw).expect("parses JSON");
        assert_eq!(wire.action_type, "create_savings_fund");
        assert_eq!(wire.fund_name.as_deref(), Some("Piano"));
    }

    #[test]
    fn heuristic_treats_pasted_pending_amazon_order_email_as_expected_placeholder() {
        let ctx = sample_ctx();
        let email = "Add as a pending payment:\nAmazon.com Order Confirmation\nSubtotal: $42.00\nEstimated tax: $6.20\nOrder Total: $48.20\nArriving Dec 9 — Travel adapter";
        let proposal = propose_budget_action_heuristic(email, &ctx);
        assert!(
            matches!(
                proposal.action,
                AssistantAction::CreateExpectedPlaceholder { amount, .. }
                if amount == Money::from_minor(4_820)
            ),
            "expected CreateExpectedPlaceholder for $48.20 Order Total, got {:?}",
            proposal.action
        );
    }

    #[test]
    fn batch_pending_placeholders_normalize_multiple_items_and_fallback_unknown_category() {
        let ctx = sample_ctx();
        let mut wire = empty_wire("create_expected_placeholders");
        wire.items = vec![
            WirePendingItem {
                date: Some("2026-12-05".to_owned()),
                amount: Some("29.24".to_owned()),
                description: Some("SHOPRITE".to_owned()),
                category_id: Some("cat-groceries".to_owned()),
                comment: None,
            },
            WirePendingItem {
                date: None, // defaults to today
                amount: Some("16.65".to_owned()),
                description: Some("AMAZON MARKETPLACE".to_owned()),
                category_id: Some("cat-hallucinated".to_owned()), // falls back to Other
                comment: None,
            },
        ];
        let proposal = validate_and_normalize_proposal(wire, &ctx);
        assert!(proposal.summary.contains("2 pending transactions"));
        assert!(proposal.summary.contains("45.89"));
        match proposal.action {
            AssistantAction::CreateExpectedPlaceholders { items } => {
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].category_id, "cat-groceries");
                assert_eq!(items[1].category_id, "cat-other");
                assert_eq!(items[1].date, ctx.today);
            }
            other => panic!("expected CreateExpectedPlaceholders, got {other:?}"),
        }
    }

    #[test]
    fn prompt_embeds_docs_and_new_agentic_actions_validate_strictly() {
        let ctx = sample_ctx();
        let prompt = render_assistant_prompt("How do I spread a yearly bill?", &ctx);
        assert!(prompt.contains("APP DOCUMENTATION (USER GUIDE)"));
        assert!(prompt.contains("APP DOCUMENTATION (TECHNICAL GUIDE)"));
        assert!(prompt.contains("Paste Pending"));

        // AnswerQuestion
        let mut ans = empty_wire("answer_question");
        ans.answer = Some("Use Spread over N months via repayment_obligation.".to_owned());
        let p_ans = validate_and_normalize_proposal(ans, &ctx);
        assert!(matches!(
            p_ans.action,
            AssistantAction::AnswerQuestion { .. }
        ));

        // CreateSettledTransaction
        let mut settled = empty_wire("create_settled_transaction");
        settled.amount = Some("32.33".to_owned());
        settled.description = Some("Renter's Insurance".to_owned());
        settled.category_id = Some("cat-groceries".to_owned());
        let p_settled = validate_and_normalize_proposal(settled, &ctx);
        assert!(matches!(
            p_settled.action,
            AssistantAction::CreateSettledTransaction { .. }
        ));

        // DeleteTransaction rejects unknown IDs and accepts known context IDs.
        let mut bad_del = empty_wire("delete_transaction");
        bad_del.transaction_id = Some("hallucinated-id".to_owned());
        assert!(matches!(
            validate_and_normalize_proposal(bad_del, &ctx).action,
            AssistantAction::Clarify { .. }
        ));
    }
}
