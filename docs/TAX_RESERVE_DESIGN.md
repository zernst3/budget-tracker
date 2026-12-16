# Tax Reserve & Self-Employment Payout Design (Parked)

Status: **parked** (2026-12-14). The core workflow already works today using **Split + Held money** (`m0018`); the enhancements below are parked until self-employment payouts or tax-season settlement make them worth building.

## 1. Goal & Mental Model

Self-employment / business payouts (e.g. Stripe payouts) arrive as a single gross deposit with no taxes withheld. To avoid accidentally spending money owed to the IRS/state/city:

- **Withhold by estimate at receipt (default ~40%):** The cash stays in your bank account (or is transferred to a dedicated savings account), but the reserved portion is excluded from monthly spendable income using the same **Held money** mechanic used for a sublet security deposit.
- **Reconcile at tax payment / filing time:**
  - **Owed more than reserved (under-withheld):** The reserved amount zeroes out the held balance (`$0` budget impact); only the **extra** owed counts as a normal line-item expense in that month.
  - **Owed less than reserved (over-withheld):** The tax payment reduces the held balance; the **leftover** reserve becomes extra income in that month.
  - **General tax season (no reserve):** Any tax balance due is a line-item expense (**Pay directly**); any refund is **Count as income**.

## 2. What Already Works Today (No Code Changes Needed)

Illustrative example with a `$1,000.00` payout and a `40%` tax reserve:

1. **Payout arrives (`+$1,000.00`):**
   - On `/pending`, open **Split or hold… → Split into parts**:
     - Part 1 (`+$600.00`): triage as **Count as income** (counts in that month's budget).
     - Part 2 (`+$400.00`): open **Split or hold… → Held money** under a consistent label (e.g. `Tax reserve 2026`).
   - Result: `/portfolio` cash reflects the full `$1,000.00` in the bank, the **Held money** card shows `$400.00` reserved, and `/budget` only counts `$600.00` as spendable income.
   - If you move `$400.00` from checking to a "Tax reserve" savings account, triage both bank legs as **Transfer** (`$0.00` budget impact).
2. **Tax payment goes out (quarterly estimated payment or April filing):**
   - **Exact match (`-$400.00`):** mark as **Held money** under `Tax reserve 2026` → held balance returns to `$0.00`, `$0.00` budget impact.
   - **Under-withheld (`-$450.00` paid against `$400.00` reserve):** split into `-$400.00` (**Held money**, zeroes reserve) + `-$50.00` (**Pay directly** expense in that month).
   - **Over-withheld (`-$320.00` paid against `$400.00` reserve):** mark `-$320.00` as **Held money** → `$80.00` remains in the reserve. (Today, releasing that `$80.00` back into income requires undoing and re-splitting an earlier held row; see Enhancement 1 below.)

## 3. Parked Enhancements (Build When Needed)

### Enhancement 1 — "Release to income" on `/portfolio` Held Money Card
- **Problem:** When actual taxes are lower than the 40% estimate, a positive leftover balance (e.g. `$80.00`) sits in `Tax reserve 2026` with no new bank deposit to triage as income.
- **Proposed UX:** On each positive-balance group in the `/portfolio` **Held money** card, offer a **Release to income…** action (with an amount input defaulting to the remaining held balance, and a confirmation step).
- **Proposed mechanics (`SERVICE-TX-1`):**
  - Inside one unit of work, post two manual settled rows in the current open month (preserving exact bank cash and double-entry auditability without mutating historical bank rows):
    1. `-amount` marked **Held money** under the same `held_label` (`is_transfer = true`, zeroes/reduces the held balance on `/portfolio`).
    2. `+amount` marked **Count as income** (`income_kind = OtherIncome`, description e.g. `Released from Tax reserve 2026`), counting as extra income in the current month.
  - Because the two rows sum to `$0.00` across accounts, total cash and Plaid-synced rows are untouched, historical closed months are never rewritten, and the release is reversible.

### Enhancement 2 — Percentage Split Preset in `/pending` Split Dialog
- **Problem:** Once payouts become frequent, manually calculating 60% / 40% and running two triage actions per deposit gets repetitive.
- **Proposed UX:** In the **Split or hold…** dialog for positive inflows, add an optional **"Tax reserve split"** preset (configurable percentage, e.g. `40%`, and a reusable held label such as `Tax reserve 2026`).
- **Proposed mechanics:** Computes exact cent-rounded parts (`reserve = round_to_cents(inflow * pct)`, `spendable = inflow - reserve`, guaranteeing `reserve + spendable == inflow` under `BUDGET-MONEY-1`), creates the split parts in one unit of work, marks the reserve part as **Held money**, and leaves the spendable part ready to confirm as **Count as income** (or confirms both on explicit user submit).

## 4. Invariants to Preserve
- **Exact decimal math (`BUDGET-MONEY-1`):** Splits must always sum to the original bank transaction down to the cent.
- **Held rows stay excluded from budget math (`BUDGET-TRANSFER-EXCLUDE-1`):** Held money carries `is_transfer = true`, so it never distorts monthly spending or income until explicitly released.
- **Plaid safety:** Never mutate Plaid-owned amounts/dates; split/hold/release operates on split children or explicit manual release pairs, compatible with `m0018` and Plaid Ledger mode.
- **Closed-month & carryover integrity (`BUDGET-ROLLOVER-INTEGRITY-1`):** Releases always post in the current open month rather than editing closed months.
