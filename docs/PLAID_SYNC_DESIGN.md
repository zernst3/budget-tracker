# Plaid Sync: Design

Status: **Signed off 2026-12-08** ("Do continue the Plaid build"), with the §3 recommendations. This changes the sync's structure (one path instead of two), adds a domain port, and adds schema, so it is a one-way door (`ORCH-ONE-WAY-DOOR-1`). **Phases 1–3 and account matching (§2.9) are built**; phases 4–6 are not (§5).

Provenance: Zach, 2026-12-08 (the "Plaid is just a replacement for the CSV upload" conversation). Decision §3.6 (carryover port) was approved the same day.

---

## 0. Purpose: Plaid replaces the CSV upload, nothing more

Plaid is the **source of raw facts**. Everything the app does with those facts stays in the app, exactly as it works with CSVs today.

| Layer | Owned by | Examples |
|---|---|---|
| **Raw facts** | Plaid (replaces bank/holdings CSVs) | Transactions (date, amount, merchant, pending or settled, account); cash balances; holdings (shares, cost basis) |
| **Decisions** | The app; a sync never overwrites them | Category, comment, transfer, income kind, fund draws, deficit financing, expected-expense matches, carryover corrections |
| **Derived numbers** | The app, computed as today | Budget math, rollovers, live prices (market-data chain), DRIP estimates, net worth, the AI review |

**The one rule:** a sync writes raw-fact fields only. It never writes a decision field, and it never deletes a row's decisions except by deleting a row Plaid says no longer exists.

How today's CSV workflow maps:

| CSV mode today | Plaid mode |
|---|---|
| Bank CSV upload / Scan Folder | Transaction sync. Same inbox, same triage, same AI auto-fill. |
| Paste Pending + "Settles pending charge" picker | Automatic: Plaid links each settled charge to its pending one and reports cancelled ones. The picker is not needed. |
| Running balance extracted from checking CSVs | Balance sync (`BUDGET-CASH-1` unchanged: balances never enter budget math). |
| Holdings CSV upload | Holdings sync, through the same per-account upsert the CSV upload uses. |
| Live prices between uploads | Unchanged. |

---

## 1. Where the code is today

There are two half-built syncs.

### 1.1 Path A: the Key Vault sync (wired to the **Sync Plaid** button)

`sync_plaid_vault_accounts` in `crates/budget-ui/src/services/plaid_vault_sync.rs`, called from `/pending` and `/portfolio`.

What it does well:
- Reads access tokens by reference from Key Vault / `.env` per `PLAID_TOKEN_REFS` and never creates Plaid Link Items (`BUDGET-PLAID-TOKEN-VAULT-1`).
- Honors the per-surface data-source toggles (m0015).
- Balances: creates `accounts` rows for labels and updates depository `CashBalance`s.
- Holdings: per-account upsert through the same path as a holdings CSV upload (re-baselines DRIP).
- Records `ITEM_LOGIN_REQUIRED` for the re-auth banner.

What is wrong for transactions:
1. **Only `added` is applied.** `modified` and `removed` are ignored, so:
   - pending charges are never removed when they settle (a **double count**, even inside one month);
   - cancelled pending charges stay forever;
   - amount and date corrections from the bank are never applied.
2. **No cursor is stored.** Every sync re-pulls the full history from scratch, capped at 20 pages, and relies on dedup.
3. **A second sign-flip site** (`-ptxn.amount` inline), which violates `BUDGET-PLAID-SIGN-1`'s "flip exactly once, in the mapper".
4. **Signature dedup** on `(date, amount, description)` can drop a real second identical charge on the same day.
5. **Not atomic.** Each row is saved alone, outside a unit of work (`SERVICE-TX-1`), and save failures are swallowed.
6. **Business logic in a server fn** rather than app-services (`ARCH-STRICT-LAYERING-1`).
7. The `/pending` copy says "Plaid settles pending charges automatically", which is **false today**.

### 1.2 Path B: the sync engine (correct mechanics, unreachable)

