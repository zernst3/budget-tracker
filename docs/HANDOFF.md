# Session Handoff — `budget-tracker`

**Branch:** `feat/next-round-sync-and-backfill` (HEAD: `54ea759` + uncommitted Plaid/CSV mode + pending-matching work; `./scripts/gate.sh` passing)
**Local Postgres:** Docker container `budget-prod-db` (`localhost:5439/budget_prod`, migrations `m0001`–`m0014` applied; `m0015_user_data_source_modes` applies automatically on the next server start)

---

## 1. How to Run the Server Yourself (Any Port)

Once `./scripts/install-local.sh` finishes, the stripped standalone binary + WASM frontend (~30–40 MB total, with `target/` cleaned to `0 B`) lives in **`~/.local/budget-tracker/`**.

Run from the repo root (so `.env` loads automatically via `dotenvy`):

```bash
cd /Users/zacharyernst/Documents/Repos/budget-tracker
PORT=8080 ~/.local/budget-tracker/server
```

- **Local sign-in:** `.env` sets `LOCAL_LOGIN=1`, so the login page shows a single **Sign in** button (no password or authenticator code). In this mode the server binds to `127.0.0.1` only, so no other device can reach it, and it refuses to start inside a deployed container (`CONTAINER_APP_NAME` set). Deployments never set `LOCAL_LOGIN` and keep password + TOTP / passkey.

- **Different port:** Change `PORT=8080` to any free port (e.g. `PORT=8090 TOTP_BYPASS=dev ~/.local/budget-tracker/server`) and open `http://localhost:8090`.
- **Optional off-hours 1-second quote simulator:** Prefix `SIMULATE_LIVE_QUOTES=1` for local UI testing outside US market hours (`9:30 AM – 4:00 PM ET`).
- **Rebuild & re-install after future code edits (auto-cleans `target/`):**
  ```bash
  ./scripts/install-local.sh
  ```

---

## 2. What Is Complete & Verified on This Branch

1. **Portfolio Insights (`/portfolio`):**
   - Unified single-table 3-view layout (**Aggregate Account Summary**, **Holdings**, **Configurations**).
   - **Cash** 3-line KPI card (**Total Cash**, **Personal (Checking / Savings)**, **Investment Accounts**).
   - **Net Worth** = `Invested Holdings + Total Cash − Unpaid Committed Expenses` (pulls current open month's `|Committed| − |Actual (Closed)|` directly from `/budget`'s envelope summary — including Assumed Fixed bills like Rent — plus active spread-payment obligations).
   - **Live 1-second Finnhub WebSocket → SSE (`/api/quotes/stream`)** with `CachedMarketDataProvider` (10-min REST TTL, `Semaphore(3)`, `Ok(None)` caching, 0ms WS tick overlay), **Pause Live / Resume Live** toggle, zero-flicker in-place updates, and `(Est.)` badges on S&P 500 proxy / DRIP / payroll estimates.
   - **Agentic Portfolio Assistant** (`services/portfolio_assistant.rs`): Propose → Confirm for renaming accounts, upserting/deleting cash balances, holdings, and configs.
   - **Multi-bank CSV import** (Fidelity 401(k) CITs + S&P 500 proxy, Charles Schwab, Morgan Stanley, Bank of America checking/savings ending balance extraction).

