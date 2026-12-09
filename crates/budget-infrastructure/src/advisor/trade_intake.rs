//! Gemini & offline-heuristic parser for pasted brokerage trade / transfer
//! confirmation emails (Morgan Stanley, Fidelity, Schwab, etc.)
//! (`BUDGET-MONEY-1`, `BUDGET-PLAID-TOKEN-VAULT-1`, `ORCH-NEW-PATH-TESTS-1`).
//!
//! Pure proposal step — NEVER mutates database state. All monetary and share
//! values are parsed into exact `rust_decimal::Decimal` (never `f64`).

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;

use budget_domain::auth::SecretVault;
use budget_domain::portfolio::AdvisorError;

use super::gemini::{GEMINI_API_BASE, GEMINI_API_KEY_SECRET, redact, summarize_gemini_error};
use super::wire::GeminiResponse;

/// Kind of portfolio trade or cash movement parsed from a confirmation email.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TradeEventKind {
    /// Purchase of shares (increases shares, decreases account cash if total given).
    Buy,
    /// Sale of shares (decreases shares, increases account cash if proceeds given).
    Sell,
    /// Reinvested dividend (DRIP: increases shares and cost basis, zero cash delta).
    DripReinvest,
    /// Cash deposit / transfer into the account.
    Deposit,
    /// Cash withdrawal / transfer out of the account.
    Withdrawal,
    /// Cash dividend paid into account cash (no share change).
    DividendCash,
}

impl TradeEventKind {
    /// Canonical lowercase label for wire DTOs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Buy => "buy",
            Self::Sell => "sell",
            Self::DripReinvest => "drip_reinvest",
            Self::Deposit => "deposit",
            Self::Withdrawal => "withdrawal",
            Self::DividendCash => "dividend_cash",
        }
    }
}

/// One parsed trade or cash movement delta (exact `Decimal`, `BUDGET-MONEY-1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedTradeAction {
    /// Trade or cash transfer kind.
    pub kind: TradeEventKind,
    /// Optional validated uppercase ticker symbol (required for buy/sell/DRIP).
    pub ticker: Option<String>,
    /// Signed share quantity delta (positive for buy/DRIP, negative for sell).
    pub shares_delta: Option<Decimal>,
    /// Signed cost-basis delta in USD (optional).
    pub cost_basis_delta: Option<Decimal>,
    /// Signed cash-balance delta in USD (positive for deposit/sell/dividend, negative for buy/withdrawal).
    pub cash_delta: Option<Decimal>,
    /// Short human explanation.
    pub note: String,
}

/// Structured output returned by Gemini or the offline heuristic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TradeConfirmationProposal {
    /// Plain-English summary of all parsed actions.
    pub summary: String,
    /// Parsed trade / cash delta actions.
    pub actions: Vec<ParsedTradeAction>,
    /// Any ambiguities or warnings for user review.
    pub warnings: Vec<String>,
}

/// Gemini-backed confirmation email parser (reuses the vault-backed
/// `GEMINI_API_KEY` and `wire::GeminiResponse` thinking-part filtering).
pub struct GeminiTradeIntake {
    vault: Arc<dyn SecretVault>,
    model_id: String,
}

impl GeminiTradeIntake {
    /// Construct a new Gemini trade confirmation parser.
    #[must_use]
    pub fn new(vault: Arc<dyn SecretVault>, model_id: String) -> Self {
        Self { vault, model_id }
    }

    /// Parse scrubbed trade/transfer confirmation text into exact decimal deltas.
    ///
    /// # Errors
    /// Returns [`AdvisorError`] on missing API key, rate-limit, network error,
    /// or malformed JSON output.
    pub async fn parse(
        &self,
        account_label: &str,
        scrubbed_text: &str,
        existing_tickers: &[String],
    ) -> Result<TradeConfirmationProposal, AdvisorError> {
        let api_key = self
            .vault
            .get_secret(GEMINI_API_KEY_SECRET)
            .await
            .map_err(|e| AdvisorError::SecretVault(format!("vault read failed: {e}")))?;
        let key = api_key.trim().to_owned();
        if key.is_empty() {
            return Err(AdvisorError::Unavailable(
                "GEMINI_API_KEY is empty".to_owned(),
            ));
        }

        let prompt = build_trade_prompt(account_label, existing_tickers);
        let body = json!({
            "systemInstruction": {
                "parts": [{ "text": super::with_no_fabrication_rule(&prompt) }]
            },
            "contents": [{
                "role": "user",
                "parts": [{ "text": scrubbed_text }]
            }],
            "generationConfig": {
                "responseMimeType": "application/json",
                "responseSchema": trade_response_schema()
            }
        });

        let url = format!("{GEMINI_API_BASE}/{}:generateContent", self.model_id);
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(45))
            .build()
            .map_err(|e| AdvisorError::Unavailable(format!("http client build failed: {e}")))?;

