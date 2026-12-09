//! Lunch Money API v2 client (`https://api.lunchmoney.dev/v2`) with
//! offline `LUNCH_MONEY_MODE=mock` fixtures (`BUDGET-MONEY-1`,
//! `ARCH-UTC-TIMESTAMPS-1`, `ORCH-NEW-PATH-TESTS-1`).
//!
//! Fetches:
//! - `GET /v2/transactions` — settled bank & credit card transactions (skips
//!   `is_pending == true`), normalized to exact `Money` (negative = expense,
//!   positive = inflow) with stable `lm:<id>` dedup keys.
//! - `GET /v2/plaid_accounts` — connected account balances and health status
//!   (`active`, `relink`, `error`, `not_found`, `not_supported`) across `BofA`,
//!   Synchrony, Fidelity, Schwab, and Morgan Stanley Online.

use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;

use budget_domain::{ExternalConnectionStatus, Money};

/// Default Lunch Money API v2 base URL.
pub const LUNCH_MONEY_API_BASE: &str = "https://api.lunchmoney.dev/v2";

/// One settled transaction fetched from Lunch Money v2 (already sign-normalized
/// to internal convention: negative = expense, positive = inflow).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LunchMoneyTransaction {
    /// Stable dedup key (`"lm:<id>"`) stored in `transactions.plaid_transaction_id`.
    pub dedup_key: String,
    /// Transaction calendar date.
    pub date: NaiveDate,
    /// Raw payee/description (caller scrubs PII before persistence).
    pub payee: String,
    /// Signed exact `Money` (negative = expense, positive = inflow).
    pub amount: Money,
    /// Optional notes from Lunch Money.
    pub notes: Option<String>,
    /// Whether Lunch Money marked this row as income.
    pub is_income: bool,
}

/// One Plaid-connected account balance + health snapshot from Lunch Money v2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LunchMoneyAccountHealth {
    /// Lunch Money account id (`"lm:<id>"`).
    pub external_account_id: String,
    /// Institution display name (e.g. `"Morgan Stanley Online"`).
    pub institution_name: String,
    /// Account display name (caller sanitizes any account number before persistence).
    pub account_label: String,
    /// Normalized type (`"checking"`, `"savings"`, `"credit"`, `"investment"`, `"other"`).
    pub account_type: String,
    /// Mapped connection health status.
    pub status: ExternalConnectionStatus,
    /// Reported current balance (`BUDGET-MONEY-1` exact Decimal).
    pub reported_balance: Option<Money>,
    /// Last successful Plaid balance update timestamp (UTC).
    pub last_synced_at: Option<DateTime<Utc>>,
    /// Optional status/error note.
    pub error_message: Option<String>,
}

/// Combined Lunch Money v2 fetch payload.
#[derive(Debug, Clone, Default)]
pub struct LunchMoneySyncPayload {
    /// Settled transactions (`is_pending == false`).
    pub transactions: Vec<LunchMoneyTransaction>,
    /// Number of pending transactions skipped.
    pub skipped_pending: usize,
    /// Account balances and connection health rows.
    pub accounts: Vec<LunchMoneyAccountHealth>,
    /// Whether this sync ran against offline mock fixtures.
    pub is_mock: bool,
}

#[derive(Debug, Deserialize)]
struct WireTransactionsResp {
    #[serde(default)]
    transactions: Vec<WireTransaction>,
}

#[derive(Debug, Deserialize)]
struct WireTransaction {
    id: i64,
    date: String,
    #[serde(default)]
    payee: String,
    amount: serde_json::Value,
    #[serde(default)]
    is_pending: bool,
    #[serde(default)]
    status: String,
    #[serde(default)]
    is_income: bool,
    #[serde(default)]
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WirePlaidAccountsResp {
    #[serde(default)]
    plaid_accounts: Vec<WirePlaidAccount>,
}

#[derive(Debug, Deserialize)]
struct WirePlaidAccount {
    id: i64,
    #[serde(default)]
    institution_name: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(rename = "type", default)]
    acct_type: String,
    #[serde(default)]
    subtype: Option<String>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    balance: Option<serde_json::Value>,
    #[serde(default)]
    balance_last_update: Option<String>,
    #[serde(default)]
    last_import: Option<String>,
}

/// Lunch Money API v2 HTTP client (or offline mock fixture driver).
pub struct LunchMoneyClient {
    base_url: String,
    api_token: Option<String>,
    mock_mode: bool,
}

