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

- **Upload Holdings CSV(s) & Per-Account Separation:** Click **Upload Holdings CSV(s)** on `/portfolio` to select one or multiple brokerage CSVs directly in the browser. Institution name and account 3-, 4-, or 5-digit masks are auto-detected from each filename or header (e.g., `Morgan Stanley ••••4821` or `Fidelity ••••12345`), keeping identical tickers across different accounts and different DRIP settings cleanly separated. Selecting 1 file shows the Propose → Confirm diff preview; selecting multiple files reconciles each account in batch. You can also paste holdings tables or trade confirmation emails.
- **401(k) / Payroll Contribution Estimation:** On any single-holding portfolio account (such as a 401(k)), check **Auto 401(k) / payroll contribution** and enter your per-paycheck dollar amount. Whenever a payroll paycheck (`Budgeted Income`) is triaged — or when you click **Sync Paychecks to 401(k)** — the app automatically divides that dollar amount by the holding's current share price and reinvests the shares into that holding. Uploading a fresh CSV baseline automatically updates the sync cutoff date so past paychecks are never double-counted, and once a brokerage API (SnapTrade) links the account, live API data automatically supersedes manual uploads and disables estimation.
- **Cash Balances & Available Cash:** Enter your checking/savings account balances and flag emergency/buffer accounts as **Reserved**. The panel displays **Total Cash**, **Reserved Buffer**, and **Available Cash (`Total − Reserved`)**. Cash balances are strictly for net-worth and liquidity display and never enter monthly budget math.