        let resp = client
            .post(&url)
            .header("x-goog-api-key", key.as_str())
            .json(&body)
            .send()
            .await
            .map_err(|e| AdvisorError::Unavailable(redact(&e.to_string(), &key)))?;

        let status = resp.status();
        let raw_body = resp.text().await.unwrap_or_default();
        if status.as_u16() == 429 {
            return Err(AdvisorError::RateLimited(summarize_gemini_error(
                &raw_body, &key,
            )));
        }
        if !status.is_success() {
            return Err(AdvisorError::Api(format!(
                "HTTP {status}: {}",
                summarize_gemini_error(&raw_body, &key)
            )));
        }

        parse_gemini_trade_response(&raw_body)
    }
}

fn build_trade_prompt(account_label: &str, existing_tickers: &[String]) -> String {
    let holdings_hint = if existing_tickers.is_empty() {
        "none yet".to_owned()
    } else {
        existing_tickers.join(", ")
    };
    format!(
        "You extract exact share and cash deltas from brokerage trade, dividend, or transfer confirmation emails.\n\
         Target account: {account_label}\n\
         Existing tickers in this account: {holdings_hint}\n\n\
         Rules:\n\
         1. All numbers MUST be exact decimal strings (e.g. \"12.5\", \"-5\", \"3500.00\"), never formatted with '$' or commas.\n\
         2. For 'buy': shares_delta is POSITIVE, cost_basis_delta is POSITIVE (total purchase price), cash_delta is NEGATIVE (total cash spent, or null if funded externally).\n\
         3. For 'sell': shares_delta is NEGATIVE, cash_delta is POSITIVE (net proceeds).\n\
         4. For 'drip_reinvest': shares_delta is POSITIVE, cost_basis_delta is POSITIVE (reinvested amount), cash_delta is \"0\".\n\
         5. For 'deposit' or 'dividend_cash': cash_delta is POSITIVE, ticker/shares_delta null (or ticker set for dividend_cash).\n\
         6. For 'withdrawal': cash_delta is NEGATIVE.\n\
         7. Never invent missing numbers; add a warning if anything is ambiguous.\n"
    )
}

fn trade_response_schema() -> serde_json::Value {
    json!({
        "type": "OBJECT",
        "properties": {
            "summary": { "type": "STRING" },
            "warnings": {
                "type": "ARRAY",
                "items": { "type": "STRING" }
            },
            "actions": {
                "type": "ARRAY",
                "items": {
                    "type": "OBJECT",
                    "properties": {
                        "kind": {
                            "type": "STRING",
                            "enum": ["buy", "sell", "drip_reinvest", "deposit", "withdrawal", "dividend_cash"]
                        },
                        "ticker": { "type": "STRING", "nullable": true },
                        "shares_delta": { "type": "STRING", "nullable": true },
                        "cost_basis_delta": { "type": "STRING", "nullable": true },
                        "cash_delta": { "type": "STRING", "nullable": true },
                        "note": { "type": "STRING" }
                    },
                    "required": ["kind", "note"]
                }
            }
        },
        "required": ["summary", "actions"]
    })
}

#[derive(Debug, Deserialize)]
struct WireTradeWrapper {
    #[serde(default)]
    summary: String,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    actions: Vec<WireTradeAction>,
}

