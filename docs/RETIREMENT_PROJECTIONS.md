# Retirement projections (item 11, stage 3)

Status: built 2026-12-10 on `feat/item11-stage3-projections`. Stage 3 of
`docs/PORTFOLIO_REVIEW_REDESIGN.md` (§7, "deterministic math in code"). The
Gemini prompt is unchanged; feeding these figures to the review is stage 4.

## Where it lives

| Layer | File |
|---|---|
| Pure math and rules | `crates/budget-domain/src/retirement_projection.rs` (+ `figure`, `math`, `bridge`, `types`, `compute`) |
| Input gathering | `crates/budget-app-services/src/retirement_projection.rs` |
| Latest values read | `AccountSnapshotRepository::latest_day` (one statement in Postgres) |
| Server fn + DTOs | `crates/budget-ui/src/services/retirement_projections.rs` (+ `_format.rs`) |
| Read-only UI | `crates/budget-ui/src/views/retirement_projections.rs`, shown on the Retirement goals card |

## Inputs

- The goals profile. Every field is optional; a blank field is never replaced
  by a default.
- The latest daily account values (`account_value_snapshots`, the most recent
  day). Only labels that are investment accounts (position labels and
  investment-type `accounts`) count. Others, such as a checking account or the
  reserved buffer, are listed as "left out" (`BUDGET-CASH-1`,
  `BUDGET-BUFFER-UNTRACKED-1`). The card shows the day the values were saved
  and which were estimated.
- Average monthly savings: the ledger's trailing average posted income minus
  average spending (stage 2's cash flow). It is only what the ledger sees.
- Today's date in the home time zone.

## Formulas

`r` = annual nominal % ÷ 1200 (monthly compounding at the nominal rate).
`Y` = birth year + retirement age.

| Output | Formula |
|---|---|
| Months to the age | `n = 12·(Y − this year) − (this month − 1)`, at least 0: counted to January of year `Y` |
| Projected balance | `FV = B·(1+r)ⁿ + S·((1+r)ⁿ − 1)/r` (`S·n` when `r = 0`); `S` is added at the end of each month |
| Monthly income | `max(FV, 0) · w / 1200` in year-`Y` dollars; `÷ (1 + i/100)^(Y − base)` in base-year dollars; `× (1 − t/100)` after tax |
| Total income | after-tax withdrawal (before tax if no rate is entered) + counted other income |
| Target balance | `spending ÷ (1 − t/100) × 12 ÷ (w/100)` in base-year dollars (no gross-up without a tax rate), `× (1 + i/100)^(Y − base)` in year-`Y` dollars |
| Gap | `target − FV` (positive means short) |
| Monthly saving needed | `(target − B·(1+r)ⁿ) / a`, with `a = ((1+r)ⁿ − 1)/r`, floored at 0; extra beyond today = `max(gap, 0) / a` |
| Years to target | the first month `m` ≤ 720 with `B·(1+r)^m + S·a(m) ≥ target_base · (1 + i/100)^(year(m) − base)` |
| Market drop | the income formulas applied to `0.8·FV` and `0.7·FV` |
| Bridge | each account `value·(1+r)ⁿ`, classified by its profile; `FV − Σ` grown = "new savings, account unknown" |

Scenarios: low and high are the owner's two return ends; mid is their
midpoint. A scenario whose end is blank is "not enough data".

Variable withdrawal never depletes the balance: each month multiplies it by
`(1 + r)(1 − w/1200)`, and that factor is positive for every withdrawal rate
(0–100%) and return (−50% and up) the form accepts. A test checks this.

## Missing inputs

Every figure is `Value`, `NotEnoughData { missing }` (naming every missing
input it needs, merged across inputs) or `Undefined` (0% withdrawal rate,
100% tax, no months left, or a number too large for `Decimal`). The card shows
"—" with the reason as a tooltip, plus one list of every missing input. The
only constants are the ones the owner asked for: the 20% and 30% drops and the
60-year horizon.

## Bridge rules

- Taxable: reachable at any age.
- Roth 401(k) or IRA: "partly" (contributions yes, earnings generally not; the
  split is unknown, so no number is put on it).
- Traditional 401(k): reachable when marked rule-of-55 eligible and the age is
  55 or more; otherwise by the access age entered.
- Traditional IRA, HSA, other: by the access age entered.
- No account record, no profile, no kind, or a needed access age missing:
  "unknown access", never assumed.

## Decisions to review

These are calls made while building. Each is labelled on the card and can be
changed in one place.

1. **Retirement date.** The birth month is not entered, so an age is counted to
   January of the year the owner turns it. This is the earliest reading of the
   age, so it gives the fewest months of growth.
2. **Other income and the target.** Following the stage-3 brief, the target
   balance does not subtract counted Social Security, pension or partner
   income. Counted other income is added to the income figures, read as
   base-year dollars, and not taxed. Netting it out of the target is a
   one-line change if wanted.
3. **No tax rate.** Without a tax rate, targets are not grossed up and the
   total is before tax. The card says "before tax", and the after-tax column
   shows what it needs.
4. **Roth 401(k) under the rule of 55** is still shown as "partly". The tax
   rules behind the access labels (59½, rule of 55, Roth contributions) come
   from outside the project and should be confirmed by a person
   (`ORCH-TRAINING-CUTOFF-1`).
5. **Stale values.** The balance is the latest saved day, whatever its age. The
   card shows the date. The app saves values when the portfolio page is
   opened.
6. **A negative projected balance** (from negative savings) pays no income
   rather than a negative income.
