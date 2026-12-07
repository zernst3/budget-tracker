# GEMINI.md — Standing Development Practices (`budget-tracker`)

Always read `AGENTS.md` and `CONVENTIONS.md` alongside this file before editing code.
Mechanical enforcement beats convention: run `./scripts/gate.sh` before every merge.

## 1. Machine Protection (Second Priority to Business Work)
- This machine runs business workloads in parallel. Keep CPU, memory, and disk usage gentle.
- Cap Cargo parallelism to `CARGO_BUILD_JOBS=2`.
- Run **one** build or test suite at a time. Never run browser tests while Cargo is compiling.
- Keep `target/` clean when disk space runs low.

## 2. Token Efficiency
- Keep test output quiet: `CARGO_BUILD_JOBS=2 cargo test -q 2>&1 | tail -40` (summary and failures only).
- Search first, then read only the lines needed. Never read a file >1,000 lines in full.
- Match model tier to the task: lightweight models for mechanical edits/lookups/test runs; top-tier models for design, security, tricky state, and review.
- Keep reviews sharp and independent (`ORCH-REVIEWER-SPLIT-1`): a separate reviewer evaluates the diff against `AGENTS.md` and `CONVENTIONS.md`.
- Start fresh with a short handoff note before context bloats past ~40%.

## 3. Testing
- **Prove the bug exists first (`PROC-REGRESSION-TEST-1`):** Every bug fix starts with a regression test proven to FAIL on the old code and PASS on the new.
- Never skip, ignore, or weaken a failing test to get green.
- Run the full mechanical gate (`./scripts/gate.sh`) before every merge.
- Verify runtime behavior fixes at runtime (`ORCH-VERIFY-RUNTIME-1`), not only by static code inspection.

## 4. UI
- Every UI bug fix gets a regression test exercising the real action/state path.
- Give each test fake distinct, realistic data.
- Check responsive layouts at `1440px`, `768px`, and `375px` wide (no horizontal scroll, no clipped text, clean button wrapping).
- One table per panel; clear buttons and plain language over fine print; external links open in a new tab.

## 5. Git & Process
- Ship each feature whole on its own branch (verify base branch before starting).
- **Always update documentation in the same branch as code:** Update both `docs/USER_GUIDE.md` (user-facing behavior & workflows) and `docs/TECHNICAL_GUIDE.md` (schema, invariants, services, CLI) for every single feature or behavior change. Because the in-app Budget Assistant embeds both guides at compile time, keeping them current automatically keeps the assistant accurate.
- Commit early on the branch. Stage files **by name** (never `git add -A`). Never use `git reset --hard` on main.
- Cite rule IDs from `CONVENTIONS.md` / `AGENTS.md` in commit bodies (`PROC-CITE-CONVENTION-ID-1`).