`SeaOrmPlaidSyncEngine` (infrastructure) + `PlaidSyncService` (app-services), reached only through the `pull()` server fn, **which no view calls**.

What it does well:
- Cursor-based `/transactions/sync`; each page is applied in one unit of work together with the cursor advance.
- Handles `added` / `modified` / `removed`, plus a rolling 30-day reconcile.
- Dedups by `plaid_transaction_id` only, uses the mapper's single sign flip, and honors the cutover guard.
- On `modified`, it **keeps the user's decisions** (category, transfer, comment, flags, match link).
- On `removed`, it restores a matched expected placeholder.

Gaps:
- It expects `plaid_items` rows (app-created Link Items), which this deployment never creates.
- It overwrites `created_at` on every `modified` upsert. That breaks the carryover freeze check (§2.4), which keys off `created_at`.
- No carryover corrections.

---

## 2. Target design

### 2.1 One sync path

`PlaidSyncService` (app-services) orchestrates every Plaid sync. The engine does the transaction mechanics. The **Sync Plaid** server fn becomes thin:
- authenticate;
- check the mode gate;
- resolve tokens from the vault;
- call the service;
- map the result to the DTO.

Balances and holdings move into app-services use-cases too, reusing the existing balance-upsert and holdings-upsert services. `pull()` is deleted (or becomes an alias of Sync Plaid).

### 2.2 Connections: `plaid_items` rows registered from `PLAID_TOKEN_REFS`

Each `transactions` token ref is upserted into `plaid_items` on sync, keyed on `(user_id, access_token_ref)`:
- `institution_name` comes from the slug.
- `access_token_ref` is the **secret name**, never the token.

This is a local bookkeeping row. It creates nothing at Plaid and stores no token (`BUDGET-PLAID-TOKEN-VAULT-1`). It holds the cursor and `last_synced_at`. Investment refs need no cursor and stay env-driven.

### 2.3 Transactions: cursor sync, raw facts only

The whole update (every page until `has_more` is false) is applied in one unit of work: rows, the carryover correction, and the cursor commit together. Plaid only promises that a pending charge's `removed` and its settled `added` land in the same update, not the same page, so applying page by page could delete a triaged pending row before its settled charge arrives to take it over. On `TRANSACTIONS_SYNC_MUTATION_DURING_PAGINATION` the walk restarts from the stored cursor (up to 3 times), as Plaid documents. Before writing, the update is consolidated in memory: the repositories read committed rows only (not the open unit of work), so a `removed` for a pending id that a settled charge in the same update supersedes is dropped (otherwise it would find the row under its old id and delete the take-over), a row added and removed in the same update is never written, and a `modified` for a row added in the same update folds into the add. Found by the Plaid Sandbox run on 2026-12-08; the in-memory test fakes read their own writes and could not show it.

| Plaid event | Effect |
|---|---|
| `added` (pending or settled, no pending link) | Insert an uncategorized row (it lands in the triage inbox). Skip rows dated before the cutover (`BUDGET-CUTOVER-1`, §2.7). Dedup by `plaid_transaction_id`. |
| `added` settled, with `pending_transaction_id` = an existing pending row | **The settled charge takes over the pending row** (decision §3.2): the existing row is updated in place with the settled raw facts (new `plaid_transaction_id`, amount, date, status `Settled`). All decisions and links survive because it is the same row. The `removed` event for the old pending id then finds nothing and no-ops. |
| `modified` | Update raw-fact fields only: date (and month), amount, merchant name, pending flag, account, Plaid category. Keep every decision field **and `created_at`**. |
| `removed` | Delete the row and restore any matched expected placeholder (existing behavior). |

The rolling 30-day reconcile stays as a drift catcher. With `created_at` preserved, it is a no-op for unchanged rows.

**Verified at build (2026-12-08, `ORCH-TRAINING-CUTOFF-1`, plaid.com/docs/transactions/transactions-data):** Plaid delivers pending → posted as `removed(pending id)` plus `added(posted, pending_transaction_id = pending id)`, not as `modified`, and the two are not guaranteed to share a page. The engine applies `added` before `removed` within the gathered update, so the take-over always wins; it also follows the link on `modified` in case one ever arrives that way.