#[derive(Debug, Deserialize)]
struct WireTradeAction {
    kind: TradeEventKind,
    #[serde(default)]
    ticker: Option<String>,
    #[serde(default)]
    shares_delta: Option<String>,
    #[serde(default)]
    cost_basis_delta: Option<String>,
    #[serde(default)]
    cash_delta: Option<String>,
    #[serde(default)]
    note: String,
}

/// Pure response decoder for Gemini trade confirmation JSON (skipping
/// thinking-model `thought: true` parts).
///
/// # Errors
/// Returns [`AdvisorError::Parse`] on invalid JSON or decimal syntax.
pub fn parse_gemini_trade_response(
    raw_body: &str,
) -> Result<TradeConfirmationProposal, AdvisorError> {
    let envelope: GeminiResponse = serde_json::from_str(raw_body)
        .map_err(|e| AdvisorError::Parse(format!("envelope decode failed: {e}")))?;
    let candidate = envelope
        .candidates
        .into_iter()
        .next()
        .ok_or_else(|| AdvisorError::Parse("no candidates in Gemini response".to_owned()))?;
    let text: String = candidate
        .content
        .parts
        .into_iter()
        .filter(|p| !p.thought && !p.text.trim().is_empty())
        .map(|p| p.text)
        .collect();
    if text.trim().is_empty() {
        return Err(AdvisorError::Parse(
            "no non-thought text parts in Gemini response".to_owned(),
        ));
    }
    let clean = strip_code_fences(&text);
    let parsed: WireTradeWrapper = serde_json::from_str(&clean)
        .map_err(|e| AdvisorError::Parse(format!("trade JSON decode failed: {e}")))?;

    let mut actions = Vec::with_capacity(parsed.actions.len());
    for raw in parsed.actions {
        let ticker = raw
            .ticker
            .map(|t| t.trim().to_ascii_uppercase().replace('-', "."))
            .filter(|t| !t.is_empty());
        actions.push(ParsedTradeAction {
            kind: raw.kind,
            ticker,
            shares_delta: parse_opt_dec(raw.shares_delta.as_deref()),
            cost_basis_delta: parse_opt_dec(raw.cost_basis_delta.as_deref()),
            cash_delta: parse_opt_dec(raw.cash_delta.as_deref()),
            note: raw.note.trim().to_owned(),
        });
    }

    Ok(TradeConfirmationProposal {
        summary: if parsed.summary.trim().is_empty() {
            format!("Parsed {} trade/cash action(s).", actions.len())
        } else {
            parsed.summary.trim().to_owned()
        },
        actions,
        warnings: parsed
            .warnings
            .into_iter()
            .map(|w| w.trim().to_owned())
            .filter(|w| !w.is_empty())
            .collect(),
    })
}

