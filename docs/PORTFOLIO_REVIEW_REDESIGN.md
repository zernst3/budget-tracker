# Portfolio Review Redesign (stages 1–4 built)

Status: proposed 2026-12-09, to be built as its own feature after the Plaid switch.

## Why the current review is not useful

`render_prompt` in `crates/budget-infrastructure/src/advisor/gemini.rs` sends Gemini only:

- each position: ticker, account, shares, market value, cost basis, price source;
- each cash balance with a bare `reserved=true/false` flag;
- net worth, total invested, and the reserved buffer total.

It then asks for "concise, actionable recommendations". There are no goals, ages or account types, no definitions of what each bucket is for, no spending or income, and no history. So the model gives generic advice. Two observed failures:

1. **It keeps recommending moving budget money into "cash savings".** It does not know that the cash buffer is the emergency fund, or that the budget's cash-savings line is a sinking fund for a planned purchase.
2. **It misreads the Fidelity 401(k).** Collective-trust funds have no ticker. They are priced through fallback proxy tickers (or not at all), and the prompt does not say which values are estimated.

## Owner's stated goal

Early retirement between ages 50 and 55, netting $8,000–10,000 per month in 2026 dollars.

## Proposal, in order of impact

### 1. Goals profile (new settings, always sent)

- Birth year, target retirement age range (50–55).
- Target net monthly spending in 2026 dollars ($8–10k) and an inflation assumption.
- Other dated goals (house, car) with amount and date.
- Standing rules the review must never contradict.

### 2. Bucket definitions written into the prompt

- **Cash buffer (reserved cash):** the emergency fund and cash cushion. Recommend adding to it only when it is below N months of actual spending, with N computed from the ledger (see 4).
- **Cash-savings budget line:** a sinking fund for a planned purchase. It is not an emergency fund and not investable. Never recommend growing it as a safety measure.

### 3. Account types and access ages

Each account carries a type and the age its money becomes usable:

- taxable brokerage (any age);
- traditional 401(k) (59½; possibly 55 under the rule of 55 if the job ends in or after the year the owner turns 55);
- Roth (contributions vs earnings);
- HSA.

Retiring at 50–55 is mainly a question of what can be reached before 59½, so the review reasons about the bridge years, not one net worth figure.

### 4. Cash flow from the ledger

- Trailing 12-month average spending and income, and the savings rate.
- 401(k) contributions (from the existing payroll estimate, `services/portfolio_payroll.rs`) and the employer match, once the owner enters it.

### 5. Honest 401(k) data

- Label each value "market", "estimated via proxy X" or "unpriced".
- The review lists estimated and unpriced holdings under data gaps instead of reasoning from them.
- Check whether Plaid holdings from Fidelity (after the switch) replace the proxies.

### 6. History

- **Daily snapshots by the app:** each account's value, saved by the app itself. No API cost, and it starts the day it ships.
- **Plaid investment transactions:** these could separate contributions from market growth for roughly the last two years. Before relying on it, confirm with Plaid that the Trial plan includes it and how far back it goes.

### 7. Deterministic math in code; the model interprets

The app computes these, and they are passed as citable figures, extending the existing claim reconciliation (`BUDGET-AI-1`) with new claim subjects:

- target portfolio range: spending, grossed up by an owner-set tax assumption, divided by a withdrawal rate suited to a 40+ year horizon;
- projections under low, middle and high real-return scenarios;
- years to target at the current savings rate;
- gap to target, and the monthly saving needed to close it by 50 and by 55;
- drift of each account type from its target allocation.

### 8. A fixed set of questions instead of "recommendations"

- On track for 50? For 55? By how much?
- The biggest risk.
- The top 3 levers, ranked by effect.
- Data that is missing or estimated.

The model must answer "not enough data" rather than guess. The no-fabrication system instruction already applies. The review runs monthly rather than per click, so it can use Gemini's stronger model.

### 9. Same-day market news (built 2026-12-10, ahead of the rest)

Already in the current review, and an input to the redesigned one:

- Up to 3 Finnhub company headlines per market-priced holding (today and yesterday).
- Up to 12 market-wide headlines from the last 36 hours (the Fed, Congress, oil, conflicts).
- Both go into a `MARKET CONTEXT (not citable)` block. The model explains a move only from those items (`[news:ID]`, `[market:ID]`), and offers market-wide items only as possible causes.
- Holdings that moved 1% or more with no headline get a separate Gemini call grounded with Google Search. Google's terms require its answer to be shown unmodified in its own block, so it is never fed into the review. It needs search-grounding quota on the Gemini project.

In the redesign, the "biggest risk" and "top levers" sections should read the news alongside the goals and the computed projections: news explains today, the goals decide what matters.

## Inputs only the owner can supply

- Tax assumptions in retirement.
- Employer 401(k) match.
- Whether Social Security, a pension or a partner's income count.
- Risk tolerance and target allocation.

## Build status: stages 1–4 (2026-12-10)

Approved 2026-12-10. All four stages are built.

