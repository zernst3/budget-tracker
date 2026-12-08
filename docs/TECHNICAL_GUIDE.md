# Budget Tracker — Technical Guide

Authoritative technical overview of the `budget-tracker` workspace. Update this file alongside `docs/USER_GUIDE.md` whenever behavior, schema, or architecture changes.

---

## 1. Workspace & Layering (`ARCH-STRICT-LAYERING-1`)

- **`crates/budget-domain`**: Pure domain types, typed IDs, exact-Decimal `Money` (`BUDGET-MONEY-1`), repository/UoW traits, and single-source predicates (`counts_in_budget`, `counts_in_actual`, `counts_in_month_expense_remaining`, `fixed_category_spent`, `last_business_day_of_month`, `effective_pending_month_date`). Zero framework/ORM/HTTP dependencies.
- **`crates/budget-entities`**: SeaORM entity definitions mirroring Postgres tables and enums.
- **`crates/budget-mappers`**: Pure entity ↔ domain mappers (including Plaid sign normalization `BUDGET-PLAID-SIGN-1`).
- **`crates/budget-migration`**: Ordered, additive, reversible SeaORM migrations (`m0001`–`m0013`):
  - `m0001`–`m0009`: Genesis schema, Auth/WebAuthn/TOTP, placeholder match link, deficit financing, comments, transfer flag, portfolio insights (`positions`, `cash_balances`, `review_runs`), DRIP realtime, category `effective_until`.
  - `m0010_external_sync_health`: `external_sync_connections` health & drift tracking for Lunch Money v2 / SnapTrade.
  - `m0011_paycheck_monthly_override`: Nullable `paycheck_config.monthly_amount_override NUMERIC(18,2)` for exact odd-cent monthly budgeted net pay (`$5,836.03`).
  - `m0012_account_institution_mask`: Nullable `institution_name TEXT` and `account_mask` on `accounts` and `positions`; shared `budget_domain::account::detect_institution_and_mask` parses institution + 3–5 digit account mask from CSV filenames/headers (ignoring calendar years `2020..=2035`) for both `/pending` CSV uploads and `/portfolio` Upload Holdings CSV.
  - `m0013_account_mask_5_and_401k_contributions`: Widens `accounts.account_mask` and `positions.account_mask` to `VARCHAR(5)` and adds `portfolio_account_settings (user_id, account_label, auto_payroll_enabled, per_paycheck_amount NUMERIC(18,2), last_applied_paycheck_date DATE, api_managed BOOLEAN, updated_at TIMESTAMPTZ)` for single-holding 401(k)/payroll contribution estimation (`services/portfolio_payroll.rs::save_portfolio_account_configs`). Multi-file, multi-bank, and multi-account brokerage CSV uploads (`services/portfolio_intake.rs::upload_portfolio_csv_batch`, `services/portfolio_csv.rs`) support Fidelity (UTF-8 BOM, multi-account, and 401(k) CIT funds without standard tickers), Charles Schwab (`Qty (Quantity)`, `Mkt Val (Market Value)`, `Cash & Cash Investments`), and Morgan Stanley ("Holdings Ungrouped" multi-line metadata preambles up to 40 lines), preserving intentional `••••mask` account labels while stripping raw account numbers. `PriceQuote` carries Finnhub `daily_change` (`d`) and `daily_change_pct` (`dp`), and `portfolio_snapshot` aggregates trailing-12-month `dividend_events` in one query (`SPIRIT-OPTIMIZE-1`) to populate Morgan Stanley-style holding metrics and `AccountSummaryRowDto` for `/portfolio`'s unified 3-view table (`Aggregate Account Summary`, `Holdings`, `Configurations`). Re-uploading a CSV baseline calls `mark_account_baseline_synced` to bump `last_applied_paycheck_date = today`, and switching an account to `api_managed = true` ("Via API") disables `auto_payroll_enabled` so API ground truth supersedes uploaded/estimated shares without double-counting.
  - `m0014_position_fallback_price`: Adds nullable `manual_unit_price NUMERIC(18,6)` and `benchmark_base_price NUMERIC(18,6)` to `positions`. Any uploaded brokerage CSV with `Current Value`/`Market Value` stores its implied unit price alongside `SPY`'s price at upload; when `MarketDataProvider` returns `None` for any holding (e.g. 401(k) CIT), `compute_fallback_proxy_quote` scales `manual_unit_price` by `SPY_now / benchmark_base_price` (`market:sp500_proxy`). Server-side `finnhub_ws::FinnhubLiveHub` maintains one `wss://ws.finnhub.io` connection (≤50 symbols + `SPY`) wrapped by `CachedMarketDataProvider` (10-min REST TTL + `Semaphore(3)` burst pacing + 0ms WS tick overlay) and fans out throttled live trade ticks over authenticated SSE `GET /api/quotes/stream` (`BUDGET-AUTH-GATE-1`; set `SIMULATE_LIVE_QUOTES=1` in local dev to synthesize 1-second ticks around real cached closing prices for off-hours verification). `get_brokerage_connections` & `start_brokerage_reauth` surface `external_sync_connections` / `api_managed` re-auth alerts on `/portfolio`, and `services/portfolio_assistant.rs` (`propose_portfolio_action` / `confirm_portfolio_action`) provides a Propose → Confirm agentic assistant for portfolio triage, account renaming, cash balances, holdings, and configs. `services/plaid_vault_sync.rs` (`plaid_vault_sync_status` / `sync_plaid_vault_accounts`) implements read-only Key Vault Plaid sync over `PLAID_TOKEN_REFS` (`<slug>:<transactions|investments>:<secret_name>`), reading pre-stored `access_token`s from `AzureKeyVault` (`KEY_VAULT_URL`, or `EnvSecretVault` in `PLAID_ENV=sandbox` only), syncing `/accounts/balance/get`, `/transactions/sync`, and `/investments/holdings/get`, marking synced brokerages `api_managed = true`, and recording `ITEM_LOGIN_REQUIRED` in `external_sync_connections` (`BUDGET-PLAID-TOKEN-VAULT-1`, `docs/PLAID_TOKEN_RUNBOOK.md`).
