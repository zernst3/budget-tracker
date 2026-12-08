# Budget Tracker — User Guide

This guide explains how every screen and feature in Budget Tracker works, including how your numbers are calculated and the recommended way to handle common real-world scenarios.

---

## 1. Monthly Ledger (`/budget`)

### Actual vs. Committed Totals
At the top of `/budget` (and in the Envelope Summary footer) you always see two complementary totals:
- **Actual (Closed Only):** Only `settled` (posted/closed) bank and manual transactions. Pending authorizations, unposted manual placeholders, and not-yet-paid fixed bills are excluded so you see the exact money that has already cleared.
- **Committed (Spent + Assumed + Pending):** Your full monthly commitment — `settled` transactions **plus** open `pending` / `expected` charges **plus** unsettled **Assumed (Fixed)** bills (like Rent, Utilities, Phone). Once a real transaction arrives for a Fixed category, it **replaces** the assumed placeholder instead of double-charging you.

### Envelope Summary
- Displays 5 columns per category: **Category | Budgeted | Actual (Closed) | Committed | Remaining** (with a muted closed-only sub-line whenever closed and committed differ).
- **Collapsible categories & Unused ($0) section:** Click the **Envelope summary** bar to hide/show all category rows while keeping headers and totals always visible. Categories with `$0.00` budgeted and `$0.00` committed (such as International Travel categories in non-travel months) are automatically separated into their own collapsible **Unused / $0 committed categories** section at the bottom.
- **Rolling Other:** Your single rollover bucket (`Other`) carries forward any monthly surplus or deficit from month to month.

### Ledger Table & Bottom `Pending` Row
- Closed transactions are grouped chronologically by date (`2026-12-01`, `2026-12-02`, …).
- All open unposted charges (`pending` or unmatched `expected`) appear together in the **`Pending`** row at the **bottom** of the table.
- **Inline edits, Transfer toggle, & Delete on `/budget`:** Expand any day (or `Pending`) and click a row's **Category** cell to reassign its category, choose **`— Transfer / Card Payment (no expense) —`** (keeps the row tracked in the ledger for cash flow with `$0.00` expense/income impact), or choose **`— Delete transaction —`** to remove an accidental or duplicate entry from an open month.
- **Last-Business-Day Pending Rollover:** Any pending charge initiated on or after the last US bank business day of a month (for example, Friday Jan 29 when Jan 31 is Sunday, or Friday Dec 31 when Jan 1 is Saturday) is automatically excluded from the closing month's `Pending` row, Committed totals, and closing rollover, and appears in the **next month's** `Pending` row instead.

### Budget Assistant (`/budget`)
The Budget Assistant understands both **questions about how the app works** (it has full access to this User Guide and the Technical Guide) and **agentic data actions** (always **Propose → Confirm** so nothing mutates without your click):
- **Ask how-to / advice questions:** e.g. *"What's the best way to handle a yearly prepaid expense like Renter's Insurance?"* or *"Why didn't my Dec 31 pending charge count in December?"*
- **Add pending expenses (single or batch):** Paste an Amazon order confirmation email or a single pending charge.
- **Record a settled manual expense:** e.g. *"Record a settled $32.33 expense for Renter's Insurance on 2026-12-01"* (counts immediately in both **Actual (Closed Only)** and **Committed**).
- **Spread a large / annual purchase over N months:** e.g. *"Spread $388 Renter's Insurance over 12 months from Emergency Buffer"* — creates an official `repayment_obligation` so each monthly installment is tracked cleanly without distorting a single month's budget.
- **Contribute to or create a savings/sinking fund:** e.g. *"Move $200 to Vacation Fund"*.
- **Match a pending placeholder to a settled bank charge**, or **delete a duplicate/synthetic transaction**.

---

## 2. Pending Triage Inbox (`/pending`)