impl LunchMoneyClient {
    /// Build from environment (`LUNCH_MONEY_MODE=mock` or `LUNCH_MONEY_API_KEY`).
    #[must_use]
    pub fn from_env() -> Self {
        let mock_mode = std::env::var("LUNCH_MONEY_MODE").as_deref() == Ok("mock");
        let api_token = std::env::var("LUNCH_MONEY_API_KEY")
            .ok()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty());
        let base_url = std::env::var("LUNCH_MONEY_API_BASE")
            .ok()
            .map(|s| s.trim().trim_end_matches('/').to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| LUNCH_MONEY_API_BASE.to_owned());
        Self {
            base_url,
            api_token,
            mock_mode,
        }
    }

    /// Fetch transactions (`start_date..=end_date`) and Plaid account health in
    /// parallel (`ARCH-PARALLEL-INDEPENDENT-1`).
    ///
    /// # Errors
    /// Returns a human-readable error string (with API token redacted) if
    /// unconfigured or if the Lunch Money v2 API returns an error.
    pub async fn fetch_all(
        &self,
        start_date: NaiveDate,
        end_date: NaiveDate,
    ) -> Result<LunchMoneySyncPayload, String> {
        if self.mock_mode {
            return Ok(mock_lunch_money_payload(end_date));
        }
        let Some(token) = self.api_token.as_deref() else {
            return Err(
                "LUNCH_MONEY_API_KEY is not set. Add it to .env (or set LUNCH_MONEY_MODE=mock for offline testing)."
                    .to_owned(),
            );
        };

        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("http client error: {e}"))?;

        let txns_url = format!(
            "{}/transactions?start_date={}&end_date={}",
            self.base_url, start_date, end_date
        );
        let accts_url = format!("{}/plaid_accounts", self.base_url);

        let (txns_res, accts_res) = tokio::try_join!(
            fetch_authed_text(&client, &txns_url, token),
            fetch_authed_text(&client, &accts_url, token),
        )?;

        let (transactions, skipped_pending) = parse_lunch_money_transactions_json(&txns_res)?;
        let accounts = parse_lunch_money_plaid_accounts_json(&accts_res)?;

        Ok(LunchMoneySyncPayload {
            transactions,
            skipped_pending,
            accounts,
            is_mock: false,
        })
    }
}

async fn fetch_authed_text(
    client: &reqwest::Client,
    url: &str,
    token: &str,
) -> Result<String, String> {
    let resp = client
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| redact(&format!("Lunch Money request failed: {e}"), token))?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let snippet: String = redact(&body, token).chars().take(240).collect();
        return Err(format!("Lunch Money HTTP {status}: {snippet}"));
    }
    Ok(body)
}

/// Pure decoder for `GET /v2/transactions` JSON (unit-tested directly).
///
/// Lunch Money represents expenses as positive numbers and inflows/refunds as
/// negative numbers (or with `is_income = true`). We normalize once to internal
/// convention: negative = expense, positive = inflow (`BUDGET-MONEY-1`).
///
/// # Errors
/// Returns an error string on invalid JSON.
pub fn parse_lunch_money_transactions_json(
    raw: &str,
) -> Result<(Vec<LunchMoneyTransaction>, usize), String> {
    let parsed: WireTransactionsResp =
        serde_json::from_str(raw).map_err(|e| format!("transactions JSON decode failed: {e}"))?;

    let mut out = Vec::new();
    let mut skipped_pending = 0usize;

    for row in parsed.transactions {
        if row.is_pending || row.status.eq_ignore_ascii_case("pending") {
            skipped_pending += 1;
            continue;
        }
        let Ok(date) = NaiveDate::parse_from_str(row.date.trim(), "%Y-%m-%d") else {
            continue;
        };
        let Some(raw_dec) = parse_json_decimal(&row.amount) else {
            continue;
        };
        // Lunch Money positive = debit/expense -> invert to internal negative expense;
        // if marked is_income, ensure positive inflow.
        let normalized = if row.is_income {
            raw_dec.abs()
        } else {
            -raw_dec
        };
        out.push(LunchMoneyTransaction {
            dedup_key: format!("lm:{}", row.id),
            date,
            payee: row.payee.trim().to_owned(),
            amount: Money::from_decimal(normalized),
            notes: row
                .notes
                .map(|n| n.trim().to_owned())
                .filter(|n| !n.is_empty()),
            is_income: row.is_income,
        });
    }

    Ok((out, skipped_pending))
}

