//! `SnapTrade` Personal API client (`https://api.snaptrade.com/api/v1`) for
//! automated per-ticker brokerage share counts (Fidelity & Schwab), with
//! offline `SNAPTRADE_MODE=mock` fixtures (`BUDGET-MONEY-1`,
//! `ORCH-NEW-PATH-TESTS-1`).
//!
//! Shares the exact same `external_sync_connections` dropped-connection health
//! tracking as Lunch Money: if a brokerage connection drops or errors,
//! existing positions are NEVER wiped and continue pricing live with DRIP
//! estimates badged `Estimated (connection dropped)`.

use std::str::FromStr;
use std::time::Duration;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::Deserialize;

use budget_domain::{ExternalConnectionStatus, Money};

/// Default `SnapTrade` REST API base URL.
pub const SNAPTRADE_API_BASE: &str = "https://api.snaptrade.com/api/v1";

/// One equity/ETF holding fetched from `SnapTrade` for an account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapTradeHolding {
    /// Uppercase normalized ticker (`BRK-B` -> `BRK.B`).
    pub ticker: String,
    /// Exact share count (`Decimal`, never float).
    pub shares: Decimal,
    /// Optional total cost basis (`Money`).
    pub cost_basis: Option<Money>,
}

/// One brokerage account + holdings + connection health returned by `SnapTrade`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapTradeAccountSnapshot {
    /// Stable external account id (`"st:<id>"`).
    pub external_account_id: String,
    /// Institution name (e.g. `"Fidelity"`, `"Charles Schwab"`).
    pub institution_name: String,
    /// Sanitized account label.
    pub account_label: String,
    /// Health status (`Active` or degraded if connection dropped).
    pub status: ExternalConnectionStatus,
    /// Optional total reported balance.
    pub reported_balance: Option<Money>,
    /// Last synced timestamp.
    pub last_synced_at: Option<DateTime<Utc>>,
    /// Holdings returned when connection is healthy.
    pub holdings: Vec<SnapTradeHolding>,
    /// Optional error/relink message.
    pub error_message: Option<String>,
}

/// Combined `SnapTrade` sync payload.
#[derive(Debug, Clone, Default)]
pub struct SnapTradeSyncPayload {
    /// Per-account snapshots (healthy and degraded).
    pub accounts: Vec<SnapTradeAccountSnapshot>,
    /// Whether this sync ran against offline mock fixtures.
    pub is_mock: bool,
}

#[derive(Debug, Deserialize)]
struct WireSnapAccount {
    id: String,
    #[serde(default)]
    institution_name: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    sync_status: Option<WireSyncStatus>,
    #[serde(default)]
    balance: Option<WireAccountBalance>,
}

#[derive(Debug, Deserialize)]
struct WireSyncStatus {
    #[serde(default)]
    holdings: Option<WireHoldingsSync>,
}