`/pending` is your unified intake queue for **both closed CSV/bank transactions and uncategorized pending charges**:
- **Import Bank CSV:** Upload one or more Bank of America, Synchrony, or credit card CSV exports (automatically deduplicated; rows before your `tracking_start_date` are skipped). The uploader automatically detects your **bank institution and account last 3–4 digits** from the filename (e.g., `BoA_4821.csv`, `MorganStanley_821.csv`) or CSV header and badges each row in `/pending` (showing a soft `No account linked` hint when missing).
- **Paste Pending:** Neither Bank of America nor Synchrony exports pending rows in CSV. Click **Paste Pending** right next to **Import Bank CSV**, paste the raw Pending table straight from your browser (or an order email), and Gemini extracts every pending charge into the triage inbox with an amber **`Pending`** badge (automatically skipping already-pending duplicates).
- **Auto-Fill with Gemini & Triage All:** Suggests categories and treatments for all inbox rows at once. **Auto-Learning:** The AI reads your recent confirmed and manually-edited transactions (most recently edited wins per normalized merchant, with sensitive account numbers scrubbed), so once you correct a merchant's category, future charges follow your choice. After reviewing/tweaking any rows, click **Triage All** to confirm every valid row in one click (any incomplete row stays in the inbox with an inline prompt).
- **Triage Treatments:**
  - **Pay directly (default):** Normal monthly expense in the chosen category.
  - **Pay from savings:** Draws from a tracked savings/sinking fund (does not re-charge the monthly budget because the money was already expensed when contributed).
  - **Spread over N months:** Finances a large or annual purchase from your buffer fund via a `repayment_obligation`, spreading the budget impact across `N` monthly installments.
  - **Transfer / card payment:** Internal account movement (e.g., credit card autopay, Synchrony Automatic Payment); tracked in the ledger for cash-flow visibility with `$0.00` impact on expenses and income. Rows matching common card-payment descriptions (`Automatic Payment`, `AUTOPAY`, `Payment Thank You`) pre-select this treatment automatically.
  - **Delete (on `/pending`):** Click **Delete** next to **Triage** on any inbox row to remove an accidental or duplicate entry cleanly.
  - **Count as income:** Unplanned inflow (cashback, points redemption, refund/gift); adds to the month's income.
  - **Paycheck / budgeted income:** Regular paycheck; reconciles against your expected monthly net pay without double-counting.
- Triaging a **`Pending`** row assigns its category/treatment and moves it out of `/pending` while keeping its status `Pending` — so it shows in `/budget`'s bottom `Pending` row and **Committed** totals while staying out of **Actual (Closed Only)**.

---

## 3. Account, Budget Settings & Year-End Planning (`/account`)

- **Expected Monthly Income:** Enter your exact budgeted monthly net pay (including odd cents like `$5,836.03` when two semimonthly paychecks are unequal due to commuter benefit deductions). In months when actual net pay is higher (e.g., no commuter benefits withheld while in Europe), the surplus automatically flows into your month-end net.
- **Budget Versions:** Create a new budget version for your yearly March raise/bonus reset or any mid-year life change (moving, promotion) without overwriting prior months' budgets.
- **Year-End Actuals & Inflation Planner:** Reviews settled actuals across the entire calendar year (combining backfilled historical months and live months) and previews monthly averages plus inflation-adjusted targets for your next budget version.
- **Categories (Permanent or One-Month Custom):** Add new categories on `/account` as either **Permanent (every month)** or **This month only (auto-retire)** (e.g. a one-off `"Business Expenses"` bucket that auto-retires at month-end while preserving history), toggle **Assumed expense (Fixed)** vs **Discretionary**, or soft-retire any category starting next month.
- **Auto-Backup:** Change-detected database backups keep your local data safe.

---

## 4. Portfolio & Available Cash (`/portfolio`)