/// Pure decoder for `GET /v2/plaid_accounts` JSON (unit-tested directly).
///
/// # Errors
/// Returns an error string on invalid JSON.
pub fn parse_lunch_money_plaid_accounts_json(
    raw: &str,
) -> Result<Vec<LunchMoneyAccountHealth>, String> {
    let parsed: WirePlaidAccountsResp =
        serde_json::from_str(raw).map_err(|e| format!("plaid_accounts JSON decode failed: {e}"))?;

    let mut out = Vec::with_capacity(parsed.plaid_accounts.len());
    for acct in parsed.plaid_accounts {
        let status = ExternalConnectionStatus::from_provider_status(&acct.status);
        let label = acct
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| acct.name.trim())
            .to_owned();
        let reported_balance = acct
            .balance
            .as_ref()
            .and_then(parse_json_decimal)
            .map(Money::from_decimal);
        let last_synced_at = acct
            .balance_last_update
            .as_deref()
            .or(acct.last_import.as_deref())
            .and_then(parse_iso_utc);
        let account_type = normalize_account_type(&acct.acct_type, acct.subtype.as_deref());
        let error_message = (status != ExternalConnectionStatus::Active)
            .then(|| format!("Provider status: {}", acct.status));

        out.push(LunchMoneyAccountHealth {
            external_account_id: format!("lm:{}", acct.id),
            institution_name: acct.institution_name.trim().to_owned(),
            account_label: label,
            account_type,
            status,
            reported_balance,
            last_synced_at,
            error_message,
        });
    }

    Ok(out)
}

fn parse_json_decimal(val: &serde_json::Value) -> Option<Decimal> {
    match val {
        serde_json::Value::String(s) => {
            let cleaned: String = s
                .trim()
                .chars()
                .filter(|c| !matches!(c, '$' | ',' | ' '))
                .collect();
            Decimal::from_str(&cleaned).ok()
        }
        serde_json::Value::Number(n) => Decimal::from_str(&n.to_string()).ok(),
        _ => None,
    }
}