fn strip_code_fences(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with("```") {
        return trimmed.to_owned();
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    let start = usize::from(lines.first().is_some_and(|l| l.starts_with("```")));
    let end = if lines.last().is_some_and(|l| l.trim() == "```") {
        lines.len().saturating_sub(1)
    } else {
        lines.len()
    };
    lines.get(start..end).unwrap_or_default().join("\n")
}

fn parse_opt_dec(raw: Option<&str>) -> Option<Decimal> {
    let cleaned: String = raw?
        .trim()
        .chars()
        .filter(|c| !matches!(c, '$' | ',' | ' ' | '+'))
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    Decimal::from_str(&cleaned).ok()
}

/// Deterministic offline heuristic parser used when `AI_MODE=mock` (and in
/// zero-network unit tests).
#[must_use]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
pub fn parse_trade_confirmation_heuristic(scrubbed_text: &str) -> TradeConfirmationProposal {
    let mut actions = Vec::new();
    let mut warnings = Vec::new();

    for raw_line in scrubbed_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        let dollar_amount = extract_first_dollar(line);
        let shares_qty = extract_shares_qty(line);
        let ticker = extract_ticker_token(line);

        if lower.contains("reinvest") || lower.contains("drip") {
            if let (Some(sym), Some(qty)) = (ticker, shares_qty) {
                actions.push(ParsedTradeAction {
                    kind: TradeEventKind::DripReinvest,
                    ticker: Some(sym.clone()),
                    shares_delta: Some(qty.abs()),
                    cost_basis_delta: dollar_amount.map(|d| d.abs()),
                    cash_delta: Some(Decimal::ZERO),
                    note: format!("DRIP reinvested {} shares of {sym}", qty.abs().normalize()),
                });
            }
        } else if lower.contains("bought") || lower.contains("buy") || lower.contains("purchased") {
            if let (Some(sym), Some(qty)) = (ticker, shares_qty) {
                let total = dollar_amount.map(|d| d.abs());
                actions.push(ParsedTradeAction {
                    kind: TradeEventKind::Buy,
                    ticker: Some(sym.clone()),
                    shares_delta: Some(qty.abs()),
                    cost_basis_delta: total,
                    cash_delta: total.map(|t| -t),
                    note: format!("Bought {} shares of {sym}", qty.abs().normalize()),
                });
            }
        } else if lower.contains("sold") || lower.contains("sell") {
            if let (Some(sym), Some(qty)) = (ticker, shares_qty) {
                let proceeds = dollar_amount.map(|d| d.abs());
                actions.push(ParsedTradeAction {
                    kind: TradeEventKind::Sell,
                    ticker: Some(sym.clone()),
                    shares_delta: Some(-qty.abs()),
                    cost_basis_delta: None,
                    cash_delta: proceeds,
                    note: format!("Sold {} shares of {sym}", qty.abs().normalize()),
                });
            }
        } else if lower.contains("dividend") {
            if let Some(amt) = dollar_amount {
                actions.push(ParsedTradeAction {
                    kind: TradeEventKind::DividendCash,
                    ticker,
                    shares_delta: None,
                    cost_basis_delta: None,
                    cash_delta: Some(amt.abs()),
                    note: format!("Cash dividend +${}", amt.abs().normalize()),
                });
            }
        } else if lower.contains("deposit")
            || lower.contains("transfer in")
            || lower.contains("ach credit")
        {
            if let Some(amt) = dollar_amount {
                actions.push(ParsedTradeAction {
                    kind: TradeEventKind::Deposit,
                    ticker: None,
                    shares_delta: None,
                    cost_basis_delta: None,
                    cash_delta: Some(amt.abs()),
                    note: format!("Cash deposit +${}", amt.abs().normalize()),
                });
            }
        } else if (lower.contains("withdraw")
            || lower.contains("transfer out")
            || lower.contains("ach debit"))
            && let Some(amt) = dollar_amount
        {
            actions.push(ParsedTradeAction {
                kind: TradeEventKind::Withdrawal,
                ticker: None,
                shares_delta: None,
                cost_basis_delta: None,
                cash_delta: Some(-amt.abs()),
                note: format!("Cash withdrawal -${}", amt.abs().normalize()),
            });
        }
    }

    if actions.is_empty() {
        warnings.push(
            "Could not extract a clear buy/sell/DRIP/deposit/withdrawal from the pasted text."
                .to_owned(),
        );
    }

    let summary = if actions.is_empty() {
        "No trade or cash actions detected.".to_owned()
    } else {
        format!("Detected {} action(s) ready for review.", actions.len())
    };

    TradeConfirmationProposal {
        summary,
        actions,
        warnings,
    }
}

fn extract_first_dollar(line: &str) -> Option<Decimal> {
    for tok in line.split_whitespace() {
        let cleaned = tok.trim_matches(|c: char| matches!(c, '(' | ')' | '.' | ',' | ';'));
        if let Some(rest) = cleaned.strip_prefix('$') {
            let num: String = rest.chars().filter(|c| *c != ',').collect();
            if let Ok(d) = Decimal::from_str(&num) {
                return Some(d);
            }
        }
    }
    None
}

fn extract_shares_qty(line: &str) -> Option<Decimal> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    for (idx, tok) in tokens.iter().enumerate() {
        let clean = tok.trim_matches(|c: char| matches!(c, ',' | ';' | '(' | ')'));
        if clean.starts_with('$') {
            continue;
        }
        if let Ok(d) = Decimal::from_str(clean)
            && d > Decimal::ZERO
        {
            // Prefer number immediately preceding "share(s)" or following "bought/sold/reinvested".
            let next_is_shares = tokens
                .get(idx + 1)
                .is_some_and(|n| n.to_ascii_lowercase().starts_with("share"));
            let prev_is_verb = idx > 0
                && matches!(
                    tokens[idx - 1].to_ascii_lowercase().as_str(),
                    "bought" | "buy" | "sold" | "sell" | "reinvested" | "purchased" | "dividend"
                );
            if next_is_shares || prev_is_verb {
                return Some(d);
            }
        }
    }
    None
}