- **Unified Single-Table View:** `/portfolio` uses one central table with 3 view-switcher buttons plus a compact **Net Worth / Invested Holdings / Cash** KPI strip at the top (showing **Total Cash** alongside **Personal (Checking/Savings)** vs. **Investment Accounts** cash). **Net Worth** equals `Invested Holdings + Total Cash − Unpaid Committed Expenses` (the exact current-month `|Committed| − |Actual (Closed)|` from `/budget` — including Assumed Fixed bills like Rent and all pending/expected expenses — plus remaining active spread-payment obligations, shown right beneath Net Worth). Use **Pause Live** / **Resume Live** to pause live 1-second updates while reading (resuming pulls that second's latest amounts immediately). Uploading checking/savings CSVs on `/pending` automatically extracts the ending/running cash balance (skipping credit cards) and updates your Personal Cash & Net Worth on `/portfolio` without affecting monthly budget math.
  1. **Aggregate Account Summary:** One row per account (plus a Portfolio Total footer) showing Market Value, Today's Change (`$` / `%`), Unrealized Gain/Loss (`$` / `%`), Adjusted Cost, Est. Annual Dividend, and Current Yield (Quantity omitted).
  2. **Holdings:** Collapsible per-account sections with Morgan Stanley-style holding columns — Symbol, Market Value, Today's Change, Last ($) / As Of, Quantity (with an `Est.` badge if DRIP/payroll-estimated), Unrealized Gain/Loss, Adjusted Cost, Div. / Share ($), and Current Yield.
  3. **Configurations:** One row per account with a **Source Mode** toggle (**Local CSV / Estimation** vs. **Via API**), **Account DRIP**, and **Auto 401(k) / Payroll** (`$` per paycheck + Last Synced) saved with a single **Save Configurations** button (plus **Sync Paychecks to 401(k)**).
- **Upload Holdings CSV(s) & Per-Account Separation:** Click **Import CSV / Paste** → **Upload Holdings CSV(s)** to select one or multiple brokerage CSVs across multiple banks (Fidelity, Charles Schwab, Morgan Stanley). Institution name and account 3-, 4-, or 5-digit masks are auto-detected from each filename or header, keeping identical tickers across different accounts cleanly separated. Uploading a fresh CSV baseline automatically updates the sync cutoff date so past paychecks are never double-counted, and switching an account to **Via API** disables manual payroll estimation so live brokerage sync always supersedes estimates.
- **Live Stock Prices, WebSocket Streaming & S&P 500 Proxy:** Add `FINNHUB_API_KEY` (free tier at finnhub.io) to `.env` for real-time quotes and Today's Change (`$` / `%`). A server-side Finnhub WebSocket streams live market-hours trades continuously (up to 50 symbols, keeping your API key off the browser, with a green **● Live** badge and 60-second fallback polling when markets are closed). For any unpriced holding at any brokerage (such as a workplace 401(k) CIT fund with no public ticker), the app automatically uses the **Current Value** from your uploaded CSV and scales it by S&P 500 (`SPY`) swings since upload (`S&P 500 proxy`). Optionally add `TIINGO_API_KEY` for trailing 12-month dividend history (cached 24 hours per ticker; Yahoo Finance is automatic fallback).
- **Read-Only Key Vault Plaid Sync & Re-Authorization Alerts:** When `PLAID_TOKEN_REFS` is configured (with `KEY_VAULT_URL` pointing to Azure Key Vault in production, or `.env` in Sandbox), click **Sync Plaid** on `/pending` or `/portfolio` to sync bank/card transactions, checking/savings cash balances, and brokerage holdings + sweep cash without the app ever creating Plaid Link Items (`docs/PLAID_TOKEN_RUNBOOK.md`). If an institution returns `ITEM_LOGIN_REQUIRED`, an alert banner surfaces so you can run Link **Update Mode** (`0` extra Trial Items).
- **Agentic Portfolio Assistant:** Use the **Portfolio Assistant** bar on `/portfolio` to rename accounts, update cash balances or reserved flags, remove stale duplicates, edit holdings, or update 401(k)/DRIP settings in plain English. If anything is missing or ambiguous, it asks a clarifying question instead of guessing, and always shows a confirmation card before modifying data.