fn parse_iso_utc(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn normalize_account_type(raw_type: &str, subtype: Option<&str>) -> String {
    let t = raw_type.trim().to_ascii_lowercase();
    let s = subtype.unwrap_or("").trim().to_ascii_lowercase();
    if t.contains("invest") || t.contains("brokerage") || s.contains("ira") || s.contains("401k") {
        "investment".to_owned()
    } else if t.contains("credit") || s.contains("credit") {
        "credit".to_owned()
    } else if s.contains("saving") || t.contains("saving") {
        "savings".to_owned()
    } else if s.contains("checking") || t.contains("depository") || t.contains("checking") {
        "checking".to_owned()
    } else {
        "other".to_owned()
    }
}

fn redact(msg: &str, token: &str) -> String {
    if token.is_empty() {
        msg.to_owned()
    } else {
        msg.replace(token, "***")
    }
}

/// Deterministic offline fixture payload for `LUNCH_MONEY_MODE=mock`.
#[must_use]
fn mock_lunch_money_payload(as_of_date: NaiveDate) -> LunchMoneySyncPayload {
    let now = Utc::now();
    LunchMoneySyncPayload {
        transactions: vec![
            LunchMoneyTransaction {
                dedup_key: "lm:mock-1001".to_owned(),
                date: as_of_date,
                payee: "Trader Joe's #142".to_owned(),
                amount: Money::from_decimal(Decimal::from_str("-68.42").unwrap_or(Decimal::ZERO)),
                notes: Some("Groceries".to_owned()),
                is_income: false,
            },
            LunchMoneyTransaction {
                dedup_key: "lm:mock-1002".to_owned(),
                date: as_of_date,
                payee: "Synchrony HYSA Interest".to_owned(),
                amount: Money::from_decimal(Decimal::from_str("42.15").unwrap_or(Decimal::ZERO)),
                notes: None,
                is_income: true,
            },
        ],
        skipped_pending: 1,
        accounts: vec![
            LunchMoneyAccountHealth {
                external_account_id: "lm:bofa-chk".to_owned(),
                institution_name: "Bank of America".to_owned(),
                account_label: "BofA Checking".to_owned(),
                account_type: "checking".to_owned(),
                status: ExternalConnectionStatus::Active,
                reported_balance: Some(Money::from_decimal(Decimal::from(4_850))),
                last_synced_at: Some(now),
                error_message: None,
            },
            LunchMoneyAccountHealth {
                external_account_id: "lm:sync-hysa".to_owned(),
                institution_name: "Synchrony Bank".to_owned(),
                account_label: "Synchrony Savings".to_owned(),
                account_type: "savings".to_owned(),
                status: ExternalConnectionStatus::Active,
                reported_balance: Some(Money::from_decimal(Decimal::from(18_200))),
                last_synced_at: Some(now),
                error_message: None,
            },
            LunchMoneyAccountHealth {
                external_account_id: "lm:ms-inv".to_owned(),
                institution_name: "Morgan Stanley Online".to_owned(),
                account_label: "Morgan Stanley".to_owned(),
                account_type: "investment".to_owned(),
                status: ExternalConnectionStatus::Active,
                reported_balance: Some(Money::from_decimal(Decimal::from(46_500))),
                last_synced_at: Some(now),
                error_message: None,
            },
            LunchMoneyAccountHealth {
                external_account_id: "lm:schwab-inv".to_owned(),
                institution_name: "Charles Schwab".to_owned(),
                account_label: "Schwab Brokerage".to_owned(),
                account_type: "investment".to_owned(),
                status: ExternalConnectionStatus::Relink,
                reported_balance: Some(Money::from_decimal(Decimal::from(24_100))),
                last_synced_at: Some(now - chrono::Duration::days(7)),
                error_message: Some("Provider status: relink (MFA required)".to_owned()),
            },
        ],
        is_mock: true,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn parses_lunch_money_v2_transactions_skipping_pending_and_normalizing_signs() {
        let json = r#"{
            "transactions": [
                {
                    "id": 987654,
                    "date": "2026-12-02",
                    "amount": "45.50",
                    "payee": "Blue Bottle Coffee",
                    "status": "unreviewed",
                    "is_pending": false,
                    "is_income": false,
                    "notes": "Latte"
                },
                {
                    "id": 987655,
                    "date": "2026-12-03",
                    "amount": "120.00",
                    "payee": "Pending Hold",
                    "status": "unreviewed",
                    "is_pending": true,
                    "is_income": false
                },
                {
                    "id": 987656,
                    "date": "2026-12-01",
                    "amount": "-3200.00",
                    "payee": "Employer Payroll",
                    "status": "reviewed",
                    "is_pending": false,
                    "is_income": true
                }
            ]
        }"#;

        let (txns, skipped) = parse_lunch_money_transactions_json(json).unwrap();
        assert_eq!(skipped, 1);
        assert_eq!(txns.len(), 2);
        assert_eq!(txns[0].dedup_key, "lm:987654");
        assert_eq!(
            txns[0].amount.as_decimal(),
            Decimal::from_str("-45.50").unwrap()
        );
        assert_eq!(
            txns[1].amount.as_decimal(),
            Decimal::from_str("3200.00").unwrap()
        );
    }

    #[test]
    fn parses_lunch_money_v2_plaid_accounts_and_maps_relink_status() {
        let json = r#"{
            "plaid_accounts": [
                {
                    "id": 4567,
                    "institution_name": "Morgan Stanley Online",
                    "name": "Brokerage",
                    "display_name": "Morgan Stanley",
                    "type": "investment",
                    "subtype": "brokerage",
                    "status": "active",
                    "balance": "52410.25",
                    "balance_last_update": "2026-12-04T10:00:00Z"
                },
                {
                    "id": 4568,
                    "institution_name": "Fidelity",
                    "name": "Roth IRA",
                    "type": "investment",
                    "subtype": "ira",
                    "status": "relink",
                    "balance": "31000.00",
                    "balance_last_update": "2026-11-20T10:00:00Z"
                }
            ]
        }"#;

        let accts = parse_lunch_money_plaid_accounts_json(json).unwrap();
        assert_eq!(accts.len(), 2);
        assert_eq!(accts[0].status, ExternalConnectionStatus::Active);
        assert_eq!(
            accts[0].reported_balance.unwrap().as_decimal(),
            Decimal::from_str("52410.25").unwrap()
        );
        assert_eq!(accts[1].status, ExternalConnectionStatus::Relink);
        assert!(accts[1].error_message.is_some());
    }
}