- **`crates/budget-app-services`**: Use-case orchestration (`MonthLifecycleService`, `TriageService`, `FundService`, `DeficitFinancingService`, `CsvImportService`, `OnboardingService`, `PlaidSyncService`, `ConfigDrivenIncomeExpectation`, `historical_backfill` parser & annual actuals calculator).
- **`crates/budget-infrastructure`**: Postgres repositories (`SeaOrmUowProvider`), Gemini adapters (`GeminiAdvisor`, `GeminiTriageSuggester`, `GeminiBudgetAssistant`, `GeminiTradeIntake`) with shared `post_gemini_json_with_retry` (bounded backoff on `429`/`5xx` + allow-listed model fallback), Lunch Money v2 & SnapTrade clients, and secret vault adapters.
- **`crates/budget-ui`**: Dioxus 0.7 fullstack web app (`budget-server` Axum + WASM client) plus native admin CLIs (`provision-user`, `seed-onboarding`, `seed-local-demo`, `backfill-historical`). Ledger inline mutations (`services/ledger_edit.rs`) include `update_transaction_inline`, `set_transaction_transfer` (`is_transfer = true`, clearing `category_id` & `income_kind` so expense/income impact is `$0.00`), and `delete_ledger_transaction` (ownership-checked, open-month-only, rollover-protected). `/pending` supports **Import Bank CSV**, **Paste Pending**, **Auto-Fill with Gemini**, single-row **Triage** / **Delete**, and batch **Triage All**.

---

## 2. Core Financial Invariants (`CONVENTIONS.md`)

1. **Exact Decimal Money (`BUDGET-MONEY-1`):** All monetary figures use `Money` (`rust_decimal::Decimal`, Postgres `NUMERIC(18,2)`). No `f32`/`f64` anywhere in budget or portfolio math.
2. **Actual vs. Committed (`BUDGET-STATUS-DRIVES-INCLUSION-1`, updated 2026-12-07):**
   - `counts_in_actual(status)`: `Settled` only.
   - `counts_in_budget(status)`: `Settled | Expected | Pending` (Committed totals, per-category `CATEGORY_SPENT_SQL`, bottom `Pending` ledger row).
   - **Last-business-day boundary (`effective_pending_month_date`):** Open `Pending` or unmatched `Expected` rows initiated on or after the last US bank business day of a month are deferred out of the closing month (in `get_month_ledger`, `get_envelope_summary`, and `month_net_for`) and surface read-only in the next month without eager-creating a future `months` row.