### 2.4 Carryover corrections (approved: option 1)

A new domain port `CarryoverCorrector` (in `budget-domain`, next to `RowChange`, which moves there) is implemented by `CarryoverService` (app-services). It is injected into the engine at wiring time in `budget-ui`. Infrastructure never imports app-services (`ARCH-STRICT-LAYERING-1`). The engine posts the correction inside the page's unit of work.

The correction rule is generalized so Plaid and triage share one definition of "what a rolled month already carried" for a row:

- **Created before the month was frozen:** what the freeze saw, i.e. the row's stored contribution.
- **Created after the freeze, already triaged:** its stored contribution, because triage posted a correction for it at the time.
- **Created after the freeze, still untriaged:** zero, because triage will carry it when it is triaged.

Missed amount = (what the row should carry now, in its **new** month if rolled) − (what it carried, in its **old** month if rolled). This handles a bank date correction that moves a row across months. Triage behavior is unchanged: its `before` row is always untriaged. Untriaged inserts post nothing.

### 2.5 Balances

Depository balances update `CashBalance` as today (`BUDGET-CASH-1`: balances never enter budget math).

**Verify at build:** Plaid bills `/accounts/balance/get` per call, while `/accounts/get` returns cached balances at no extra cost. If so, scheduled syncs use cached balances and only the manual **Sync Plaid** click forces a live balance.

### 2.6 Holdings

`/investments/holdings/get` → the existing per-account holdings upsert, the same as a CSV upload (`DRIP_REALTIME_DESIGN.md` locked decision 7). Each sync re-baselines that account's confirmed shares and cost basis, so the DRIP estimate resets to Plaid's real share count (decision §3.4). Live prices keep moving values every second between syncs, unchanged.

**Verify at build:** how often institutions refresh holdings at Plaid (typically about daily). Polling faster than that buys nothing.

### 2.7 Switching between CSV and Plaid (decision §3.3)

The Ledger toggle records **when** it was switched to Plaid (`ledger_plaid_since`, a date).

- Plaid transactions dated before `ledger_plaid_since` are skipped, like the existing `tracking_start_date` guard. CSV stays the source for those dates, so nothing is double-imported at the switch.
- While Ledger is in Plaid mode, CSV import and Paste Pending are blocked (as Paste Pending already is, 409), so Plaid is the only source going forward.
- Switching back to CSV keeps every Plaid row and the cursor. CSV import resumes, and a later switch to Plaid sets a new `ledger_plaid_since`.

The Portfolio toggle already works this way per account (Plaid-managed accounts refuse holdings CSVs).

### 2.8 Re-sync cadence (decision §3.1)