fn extract_ticker_token(line: &str) -> Option<String> {
    const STOPWORDS: &[&str] = &[
        "USD", "ETF", "IRA", "ROTH", "DRIP", "ACH", "BUY", "SELL", "SOLD", "FOR", "THE", "AND",
        "OF", "ON", "AT", "IN", "TO", "MS", "LLC", "INC", "SHARES",
    ];
    for tok in line.split_whitespace() {
        let clean = tok
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '-')
            .replace('-', ".");
        if (1..=5).contains(&clean.len())
            && clean.chars().all(|c| c.is_ascii_uppercase() || c == '.')
            && clean.chars().any(|c| c.is_ascii_uppercase())
            && !clean.starts_with('.')
            && !clean.ends_with('.')
            && !STOPWORDS.contains(&clean.as_str())
        {
            return Some(clean);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn heuristic_parses_buy_sell_drip_and_deposit_confirmations() {
        let text = "\
Bought 12.5 shares of VTI for $3,500.00
Sold 5 shares of AAPL for $1,125.00
Reinvested dividend 0.42 shares of SCHD ($33.60)
Deposited $2,000.00 via ACH
";
        let out = parse_trade_confirmation_heuristic(text);
        assert!(out.warnings.is_empty());
        assert_eq!(out.actions.len(), 4);

        assert_eq!(out.actions[0].kind, TradeEventKind::Buy);
        assert_eq!(out.actions[0].ticker.as_deref(), Some("VTI"));
        assert_eq!(
            out.actions[0].shares_delta,
            Some(Decimal::from_str("12.5").unwrap())
        );
        assert_eq!(
            out.actions[0].cash_delta,
            Some(Decimal::from_str("-3500.00").unwrap())
        );

        assert_eq!(out.actions[1].kind, TradeEventKind::Sell);
        assert_eq!(out.actions[1].ticker.as_deref(), Some("AAPL"));
        assert_eq!(
            out.actions[1].shares_delta,
            Some(Decimal::from_str("-5").unwrap())
        );
        assert_eq!(
            out.actions[1].cash_delta,
            Some(Decimal::from_str("1125.00").unwrap())
        );

        assert_eq!(out.actions[2].kind, TradeEventKind::DripReinvest);
        assert_eq!(out.actions[2].ticker.as_deref(), Some("SCHD"));
        assert_eq!(
            out.actions[2].shares_delta,
            Some(Decimal::from_str("0.42").unwrap())
        );
        assert_eq!(out.actions[2].cash_delta, Some(Decimal::ZERO));

        assert_eq!(out.actions[3].kind, TradeEventKind::Deposit);
        assert_eq!(
            out.actions[3].cash_delta,
            Some(Decimal::from_str("2000.00").unwrap())
        );
    }

    #[test]
    fn decodes_gemini_trade_response_skipping_thought_part() {
        let inner = json!({
            "summary": "Morgan Stanley buy of VOO",
            "warnings": [],
            "actions": [{
                "kind": "buy",
                "ticker": "BRK-B",
                "shares_delta": "3.25",
                "cost_basis_delta": "1462.50",
                "cash_delta": "-1462.50",
                "note": "Bought 3.25 shares of BRK.B"
            }]
        })
        .to_string();

        let envelope = json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "text": "thinking...", "thought": true },
                        { "text": inner }
                    ]
                }
            }]
        })
        .to_string();

        let parsed = parse_gemini_trade_response(&envelope).unwrap();
        assert_eq!(parsed.actions.len(), 1);
        assert_eq!(parsed.actions[0].ticker.as_deref(), Some("BRK.B"));
        assert_eq!(
            parsed.actions[0].shares_delta,
            Some(Decimal::from_str("3.25").unwrap())
        );
    }
}
