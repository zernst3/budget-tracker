//! Opt-in live Plaid Sandbox smoke test (`#[ignore]` so normal `cargo test`
//! never makes network calls).
//!
//! Run manually with:
//! `CARGO_BUILD_JOBS=2 cargo test -p budget-infrastructure --test plaid_sandbox_smoke -- --ignored --nocapture`
//!
//! Requires `PLAID_ENV=sandbox`, `PLAID_CLIENT_ID`, and `PLAID_SECRET` in `.env`
//! or the process environment. Refuses to run against Production.

use std::collections::HashMap;
use std::path::Path;

use budget_domain::plaid_api::PlaidApi;
use budget_infrastructure::plaid::{HttpPlaidApi, PlaidCredentials, PlaidEnvironment};

fn load_env_map() -> HashMap<String, String> {
    let mut map = HashMap::new();
    for candidate in [".env", "../../.env"] {
        let path = Path::new(candidate);
        if let Ok(text) = std::fs::read_to_string(path) {
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = trimmed.split_once('=') {
                    let key = k.trim().to_owned();
                    let val = v.trim().trim_matches('"').trim_matches('\'').to_owned();
                    map.entry(key).or_insert(val);
                }
            }
            break;
        }
    }
    map
}

fn env_or_file(file_map: &HashMap<String, String>, key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .or_else(|| file_map.get(key).cloned())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

#[tokio::test]
#[ignore = "hits live https://sandbox.plaid.com using PLAID_CLIENT_ID / PLAID_SECRET from .env"]
// Linear, single-purpose sequence; splitting it would scatter the steps without making it clearer.
#[allow(clippy::too_many_lines)]
async fn sandbox_banking_and_investments_smoke_test() {
    let env_map = load_env_map();

    let env_name = env_or_file(&env_map, "PLAID_ENV").unwrap_or_else(|| "sandbox".to_owned());
    assert_eq!(
        env_name, "sandbox",
        "Refusing to run sandbox smoke test unless PLAID_ENV=sandbox"
    );

    let client_id = env_or_file(&env_map, "PLAID_CLIENT_ID");
    let secret = env_or_file(&env_map, "PLAID_SECRET");
    assert!(
        client_id.is_some() && secret.is_some(),
        "PLAID_CLIENT_ID and PLAID_SECRET must be set in .env"
    );

    let (Some(client_id), Some(secret)) = (client_id, secret) else {
        return;
    };

    let api = HttpPlaidApi::with_default_client(
        PlaidCredentials { client_id, secret },
        PlaidEnvironment::Sandbox,
    );

    // 1. Banking Sandbox Item: balances + transactions/sync
    let bank_pub = api
        .sandbox_create_public_token("ins_109508", &["transactions"])
        .await;
    assert!(
        bank_pub.is_ok(),
        "banking public_token failed: {bank_pub:?}"
    );
    let Ok(bank_pub) = bank_pub else { return };

    let bank_exch = api.exchange_public_token(&bank_pub).await;
    assert!(bank_exch.is_ok(), "banking exchange failed: {bank_exch:?}");
    let Ok(bank_exch) = bank_exch else { return };

    let balances = api.get_accounts_balance(&bank_exch.access_token).await;
    assert!(
        balances.is_ok(),
        "accounts/balance/get failed: {balances:?}"
    );
    if let Ok(bal) = balances {
        assert!(!bal.accounts.is_empty(), "expected sandbox bank accounts");
        println!(
            "[SANDBOX BANKING] accounts={} sample={:?}",
            bal.accounts.len(),
            bal.accounts
                .iter()
                .take(3)
                .map(|a| format!(
                    "{} ({}/{:?}) mask={:?} current={:?}",
                    a.name, a.account_type, a.subtype, a.mask, a.balances.current
                ))
                .collect::<Vec<_>>()
        );
    }

    let sync_page = api.transactions_sync(&bank_exch.access_token, None).await;
    assert!(sync_page.is_ok(), "transactions/sync failed: {sync_page:?}");
    if let Ok(page) = sync_page {
        println!(
            "[SANDBOX BANKING] transactions_sync added={} modified={} removed={} has_more={}",
            page.added.len(),
            page.modified.len(),
            page.removed.len(),
            page.has_more
        );
    }

    // 2. Investments Sandbox Item: /investments/holdings/get
    let inv_pub = api
        .sandbox_create_public_token("ins_109508", &["investments"])
        .await;
    assert!(
        inv_pub.is_ok(),
        "investments public_token failed: {inv_pub:?}"
    );
    let Ok(inv_pub) = inv_pub else { return };

    let inv_exch = api.exchange_public_token(&inv_pub).await;
    assert!(
        inv_exch.is_ok(),
        "investments exchange failed: {inv_exch:?}"
    );
    let Ok(inv_exch) = inv_exch else { return };

    let holdings = api.get_investments_holdings(&inv_exch.access_token).await;
    assert!(
        holdings.is_ok(),
        "investments/holdings/get failed: {holdings:?}"
    );
    if let Ok(h) = holdings {
        assert!(
            !h.holdings.is_empty(),
            "expected sandbox investment holdings"
        );
        let sec_by_id: HashMap<&str, _> = h
            .securities
            .iter()
            .map(|s| (s.security_id.as_str(), s))
            .collect();
        let cash_count = h
            .holdings
            .iter()
            .filter(|pos| {
                sec_by_id
                    .get(pos.security_id.as_str())
                    .and_then(|s| s.is_cash_equivalent)
                    .unwrap_or(false)
            })
            .count();
        println!(
            "[SANDBOX INVESTMENTS] accounts={} holdings={} (cash_equiv={}) securities={}",
            h.accounts.len(),
            h.holdings.len(),
            cash_count,
            h.securities.len()
        );
        for pos in h.holdings.iter().take(5) {
            let sec = sec_by_id.get(pos.security_id.as_str());
            let ticker = sec.and_then(|s| s.ticker_symbol.as_deref()).unwrap_or("—");
            let is_cash = sec.and_then(|s| s.is_cash_equivalent).unwrap_or(false);
            println!(
                "  holding ticker={ticker} qty={} price={} val={} cost_basis={:?} cash_equiv={is_cash}",
                pos.quantity, pos.institution_price, pos.institution_value, pos.cost_basis
            );
        }
    }
}

#[tokio::test]
#[ignore = "verifies live AzureKeyVault RBAC auth against KEY_VAULT_URL (read-only 404 probe)"]
async fn azure_key_vault_read_auth_smoke_test() {
    use budget_domain::auth::SecretVault;
    use budget_infrastructure::auth::AzureKeyVault;

    let env_map = load_env_map();
    let url = env_or_file(&env_map, "KEY_VAULT_URL")
        .unwrap_or_else(|| "https://budgettrackerprodkv.vault.azure.net/".to_owned());

    let vault_res = AzureKeyVault::new(&url);
    assert!(
        vault_res.is_ok(),
        "AzureKeyVault::new failed: {:?}",
        vault_res.err()
    );
    let Ok(vault) = vault_res else { return };

    // Read-only probe for a non-existent secret name: proves Azure CLI / Managed
    // Identity OAuth + RBAC `Key Vault Secrets User` succeeded (404 NotFound,
    // NOT 401/403 Forbidden) without writing any clutter into the vault.
    let res = vault.get_secret("probe-nonexistent-secret-000").await;
    println!("[KEY VAULT PROBE] url={url} result={res:?}");
    assert!(
        res.is_err(),
        "probe secret should not exist, got unexpected Ok"
    );
    if let Err(err) = res {
        let msg = err.to_string();
        assert!(
            !msg.contains("403") && !msg.contains("401") && !msg.contains("Forbidden"),
            "Key Vault auth/RBAC failed: {msg}"
        );
    }
}