- **Manual:** the **Sync Plaid** button (live balances).
- **On page open:** `/budget`, `/pending` and `/portfolio` trigger a sync if the last one is older than 15 minutes.
- **Background:** while the server runs, transactions sync every 60 minutes and holdings every 6 hours.
- **Single-flight:** one sync at a time per user (a second request waits for and returns the running one's result). Each run is idempotent, so a crash mid-run is safe to repeat.
- The UI shows "Last synced <time>" and any re-auth banner.

**Later (deployed only):** Plaid's `SYNC_UPDATES_AVAILABLE` webhook can replace the timer for transactions. It needs a public URL, which local mode does not have.

### 2.9 Account identity: one token per login, matched to the accounts you already have

One Plaid Item (one access token) covers **every account the user selects at one institution login**. A Production Item is spent when Link completes, not per account, so:

- Link each login **once**, selecting every account at that login (checking, savings, card, brokerage) in Link's account-select screen. Adding an account later uses Link update mode with account selection on the same Item, which keeps the token and spends no Item (plaid.com/docs/link/update-mode).
- The same secret can be listed under both products in `PLAID_TOKEN_REFS` (once as `transactions`, once as `investments`) when one login holds both kinds of account.

The first Plaid sync must land on the accounts the CSVs already created, or every account would appear twice. Matching, per Plaid account:

1. An account already linked to that `plaid_account_id` is used.
2. Otherwise an **unlinked** account at the same institution whose mask matches. CSV labels carry 3–5 trailing digits (`…166`, `…85966`) and Plaid carries the last 4, so masks match when one is a suffix of the other and the shorter has at least 3 digits. An exact mask wins over a suffix match. A suffix match also needs to be unique **across the login**: if another Plaid account at the same Item also fits the CSV mask (CSV `000` fits Plaid `0000`, `2000` and `3000`), nothing is reused, because which one claims it would depend on Plaid's listing order (seen in the Sandbox run). If more than one existing account fits, nothing is reused either. In both cases a new account is made rather than merging by guess.
3. Otherwise a new account is created.

The match is saved (`plaid_account_id`, `plaid_item_id` on the account row), so later syncs use rule 1. Cash balances and holdings reuse the existing label by the same rule so the Portfolio shows one account, not a CSV copy and a Plaid copy.

### 2.10 Pending charges entered before the switch

At the switch, the ledger may hold pending charges that Plaid will report again: rows from Paste Pending (and any pending row a CSV produced) are manual, carry no Plaid id and usually no account. Without a hand-over, each would count twice: once as the manual row and once as Plaid's transaction.

**Hand-over (every sync, in the engine).** Before writing a sync's rows, the engine lists the user's *pre-Plaid charges*:

- open pending rows with no Plaid id that are not carryover rows or fund draws (`Transaction::is_pre_plaid_pending`), and
- settled manual rows dated **on** the cutover day (a CSV imported the morning of the switch) A CSV row stores its duplicate-check key (`csv:…`) in `plaid_transaction_id`; that key is not a Plaid id (`Transaction::carries_plaid_id`).

It then pairs Plaid transactions that are new to the ledger (not stored, and not settling a pending row Plaid already owns) with them:

- A pending row is paired by the triage matcher (`budget_domain::pending_match`, moved from app-services so the engine can use it under `ARCH-STRICT-LAYERING-1`): one to one, minimum score, Plaid's date from 5 days before to 14 days after the row. Because the pairing is applied without review (the triage matcher only suggests), a pair whose amounts differ (a tip) is kept only when every merchant word of the shorter description matches the other; exact-amount pairs need only the matcher's score. In the Sandbox run a pasted "AMAZON RETAIL" $8.82 was otherwise paired with an unrelated "Amazon.com*…" $11.28.
- A settled cutover-day row needs a settled Plaid transaction with the exact amount, within a day, and overlapping merchant words. A hand-entered cash row must not merge with a card charge of the same amount.

A paired Plaid transaction **takes over the row** (same id, Plaid's raw facts, the user's category, comment and treatment kept, as in §2.3's pending-to-settled take-over) instead of being inserted, and it is exempt from the cutover guard: a pre-switch pending charge whose Plaid twin is dated before `ledger_plaid_since` still closes. The take-over is reported to the carryover check like any other rewrite. `SyncSummary::adopted` counts them; the sync message shows the count.

**Leftovers.** A pre-Plaid pending row that no Plaid transaction claims (a hold cancelled before the switch, or a card not linked) stays open. These rows have no account, so the app cannot tell the two cases apart and never deletes them on its own. In Ledger Plaid mode `/pending` lists them under "Pending charges from before the switch to Plaid", each with **Remove**. Removal is refused for anything but a pre-Plaid pending row (Plaid's own pending rows are settled or removed by Plaid only), and posts a carryover correction when the row's month already rolled over (`TriageService::remove_pre_plaid_pending`).

**Gap.** A charge in neither the last CSV nor Paste Pending, dated by Plaid before the cutover, is skipped by the guard and imported by nobody. The switch runbook (`docs/PLAID_SWITCH_RUNBOOK.md`) closes it by procedure: import the CSV and paste pending charges on the switch day itself.

### 2.11 Split payments and held money

One bank row is sometimes several things at once. A sublet's first payment of $3,308.71 is $678.71 of December rent (income) plus a $2,630.00 refundable security deposit, which is not the user's money. Two general tools cover it; neither is specific to rent.

**Split** (`TriageService::split`). A posted inbox row is divided into 2 to 10 parts, each going the row's direction, summing to it to the cent. Each part is a manual, settled row in the same month, on the same date and account, with `split_parent_id` naming the bank row; it lands in the inbox and is triaged on its own. The bank row becomes a transfer (`is_transfer = true`), so it stays in the ledger for cash flow and every budget sum already excludes it (`BUDGET-TRANSFER-EXCLUDE-1`); only the parts count. No new exclusion is added to the math, so no SQL mirror can miss it. A split needs no carryover correction: the parts carry the bank row's `created_at`, so the rolled-month check counts them exactly as it counted the row.

**Held money** (`TriageService::hold`). A posted inbox row (or a part) marked as held money becomes a transfer with `held_label` set to a name the user chooses ("Sublet security deposit"). It is never income and never an expense. A name's balance is the sum of its rows: positive is held for someone else, negative is owed back to the user. Returning the deposit is held under the same name, which brings the balance to zero. `/portfolio` lists the balances; Cash and Net Worth include the money because it is in the account.

**Undo** (`TriageService::undo_split_or_hold`). On a held row it undoes only the hold (a held part stays a part). On any other split row (the bank row or a part) it undoes the whole split: the parts are deleted, whatever they were triaged as, and the bank row returns to the inbox. A rolled month gets a carryover correction. The ledger refuses to delete a part or a split bank row on its own.

**Sync.** A bank correction keeps both decisions (`keep_user_decisions` copies `split_parent_id` and `held_label`). When Plaid removes a split bank row, the engine deletes its parts first and reports them to the carryover check: the parts, not the excluded bank row, are what counted.

**Income timing.** Income is counted in the month its cash arrives, never ahead of it. A month that ends in the red carries the shortfall into the next month, where later income offsets it.

---

### 2.12 Checking with the bank on every sync

`/transactions/sync` and `/investments/holdings/get` return what Plaid already holds, and Plaid fetches from most institutions one to four times a day on its own schedule. On 2026-12-10, Plaid had not fetched from the bank for about 17 hours, so charges that had already posted still showed as pending and the sync had nothing new to bring in. The owner's goal is that Sync shows each account as it is at that moment.

- Before syncing, the server calls `/transactions/refresh` (bank and card connections) or `/investments/refresh` (brokerages) for every configured connection at once. It then checks `/item/get` (`status.transactions.last_successful_update` or `status.investments.last_successful_update`) every 2 seconds until Plaid reports a newer fetch, for up to 30 seconds. Plaid documents a refresh as usually under 10 seconds and sometimes 30 or more.
- The sync runs whatever happens. A refused refresh (plan without the add-on, unsupported institution) or one still running after 30 seconds only means the sync shows Plaid's older data, and the sync message says how old ("Plaid last checked Dec 9, 7:02 PM").
- The sync message carries one note per connection, for example "Bank of America: Plaid checked for new data just now (Dec 10, 11:46 AM)".
- Cost: both refresh add-ons are in Plaid's Trial plan (the owner checked on 2026-12-10). Paid plans bill them per request, so each Sync click then costs one refresh per connection.
- Balances were already live: `/accounts/balance/get` asks the bank on each call.
- Even a fresh fetch shows what the bank's data feed reports, which can trail the bank's own app (an ACH hold that posts under a new name, for example).

## 3. Decisions for sign-off

| # | Decision | Recommendation | Alternatives |
|---|---|---|---|
| 3.1 | Re-sync cadence | Manual + on page open if older than 15 min + background (transactions 60 min, holdings 6 h), single-flight | Manual only; or a tighter timer (watch per-call billing, §2.5) |
| 3.2 | A settled charge whose pending charge you already triaged | **Takes over the pending row**: same row, so category, comment, treatments and links carry over and it skips the inbox | Delete the pending row and send the settled charge back to the inbox for re-triage |
| 3.3 | CSV → Plaid switch | `ledger_plaid_since` cutover date; CSV is blocked while Plaid is on; both directions keep all rows | Per-account cutover dates; or signature dedup across sources (fragile, §1.1 item 4) |
| 3.4 | Holdings for Plaid-managed accounts | Plaid's share count is confirmed truth each sync; the DRIP estimate only fills the gap between syncs | Keep DRIP estimating on top of Plaid shares (double counts reinvested dividends) |
| 3.5 | Connection bookkeeping | Register `transactions` token refs as `plaid_items` rows (cursor + last sync); creates nothing at Plaid | A separate cursor table keyed by secret name |
| 3.6 | Carryover corrections across the layer boundary | **Approved 2026-12-08:** `CarryoverCorrector` domain port | Move the calculation to the domain; post after the sync (not atomic) |

---

## 4. Data model changes

- **m0017:**
  - A `ledger_plaid_since DATE NULL` column on the data-source settings row (m0015), set when the Ledger toggle moves to Plaid.
  - A unique index on `plaid_items (user_id, access_token_ref)` if one is not already present.
- **No change to `transactions`:** the pending link comes from the Plaid payload at sync time.
- **m0018** (§2.11): `transactions.split_parent_id UUID NULL REFERENCES transactions(id) ON DELETE CASCADE` and `transactions.held_label TEXT NULL`, with partial indexes. Expand-only; no data seeded.
- Expand-only (`ARCH-EXPAND-CONTRACT-1`).

---

## 5. Build phases

Built: phases 1–3 and §2.9 (2026-12-08). Not built: phases 4–6. Until phase 4, sync is the manual **Sync Plaid** button only; until phase 5, balances and holdings still run inside the `sync_plaid_vault_accounts` server function.

1. **Consolidate.**
   - Register token refs as `plaid_items`.
   - Route Sync Plaid's transaction part through `PlaidSyncService` + the engine.
   - Engine fixes: keep `created_at`; the settled charge takes over the pending row.
   - Drop the inline sign flip and signature dedup; one unit of work per update (§2.3).
   - Fix the `/pending` copy.
   - Tests: pending → settled (same and different id, either event order), cancelled pending, amount correction, idempotent re-run.
2. **Carryover port.** `CarryoverCorrector` + the generalized rule (§2.4).
   - Unit tests on the rule.
   - Engine tests with a recording fake corrector (cross-month settle, late add, date move across months, reconcile no-op).
3. **Cutover.** m0017 `ledger_plaid_since`, the skip guard, CSV blocked in Plaid mode.
4. **Cadence.** Page-open staleness check, background timer, single-flight, "Last synced" display.
5. **Balances and holdings.** Move into app-services; cached vs live balances (after the billing check); the DRIP re-baseline on each holdings sync.
6. **Cleanup.** Delete `pull()`; update USER_GUIDE, TECHNICAL_GUIDE, HANDOFF.

Each phase passes `./scripts/gate.sh`, is runtime-verified against `PLAID_MODE=mock` and a scratch DB clone (`ORCH-VERIFY-RUNTIME-1`), and ships as its own commit.

## 6. To verify against current Plaid docs at build (`ORCH-TRAINING-CUTOFF-1`)

- ~~How a pending → posted transition appears in `/transactions/sync` (§2.3).~~ Verified 2026-12-08: `removed` + `added` with `pending_transaction_id`, possibly on different pages.
- Per-call vs per-Item billing for `/accounts/balance/get`, `/accounts/get`, `/transactions/sync` and `/investments/holdings/get` (§2.5, §3.1).
- Holdings refresh frequency at institutions (§2.6).
- Webhook availability and setup for `SYNC_UPDATES_AVAILABLE` (§2.8, deployed only).

## 7. Unchanged

Triage, AI auto-fill, categories, treatments, budget math, rollovers, live prices, DRIP estimation between syncs, the AI review, and all of CSV mode.
