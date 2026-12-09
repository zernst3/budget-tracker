# Switching from CSV to Plaid: Runbook

This is the day-of procedure for moving the Ledger (`/pending`, `/budget`) and the Portfolio (`/portfolio`) from CSV uploads to Plaid. It assumes your production access tokens already exist. Getting them, and protecting your 10 Trial Items, is covered in [`PLAID_TOKEN_RUNBOOK.md`](PLAID_TOKEN_RUNBOOK.md). The design behind each step is in [`PLAID_SYNC_DESIGN.md`](PLAID_SYNC_DESIGN.md) §2.7, §2.9 and §2.10.

## What the app guarantees at the switch

| Situation | What happens | Where |
| :--- | :--- | :--- |
| A charge already in the ledger from a CSV, dated **before** the switch day | Plaid's copy is skipped. Counted once (the CSV row). | §2.7 cutover guard |
| A charge still **pending** from a CSV or Paste Pending when you switch | The first sync that sees its Plaid transaction (pending or posted) takes the row over: same row, your category and comment kept, now owned by Plaid. Counted once. This works even when Plaid dates it before the switch day. If the amount changed (a tip), every merchant word must match; otherwise the row stays listed for you. | §2.10 |
| A **posted** CSV row dated **on** the switch day (you imported a CSV the same morning) | Taken over by Plaid's posted charge only if the amount is exact, the date is within a day, and the merchant words overlap. A cash row you typed with the same amount is never merged. | §2.10 |
| A Plaid **pending** charge that later posts | The posted charge takes over the pending row, keeping your decisions. | §2.3 |
| A Plaid **pending** charge that disappears (hold dropped, never posted) | Plaid reports it removed; the row is deleted. If its month had already rolled over, a carryover correction gives the amount back to the next month. | §2.3, §2.4 |
| A pre-switch pending charge Plaid **never** shows (hold cancelled before the switch, or a card not on Plaid) | It stays listed under **Pending charges from before the switch to Plaid** on `/pending`. You remove it; removal posts the carryover correction if needed. | §2.10 |

### Known gap: late-posting charges dated before the switch

Plaid charges dated before the switch day are skipped unless they take over a pending row. So a charge that was **neither** in your last CSV **nor** entered with Paste Pending, and that Plaid dates before the switch day, is not imported by either source. Steps 2 and 3 below exist to close this gap: import the CSV on the switch day itself, and paste every charge still pending.

## Before the switch day

- [ ] **Tokens exist** for every login whose transactions you budget, and are stored in Azure Key Vault under `plaid-access-<slug>` ([`PLAID_TOKEN_RUNBOOK.md`](PLAID_TOKEN_RUNBOOK.md) Phase 2).
- [ ] **Every card and bank account you budget is linked.** In Plaid mode, CSV import and Paste Pending are blocked for the Ledger, so an account with no Plaid link has **no** source of transactions after the switch.
- [ ] `az login` works in the terminal you start the server from (the local server reads Key Vault with your Azure CLI sign-in).
- [ ] The server runs the build that contains the switch code (this branch or later), and you restarted it after installing.

## Switch day

Do steps 1 to 6 in one sitting, on one calendar day (the switch day is stamped in New York time).

### 1. Back up the database

```bash
./scripts/backup.sh
```

Confirm a new `budget-tracker-<timestamp>.dump` file is in `BACKUP_DIR`. This is your rollback point.

### 2. Last CSV import, the same day

Export each bank's CSV **today** and import it on `/pending` in **CSV / Local** mode, as usual. Anything already posted is now in the ledger and is safe: Plaid skips its own copy if it is dated before today, and takes it over if it is dated today.

### 3. Paste every charge still pending

For each card and bank account, copy the bank's list of **pending** charges into **Paste Pending** on `/pending`. These are the charges a CSV does not include yet. Triage them if you like; your categories carry over to Plaid.

Then write down how many open pending charges `/pending` shows. You compare against it in step 6.

### 4. Change `.env` and restart the server

In `.env` (never commit it):

```bash
# remove the line PLAID_MODE=mock entirely (mock swaps in fake bank data)
PLAID_ENV=production
PLAID_CLIENT_ID=<your client id>
PLAID_SECRET=<your PRODUCTION secret>
KEY_VAULT_URL=https://<your-vault-name>.vault.azure.net/
PLAID_TOKEN_REFS=<slug>:<product>:<secret-name>,...
```

`PLAID_TOKEN_REFS` lists one entry per token and product, for example `bofa:transactions:plaid-access-bofa,schwab:investments:plaid-access-schwab`. A login that has both bank and brokerage accounts is listed twice with the same secret name. Production refuses to run without `KEY_VAULT_URL`: Sync Plaid reports that it is not configured.

Restart the server.

### 5. Flip the toggles and run the first sync

1. On `/pending`, set **Data Source** to **Plaid**. This stamps today as the Ledger's switch day.
2. On `/portfolio`, set **Investments Data Source** to **Plaid** (it can wait for another day; it is independent of the Ledger).
3. Click **Sync Plaid** on `/pending`.

The sync message reports, among other counts, how many charges entered before the switch were matched to their Plaid transactions.

### 6. Check the result

- [ ] **No duplicate accounts.** On `/portfolio` and on the `/pending` account labels, every account appears once, under the label your CSVs used (for example `Bank of America ••••9428`). A label ending in Plaid's account name instead of your digits means the account did not match; see "How the first sync lands on your existing accounts" in [`PLAID_TOKEN_RUNBOOK.md`](PLAID_TOKEN_RUNBOOK.md). Fixing it costs no Item.
- [ ] **Pre-switch pending charges.** The step 3 count equals the number matched (sync message) plus the number still listed under **Pending charges from before the switch to Plaid**.
- [ ] **No double counting.** On `/budget`, scan today and the past week for pairs of rows with the same amount and merchant. There should be none.
- [ ] **Balances.** Each checking account's cash balance on `/portfolio` agrees with the bank's website.

If any check fails, stop and go to **Rollback**, or ask Claude with the labels or rows involved.

## The following two weeks

- Run **Sync Plaid** (or just open `/pending`) daily. Each sync can close more of the pre-switch pending charges as the bank posts them.
- A pre-switch pending charge can be matched to a Plaid charge dated up to 14 days after it. One still listed more than 14 days after its date will not be matched. It most likely never posted (a cancelled hold, or a card not on Plaid): click **Remove**. If you are unsure, check the bank's website before removing it.
- Plaid's own pending charges need nothing from you: they post or disappear on their own.

## Rollback

- **Light:** set **Data Source** on `/pending` back to **CSV / Local**. Every Plaid row and the sync position are kept; CSV import and Paste Pending work again. A later switch to Plaid stamps a new switch day. Do not import a CSV covering days Plaid already synced: CSV rows are de-duplicated against earlier CSV rows only, not against Plaid rows, so those days would count twice.
- **Full:** stop the server and restore the step 1 dump with `pg_restore --clean` into the database. Everything after the backup is lost, including triage done since.
- `.env`: put `PLAID_MODE=mock` back (or remove the production values) to stop the server from calling Plaid.