**Stage 1: inputs.**
- `/account` has a "Retirement goals" card: the goals form (all optional) and one profile row per investment account (kind, access age with 59.5 pre-filled, rule of 55, notes).
- Withdrawals are stored as an annual variable-percentage range of the balance (`withdrawal_rate_low_pct` / `_high_pct`); the card shows the monthly share next to it. It is not a fixed-dollar rule.
- Target allocation is free text for now. Giving it a structure is a later decision.
- An investment account the app knows only from its holdings' label, with no `accounts` row, is listed as "no account record". No profile can be saved for it, because a profile's `account_id` is a real foreign key. The investments side of the Plaid sync does not create `accounts` rows today. Fixing that is a follow-up.
- Reconciling a "% of the portfolio" claim now allows ±0.5 percentage points (`PERCENT_TOLERANCE`), replacing the old 1-dp ratio rounding that let 25% "verify" against anything from 15% to 35%.

**Stage 2: history and cash flow.**
- `account_value_snapshots` keeps one value per account label per day (home time zone), with a basis of reported, estimated or partial.
- The snapshot is taken when the portfolio page is priced, with no timer, so the database can sleep when the app is idle. After the first snapshot of the day, later visits only check memory. The write runs in the background and keeps the first value of the day (`ON CONFLICT DO NOTHING`). A day with no visit has no row.
- The ledger's trailing 12-month cash flow is computed in code: average posted income, average spending and the savings rate. Income counts only once it has posted. It is shown on the card, and stage 4 puts it in the prompt.

**Stage 3: projections.** Deterministic projections on the Retirement goals card; see `docs/RETIREMENT_PROJECTIONS.md`.
- Owner decisions on 2026-12-10:
  - A Roth account is "Partly" reachable, even under the rule of 55.
  - Retirement is counted to January of the year the age is reached.
- Projected amounts on the card are rounded (≈, to the nearest $1,000 for balances, targets, gaps and the bridge; $10 for monthly amounts). A line on the card says they are best estimates, not predictions. The owner's inputs and today's balances stay exact.

**Stage 4: the review prompt.**
- **The goals block.** `PortfolioSnapshot.goals` (`Option<ReviewGoals>`, `#[serde(default)]`) carries a short set of figures picked from the stage 3 projection and the ledger cash flow (`budget-domain/src/review_goals.rs`).
  - Figures are rounded the same way as the card: no figure claims more precision than a decades-long estimate has. The owner's words: "these are best estimations at best… mostly concerned with the overall picture".
  - A figure that cannot be computed is listed with its reason, never given a stand-in value.
  - Reviews stored before stage 4 read as `goals: None`. An older build ignores the new field.
- **Citing by id.** The model cites a projection only as `[fig:ID]` and never writes the number.
  - `reconcile` marks a recommendation unverified if a tag names a figure the app did not compute (`BUDGET-AI-1`), and that outcome is persisted with the run.
  - When the review is shown, the server replaces each tag with the app's own rounded value. An unknown id shows "[figure not found]", never a number.
- **The prompt** (`budget-infrastructure/src/advisor/goals_prompt.rs`) states:
  - the variable-percentage withdrawal (not the 4% rule, never a "safe withdrawal rate", never a fixed-dollar amount);
  - the buckets: the reserved buffer is the emergency fund with no owner-set target, so the review must not call it too small or recommend adding to it; the cash-savings line is a sinking fund, never grown as a safety measure; income counts once posted;
  - the figures, what was not computed, each account's access by age, other income, and estimated or left-out accounts.
- **Fixed questions.** "Produce recommendations" is replaced by a fixed set of answers in the existing recommendation shape, so stored runs and the UI are unchanged:
  - "Today's market and your goals" first (owner request, 2026-12-10): one summary paragraph on whether the holdings and the market moved, the likely reasons taken only from cited `[news:ID]`/`[market:ID]` items, and what it means for the goals (`[fig:ID]`); one day's move rarely changes the overall picture;
  - "On track to retire at {age}?", once for each age computed (or "On track to retire?" when none was);
  - "Biggest risk";
  - "Top 3 levers";
  - "Missing or estimated data".
- **Without goals.** If the projection read fails, the review runs without goals, as before stage 4, and the failure is logged.
- **Not done** (later, if wanted):
  - a monthly schedule and a stronger model (model ids are an owner decision, `ORCH-TRAINING-CUTOFF-1`);
  - the 401(k) contribution and employer match (§4);
  - target allocation drift (§7), which needs a structured allocation first.

## Goals switched off; market summary only (2026-12-10)

The owner's decision: the goal questions need more thought on the owner's side,
and the market summary is what helps today. All the goals code stays wired.

- `PORTFOLIO_REVIEW_GOALS` (`on`, `true` or `1`) turns the goals section back
  on. It is off by default, and the review then returns one card,
  "Today's market" (`ReviewKind::MarketSummary`, stored on the snapshot).
- The summary is one opening sentence on the overall picture, then bullets: the
  likely reasons for the market's move, then the holdings that moved notably,
  then any holding with no news. Each reason comes only from a cited
  `[news:ID]` / `[market:ID]` item and is worded as a possible cause. There is
  no advice and there are no claims.
- The page renders lines starting with "- " as a list, and each citation as a
  link to the article, labelled with its source. A citation the review was not
  given stays as plain text, and only http(s) links are linked. The news list
  under the card stays.

## Prices between syncs (2026-12-10)

A sync, by Plaid or by CSV, is the baseline: what is owned, at the price as of
the sync. Between syncs:

- A holding with a market ticker follows its live quote (Finnhub WebSocket,
  key from the environment or Key Vault).
- A holding the market feed cannot price (a 401(k) fund) is shown as its
  price at the last sync, moved with the S&P 500 (`SPY`) since then, and
  marked as an estimate. The next sync resets the baseline.