#[derive(Debug, Deserialize)]
struct WireHoldingsSync {
    #[serde(default)]
    last_successful_sync: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireAccountBalance {
    #[serde(default)]
    total: Option<WireAmount>,
}

#[derive(Debug, Deserialize)]
struct WireAmount {
    #[serde(default)]
    amount: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct WireSnapPosition {
    #[serde(default)]
    symbol: Option<WireSymbolWrapper>,
    #[serde(default)]
    units: Option<serde_json::Value>,
    #[serde(default)]
    average_purchase_price: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct WireSymbolWrapper {
    #[serde(default)]
    symbol: Option<WireInnerSymbol>,
    #[serde(default)]
    raw_symbol: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WireInnerSymbol {
    #[serde(default)]
    symbol: String,
}

/// `SnapTrade` Personal API client.
pub struct SnapTradeClient {
    base_url: String,
    client_id: Option<String>,
    user_id: Option<String>,
    user_secret: Option<String>,
    mock_mode: bool,
}

impl SnapTradeClient {
    /// Load configuration from environment variables (`SNAPTRADE_MODE=mock` or
    /// `SNAPTRADE_CLIENT_ID` + `SNAPTRADE_USER_ID` + `SNAPTRADE_USER_SECRET`).
    #[must_use]
    pub fn from_env() -> Self {
        let mock_mode = std::env::var("SNAPTRADE_MODE").as_deref() == Ok("mock");
        let env_opt = |k: &str| {
            std::env::var(k)
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        Self {
            base_url: env_opt("SNAPTRADE_API_BASE").map_or_else(
                || SNAPTRADE_API_BASE.to_owned(),
                |u| u.trim_end_matches('/').to_owned(),
            ),
            client_id: env_opt("SNAPTRADE_CLIENT_ID"),
            user_id: env_opt("SNAPTRADE_USER_ID"),
            user_secret: env_opt("SNAPTRADE_USER_SECRET"),
            mock_mode,
        }
    }

    /// Fetch accounts and per-account equity holdings.
    ///
    /// # Errors
    /// Returns a redacted error string when unconfigured or on HTTP failure.
    // Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
    #[allow(clippy::too_many_lines)]
    pub async fn fetch_all(&self) -> Result<SnapTradeSyncPayload, String> {
        if self.mock_mode {
            return Ok(mock_snaptrade_payload());
        }
        let (Some(client_id), Some(user_id), Some(user_secret)) = (
            self.client_id.as_deref(),
            self.user_id.as_deref(),
            self.user_secret.as_deref(),
        ) else {
            return Err(
                "SnapTrade credentials not set (SNAPTRADE_CLIENT_ID, SNAPTRADE_USER_ID, SNAPTRADE_USER_SECRET; or set SNAPTRADE_MODE=mock)."
                    .to_owned(),
            );
        };

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| format!("http client error: {e}"))?;

        let accts_url = reqwest::Url::parse_with_params(
            &format!("{}/accounts", self.base_url),
            &[
                ("clientId", client_id),
                ("userId", user_id),
                ("userSecret", user_secret),
            ],
        )
        .map_err(|e| format!("invalid SnapTrade accounts URL: {e}"))?;
        let resp = http.get(accts_url).send().await.map_err(|e| {
            redact(
                &format!("SnapTrade accounts request failed: {e}"),
                user_secret,
            )
        })?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            let snippet: String = redact(&body, user_secret).chars().take(240).collect();
            return Err(format!("SnapTrade HTTP {status}: {snippet}"));
        }

        let wire_accounts: Vec<WireSnapAccount> = serde_json::from_str(&body)
            .map_err(|e| format!("SnapTrade accounts JSON decode failed: {e}"))?;

        // Fetch positions for all accounts concurrently (ARCH-PARALLEL-INDEPENDENT-1).
        let mut join_set: tokio::task::JoinSet<(usize, Result<Vec<SnapTradeHolding>, String>)> =
            tokio::task::JoinSet::new();
        for (idx, acct) in wire_accounts.iter().enumerate() {
            let parsed_url = reqwest::Url::parse_with_params(
                &format!("{}/accounts/{}/positions/all", self.base_url, acct.id),
                &[
                    ("clientId", client_id),
                    ("userId", user_id),
                    ("userSecret", user_secret),
                ],
            );
            let http_clone = http.clone();
            let secret_owned = user_secret.to_owned();
            join_set.spawn(async move {
                let url = match parsed_url {
                    Ok(u) => u,
                    Err(e) => return (idx, Err(format!("invalid URL: {e}"))),
                };
                let r = http_clone.get(url).send().await;
                let res = match r {
                    Ok(resp) if resp.status().is_success() => {
                        let txt = resp.text().await.unwrap_or_default();
                        parse_snaptrade_positions_json(&txt)
                    }
                    Ok(resp) => Err(format!("HTTP {}", resp.status())),
                    Err(e) => Err(redact(&e.to_string(), &secret_owned)),
                };
                (idx, res)
            });
        }
        let mut pos_results: Vec<Result<Vec<SnapTradeHolding>, String>> = (0..wire_accounts.len())
            .map(|_| Err("position task did not complete".to_owned()))
            .collect();
        while let Some(joined) = join_set.join_next().await {
            if let Ok((idx, res)) = joined
                && let Some(slot) = pos_results.get_mut(idx)
            {
                *slot = res;
            }
        }

        let mut snapshots = Vec::with_capacity(wire_accounts.len());
        for (acct, pos_res) in wire_accounts.into_iter().zip(pos_results) {
            let last_synced_at = acct
                .sync_status
                .and_then(|s| s.holdings)
                .and_then(|h| h.last_successful_sync)
                .and_then(|ts| DateTime::parse_from_rfc3339(ts.trim()).ok())
                .map(|dt| dt.with_timezone(&Utc));
            let reported_balance = acct
                .balance
                .and_then(|b| b.total)
                .and_then(|t| t.amount)
                .as_ref()
                .and_then(parse_json_decimal)
                .map(Money::from_decimal);
            let label = if acct.name.trim().is_empty() {
                acct.institution_name.trim().to_owned()
            } else {
                acct.name.trim().to_owned()
            };

            let (conn_status, holdings, error_message) = match pos_res {
                Ok(h) => (ExternalConnectionStatus::Active, h, None),
                Err(err) => (
                    ExternalConnectionStatus::Error,
                    Vec::new(),
                    Some(format!("SnapTrade holdings fetch failed: {err}")),
                ),
            };

            snapshots.push(SnapTradeAccountSnapshot {
                external_account_id: format!("st:{}", acct.id),
                institution_name: acct.institution_name.trim().to_owned(),
                account_label: label,
                status: conn_status,
                reported_balance,
                last_synced_at,
                holdings,
                error_message,
            });
        }

        Ok(SnapTradeSyncPayload {
            accounts: snapshots,
            is_mock: false,
        })
    }
}

/// Pure decoder for `SnapTrade` `/accounts/{id}/positions/all` JSON.
///
/// # Errors
/// Returns an error string on invalid JSON.
pub fn parse_snaptrade_positions_json(raw: &str) -> Result<Vec<SnapTradeHolding>, String> {
    let rows: Vec<WireSnapPosition> = serde_json::from_str(raw)
        .map_err(|e| format!("SnapTrade positions JSON decode failed: {e}"))?;
    let mut holdings = Vec::new();
    for row in rows {
        let Some(sym) = row.symbol.as_ref().and_then(|w| {
            w.symbol
                .as_ref()
                .map(|inner| inner.symbol.as_str())
                .filter(|s| !s.trim().is_empty())
                .or(w.raw_symbol.as_deref())
        }) else {
            continue;
        };
        let ticker = sym.trim().to_ascii_uppercase().replace('-', ".");
        if ticker.is_empty() || !ticker.chars().all(|c| c.is_ascii_uppercase() || c == '.') {
            continue;
        }
        let Some(shares) = row.units.as_ref().and_then(parse_json_decimal) else {
            continue;
        };
        if shares <= Decimal::ZERO {
            continue;
        }
        let cost_basis = row
            .average_purchase_price
            .as_ref()
            .and_then(parse_json_decimal)
            .filter(|p| *p >= Decimal::ZERO)
            .map(|avg| Money::from_decimal((avg * shares).round_dp(2)));
        holdings.push(SnapTradeHolding {
            ticker,
            shares,
            cost_basis,
        });
    }
    Ok(holdings)
}

fn parse_json_decimal(val: &serde_json::Value) -> Option<Decimal> {
    match val {
        serde_json::Value::String(s) => Decimal::from_str(s.trim()).ok(),
        serde_json::Value::Number(n) => Decimal::from_str(&n.to_string()).ok(),
        _ => None,
    }
}

fn redact(msg: &str, secret: &str) -> String {
    if secret.is_empty() {
        msg.to_owned()
    } else {
        msg.replace(secret, "***")
    }
}

#[must_use]
fn mock_snaptrade_payload() -> SnapTradeSyncPayload {
    let now = Utc::now();
    SnapTradeSyncPayload {
        accounts: vec![
            SnapTradeAccountSnapshot {
                external_account_id: "st:fidelity-roth".to_owned(),
                institution_name: "Fidelity".to_owned(),
                account_label: "Fidelity Roth IRA".to_owned(),
                status: ExternalConnectionStatus::Active,
                reported_balance: Some(Money::from_decimal(Decimal::from(31_400))),
                last_synced_at: Some(now),
                holdings: vec![
                    SnapTradeHolding {
                        ticker: "VOO".to_owned(),
                        shares: Decimal::from_str("42.5").unwrap_or(Decimal::ONE),
                        cost_basis: Some(Money::from_decimal(Decimal::from(19_800))),
                    },
                    SnapTradeHolding {
                        ticker: "VXUS".to_owned(),
                        shares: Decimal::from_str("120").unwrap_or(Decimal::ONE),
                        cost_basis: Some(Money::from_decimal(Decimal::from(6_900))),
                    },
                ],
                error_message: None,
            },
            SnapTradeAccountSnapshot {
                external_account_id: "st:schwab-ind".to_owned(),
                institution_name: "Charles Schwab".to_owned(),
                account_label: "Schwab Brokerage".to_owned(),
                status: ExternalConnectionStatus::Relink,
                reported_balance: Some(Money::from_decimal(Decimal::from(24_100))),
                last_synced_at: Some(now - chrono::Duration::days(6)),
                holdings: Vec::new(), // Dropped connection: caller MUST NOT wipe existing positions!
                error_message: Some("Schwab MFA relink required".to_owned()),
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
    fn parses_snaptrade_positions_with_exact_decimal_cost_basis() {
        let json = r#"[
            {
                "symbol": { "symbol": { "symbol": "VTI" } },
                "units": 25.5,
                "average_purchase_price": 240.00
            },
            {
                "symbol": { "raw_symbol": "BRK-B" },
                "units": "4",
                "average_purchase_price": "410.25"
            }
        ]"#;
        let holdings = parse_snaptrade_positions_json(json).unwrap();
        assert_eq!(holdings.len(), 2);
        assert_eq!(holdings[0].ticker, "VTI");
        assert_eq!(holdings[0].shares, Decimal::from_str("25.5").unwrap());
        assert_eq!(
            holdings[0].cost_basis.unwrap().as_decimal(),
            Decimal::from_str("6120.00").unwrap()
        );
        assert_eq!(holdings[1].ticker, "BRK.B");
    }
}