3. **No Double-Charging (`BUDGET-NO-DOUBLE-CHARGE-1`):** Fixed categories reserve `-budgeted` when unsettled and switch to `sum(counting_txns)` as soon as any counting transaction arrives. Matched `expected` placeholders (`matched_transaction_id IS NOT NULL`), fund draws (`is_fund_draw = true`), transfers (`is_transfer = true`), income (`income_kind IS NOT NULL`), and buffer-financed full-price tracking rows (`repayment_obligations.transaction_id`) are excluded from expense totals via the single shared predicate.
4. **Cutover & Historical Backfill (`BUDGET-CUTOVER-1`, updated 2026-12-07):**
   - Live CSV/API sync strictly excludes dates `< users.tracking_start_date`.
   - `backfill-historical` imports pre-cutover spreadsheet months as `status = closed` inside per-month `SeaOrmUowProvider` transactions, requiring the live cutover month to already exist so `ensure_current_month` never computes a rollover from a backfilled month.
5. **Cash Balance Separation (`BUDGET-CASH-1`):** `cash_balances` feed `/portfolio` Net Worth (`total_cash + total_positions - liabilities`, where `liabilities` sums the current open month's `|Committed| − |Actual (Closed)|` via `get_envelope_summary` — capturing Assumed Fixed bills like Rent plus Pending/Expected — plus active `repayment_obligations.remaining_amount`), **Total Cash**, **Available Cash (`Total − Reserved`)**, and the **Personal (Checking/Savings) vs. Investment Accounts** cash split (`summarize_cash_balances_split`) only; they never enter monthly budget math. Checking/savings CSV uploads on `/pending` automatically extract ending/running balances via `extract_bank_csv_ending_balance` (returning `None` for credit cards) and upsert into `cash_balances`.
6. **Auth Gate (`BUDGET-AUTH-GATE-1`):** Every data server function calls `require_authed_user().await?` first and scopes all queries to `user.id()`.

---

## 3. In-App Budget Assistant Architecture

- `GeminiBudgetAssistant` embeds both `docs/USER_GUIDE.md` and `docs/TECHNICAL_GUIDE.md` at compile time (`include_str!`) alongside the user's live month summary, categories, funds, open placeholders, recent settled transactions, and learned merchant history (PII-scrubbed).
- All data mutations follow **Propose → Confirm** (`propose_budget_action` → `confirm_budget_action`) with server-side validation:
  - `answer_question` (read-only answer grounded in docs + live data)
  - `create_expected_placeholder` / `create_expected_placeholders` (count-based dedup against existing open rows)
  - `create_settled_transaction` (posts a manual `settled` transaction so amortized/prepaid expenses count in Actual + Committed)
  - `delete_transaction` (deletes a user-owned non-rollover transaction in an open month)
  - `record_large_purchase_spread` (creates a `repayment_obligation` via `FundService`)
  - `contribute_to_fund` / `create_savings_fund` / `match_placeholder`
- `post_gemini_json_with_retry` retries `429`/`5xx` (600ms, 1500ms) and `run_assistant_proposer` / `run_triage_suggester` automatically fall back across `GEMINI_MODEL_IDS`.

---

## 4. Development & Verification Workflow

- Run `./scripts/gate.sh` (`fmt --check`, `clippy --workspace --all-targets -D warnings`, `cargo test`, wasm32 check) with `CARGO_BUILD_JOBS=2` before every commit.
- Build web bundle: `CARGO_OFFLINE=1 CARGO_BUILD_JOBS=2 dx bundle --platform web --package budget-ui --bin budget-server`.
- Historical backfill CLI: `DATABASE_URL=... ./target/debug/backfill-historical --email <email> --year <YYYY> --dir <tsv-dir>`.
- Every feature branch must update `docs/USER_GUIDE.md` and `docs/TECHNICAL_GUIDE.md` in the same branch as code.