2. **Read-Only Key Vault Plaid Sync (Ready for Next Week's Tokens):**
   - **Switch day:** `docs/PLAID_SWITCH_RUNBOOK.md` (backup, same-day CSV + Paste Pending, `.env`, toggles, first-sync checklist, rollback). Pre-switch pending charges are handed to Plaid by the engine (`PLAID_SYNC_DESIGN.md` §2.10); leftovers are listed on `/pending` with **Remove**.
   - **Runbook:** `docs/PLAID_TOKEN_RUNBOOK.md` (Phase 1 Sandbox, Phase 2 Production 1-Item-per-institution starting with **Morgan Stanley first**, Phase 3 `ITEM_LOGIN_REQUIRED` **Update Mode** with 0 extra Items).
   - **Cloud deploy:** `docs/DEPLOYMENT.md` (what is ready, decisions pending, `scripts/transfer-db.sh` switch-day steps). Cost study across rust-portfolio / itinerary-app / budget-tracker: `docs/AZURE_CONSOLIDATION.md`. The Neon-on-Azure database path is retired (March 2026).
   - **Azure Infrastructure Deployed (`infra/main.tf`, `3116706`):**
     - Resource Group: `budget-tracker-prod-rg` (`eastus`)
     - Key Vault: `budgettrackerprodkv` (`https://budgettrackerprodkv.vault.azure.net/`) — RBAC-enabled, **90-day soft-delete**, **purge protection enabled**.
     - Managed Identity: `budget-tracker-prod-id` (`6b2e18bd-4957-47cc-a397-ca07d46cec31`, read-only `Key Vault Secrets User`).
     - Your `az login` user has `Key Vault Secrets Officer`.
   - **Rust Client & Sync Service (`2272a99`, `cc03dd7`, `f67eefa`):**
     - `crates/budget-infrastructure/src/plaid/http_client.rs`: `/accounts/balance/get`, `/transactions/sync`, `/investments/holdings/get`, `is_item_login_required`, Production-guarded Sandbox helper. Verified live against `https://sandbox.plaid.com`.
     - `crates/budget-infrastructure/src/auth/key_vault.rs`: Uses `ManagedIdentityCredential` on Azure and `AzureCliCredential` (`az login`) locally. Verified live against `https://budgettrackerprodkv.vault.azure.net/` in 2.06s.
     - `crates/budget-ui/src/services/plaid_vault_sync.rs`: Reads pre-stored tokens via `PLAID_TOKEN_REFS` (`<slug>:<transactions|investments>:<secret_name>`), **never** runs Link in-app, syncs banking transactions + depository cash + brokerage holdings (including 401(k) CIT fallback slugs + crypto `is_cash_equivalent` exclusion) + alerts on `ITEM_LOGIN_REQUIRED`.
     - **Sync Plaid** buttons wired on `/pending` and `/portfolio`.

3. **Disk-Friendly Build Hygiene (`54ea759`):**
   - `Cargo.toml`: `[profile.dev]` `debug = "line-tables-only"`, `incremental = false`, `[profile.dev.package."*"] debug = false`.
   - `scripts/gate.sh`: `CARGO_INCREMENTAL=0`, `CARGO_BUILD_JOBS=2`.
   - `scripts/install-local.sh`: builds stripped release bundle → `~/.local/budget-tracker/` (~30–40 MB) → `cargo clean`.

---

## 3. Plaid / CSV Data Source Mode + Pending Matching (Done, uncommitted on this branch)

### A. Unified Plaid On/Off Mode Toggle
- **Storage:** `m0015_user_data_source_modes` adds `users.ledger_plaid_mode` and `users.portfolio_plaid_mode` (default `false` = CSV / Local). Read and written via `get_data_source_modes` / `set_data_source_modes` (`services/data_source.rs`).
- **UI:** a `CSV / Local | Plaid` segmented control (`views/data_source_toggle.rs`) on `/pending` (Ledger / Banking) and `/portfolio` (Investments).
- **Ledger CSV mode:**
  - Import Bank CSV, Scan Folder, Paste Pending and the per-row pending-charge picker are available.
  - Delete is available on `/pending` and the `/budget` ledger table.
- **Ledger Plaid mode:**
  - The CSV controls above are hidden, and **Sync Plaid** appears.
  - The server returns `409` for CSV imports, Paste Pending, pending settlement and Pending-row deletes.
- **Investments:**
  - The per-account "Source Mode" select is now a read-only badge.
  - An account is Plaid-owned only when the Investments toggle is on Plaid **and** Plaid sync has marked it `api_managed`.
  - Plaid-owned accounts reject holdings CSVs and trade confirmations and skip payroll estimation.
  - Switching back to CSV deletes nothing.
- **Plaid sync:**
  - Sync Plaid skips token refs whose surface is in CSV mode, with a warning.
  - It returns `409` if both surfaces are in CSV mode.

### B. Pending-to-Closed Charge Matching (`/pending`, CSV mode)
- **Matching sources:**
  - **Deterministic pre-match on inbox load** (`budget_app_services::triage::pending_match`): an exact amount, or within ±25% with merchant overlap, posted between 14 days before and 5 days after. Matches are one-to-one.
  - **Auto-Fill with Gemini** also receives open Pending/Expected charges (account numbers scrubbed) and may return `pending_matches`. These are validated, then pre-selected, never auto-applied.
- **Picker:** each closed (`Settled`) row has a searchable "Settles pending charge" picker. Search by merchant, amount or date. Charges already claimed by another row are hidden.
- **On Triage** (one unit of work, `BUDGET-NO-DOUBLE-CHARGE-1`), for expense, transfer and income treatments:
  - A selected `Pending` row is deleted.
  - An `Expected` placeholder is linked via `matched_transaction_id`.
  - Rollover, fund-draw and obligation-backed pending rows are refused.

### C. Prior-Month Carryover Corrections (Done, uncommitted)
- **Problem:** a month's leftover is frozen into the next month's rollover row, which is never edited. A March pending charge settled by an April charge was therefore counted twice (once via April's rollover, once as the April charge). Late CSV rows dated in a closed month were never carried forward at all.
- **Fix:** `m0016_transaction_carryover_correction` adds `transactions.is_carryover_correction`. When a `/pending` triage touches a month whose leftover was already rolled forward, `budget_app_services::CarryoverService` posts ONE correction row in the current month (rollover/Other bucket, `Settled`) for the net change those months missed, in the same unit of work. "Already rolled" = the next month has its rollover row; a row created before that row was counted by it.
- Correction rows count in the month net like the rollover row, are excluded from spending totals and annual actuals, and cannot be deleted or recategorized.
- Triage opens the current month first (same lazy init as the Ledger), so a correction always has a home.

### Known limits / follow-ups
- The `/budget` Budget Assistant can still create pending rows in Plaid mode. It is not gated.
- **Plaid sync, phases 1–3 built (2026-12-08, `docs/PLAID_SYNC_DESIGN.md`, signed off).** **Sync Plaid** now registers each `transactions` token ref as a `plaid_items` row and runs the cursor engine (`PlaidSyncService::sync_vault_item` → `SeaOrmPlaidSyncEngine`):
  - A settled charge takes over its pending row (category, comment and links kept).
  - Cancelled pending charges are removed.
  - Bank corrections update raw facts only.
  - Changes to already-rolled months post one carryover correction through the `CarryoverCorrector` port.
  - The whole update is applied in one unit of work.
  - Transactions dated before `max(tracking_start_date, users.ledger_plaid_since)` are skipped (m0017).
  - Plaid accounts are matched to CSV-era accounts by institution and mask (§2.9).
  - **Not built yet:** phase 4 (page-open/background sync, single-flight, "Last synced"), phase 5 (balances/holdings into app-services, cached vs live balances), phase 6 (delete `pull()`). Until then, sync is manual.
  - Token setup: `docs/PLAID_TOKEN_RUNBOOK.md` → "How Tokens Map to Your Accounts" (one Item per login, select all accounts).
- Edits on `/budget` to rows in closed months are already refused; deleting a correction row is refused.

## 4. Next Week: Plaid Production Token Linking (`docs/PLAID_TOKEN_RUNBOOK.md` Phase 2)

1. Activate Plaid Trial plan (`10` cumulative Production Items), register an `https://` redirect URI, and link **Morgan Stanley first (1/10)** via Plaid Quickstart (`products: ["investments"]`).
2. Dual-backup `access_token` into `budgettrackerprodkv` (`plaid-access-morgan-stanley`, tagged) + password manager.
3. Add `PLAID_ENV=production`, `PLAID_SECRET=<prod>`, `KEY_VAULT_URL=https://budgettrackerprodkv.vault.azure.net/`, and `PLAID_TOKEN_REFS=morgan-stanley:investments:plaid-access-morgan-stanley` to `.env`, restart the server, and click **Sync Plaid**.
4. Once Morgan Stanley holdings confirm, link Schwab, Fidelity, Bank of America, and Synchrony (5 of 10 slots total).
5. Merge `feat/next-round-sync-and-backfill` → `main` after `./scripts/gate.sh`, then run `./scripts/install-local.sh` to install the standalone ~35 MB binary into `~/.local/budget-tracker/`.
