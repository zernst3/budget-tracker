# Amazon Store Card by Email

Status: built 2026-12-09 (branch `feat/amazon-email-ingest`), checked against four real Amazon emails (order, shipment, delivery, refund to the Amazon balance). 2026-12-14: the email is now saved first and read in the background (steps 3-6), after a slow AI read made Mailgun give up and lose an order email.

## Why

The Amazon Store Card (Synchrony) cannot be linked through Plaid. Plaid's status for both "Amazon.com Store Card" (`ins_110743`) and "Synchrony Bank" (`ins_116589`) showed logins **DOWN at 0% success**: since 2026-09-15 and 2026-11-13 respectively. In Ledger Plaid mode, CSV import and Paste Pending are blocked for the whole Ledger, so this card would otherwise have no source of transactions after the switch.

Amazon emails the owner for every order and shipment. The owner moves the Amazon account's email to Gmail; a Gmail filter forwards those emails to a Mailgun address; the app turns each one into a ledger row waiting in triage. Apart from triage, the owner does nothing.

## Decisions (owner, 2026-12-09)

- **Every order is on the store card.** Payment method is not read.
- **Nothing is categorized automatically.** New rows have no category and wait in the `/pending` triage inbox like every Plaid row. The inbox already lists Pending and Settled rows with no category, transfer or income kind, so no new "triaged" flag is needed.
- **One order is one row.** Amazon's emails show the order total, not item prices; the total is the row.
- **An order is spent when it is placed** (counted in Committed and Actual at once), as the owner already budgets it. Shipment and delivery emails cannot be used: in real samples, one shipment email showed one order number, linked its tracking to a second order, and showed a total matching neither; the delivery email linked to a third.
- **Cancellations and refunds are separate inflows**, never matched back to an order. Ingest never marks one income; the owner decides at triage how each counts.

## Flow

1. **Gmail filter**: from `amazon.com`, forward to the Mailgun address. Forwarding only order ("Ordered …"), cancellation and refund emails keeps the record small; shipment and delivery emails are harmless if they arrive.
   - Gmail sends one confirmation email with a code before it forwards anything. The app recognises it (sender `forwarding-noreply@google.com`, no AI) and shows the code on `/pending` under "Amazon emails to review". The owner types the code into Gmail once.
2. **Mailgun inbound route** on `mg.zachary-ernst.dev`, at a hard-to-guess address (`amazon-<random>@mg.zachary-ernst.dev`), forwarding to `https://budget.zachary-ernst.dev/api/ingest/amazon`.
3. **Request path** (`crates/budget-ui/src/amazon_ingest/mod.rs`, `crates/budget-infrastructure/src/inbound/`). Only fast checks, in order, and **no AI call**:
   - Mailgun's signature: HMAC-SHA256 of timestamp + token under the HTTP webhook signing key (vault secret `mailgun-webhook-signing-key`). Failure: `406`.
   - Signed at most 24 hours ago. Failure: `406`.
   - A `Message-Id` already recorded, in any status: `200`, nothing changes (Mailgun retried a delivery).
   - A Mailgun token already used: `406` (replay).
   - The owner's Gmail forwarded it (envelope sender `owner+caf_=…@gmail.com`, or Gmail's `X-Forwarded-For`) and `From` is at `amazon.com`; or it is Gmail's forwarding confirmation. Otherwise `406`.
   - No `dmarc=fail` in the authentication headers. Otherwise `406`.

   Then the request **saves the email** as an `inbound_emails` row with status `received` (subject, sender, bare `From`, the readable text cut to 256 KiB, the email's own date, `Message-Id`, Mailgun token) and answers `200`. If the database is unavailable it answers `503`, so Mailgun retries. A unique violation on the insert means the same email arrived twice at once: the other delivery saved it, so this one also answers `200`.
4. **Worker** (`crates/budget-ui/src/amazon_ingest/worker.rs`): a detached `tokio::spawn` task per saved email, not tied to the request, so Mailgun hanging up cannot cancel it. It
   - **claims** the row with one atomic `UPDATE` (`received`, or `reading` with an expired claim, becomes `reading` for 5 minutes, `attempts + 1`); no row back means another worker has it, and it stops;
   - **reads** the text (`crates/budget-infrastructure/src/advisor/amazon_email.rs`): Gemini, under the no-fabrication rule, says what kind of email it is and copies its order number and amount. Then every field is checked against the email: the order number must appear in it, in Amazon's `123-1234567-1234567` shape, and the amount must be written in it (`$12.34`, `$1,234.56`, `48.20 USD` / `USD 48.20` as Amazon writes in plain-text emails, or split cents `$12 34` / `$12\n34` when HTML separates `<sup>` cents). A field that fails makes the email a review item instead of a row (saving any positive dollar figure the reader proposed in `suggested_amount` so `/pending` can pre-fill the box). The date is the email's own `Date` header (home time zone), never read by the AI. With `AI_MODE=mock` an offline reader (subject keywords, first "Order Total" / "Grand Total" figure) stands in, with the same checks;
   - **applies** the ledger change (step 5), then **finishes** the row: `status = done`, `kind`, `outcome`, and the email text cleared in the same statement.

   A transient failure (Gemini 503, timeout, network, a database blip) releases the claim back to `received` with a `next_attempt_at` and the task sleeps until then, in memory: 1, 2, 5, 10, 30 minutes, then hourly. **6 hours after the email was received**, a read, a ledger save or a finish that still fails becomes a review item on `/pending` that names the error ("could not be read / saved / recorded after hours of retries"), so nothing is lost and nothing retries forever (a permanent error would otherwise wake the database every hour). If even that review item cannot be written, the task stops and logs an error; the next startup sweep tries the row once more.
   - **Startup sweep**: one query at boot lists rows still `received`, or `reading` with an expired claim (a redeploy killed their task), and schedules each. There is no timer and no polling: with nothing pending the app makes no database query for this feature, so Neon can sleep.
   - Prod runs one replica, but the atomic claim makes more safe: two workers (or the worker and the sweep) cannot both read one row.
5. **Apply** (`crates/budget-app-services/src/amazon_email.rs`), each row keyed in `plaid_transaction_id` so a re-sent email never makes a second row:

   | Email | Ledger change | Key |
   |---|---|---|
   | Order confirmation | new **Settled** row, −Grand Total, "Amazon order N" (Committed and Actual) | `amazon:N` |
   | Shipped / out for delivery / delivered | nothing (recorded as ignored) | none |
   | Cancellation with an amount | new **Settled** inflow (+amount) | `amazon:inflow:<Message-Id>` |
   | Refund to the card, with an amount | new **Settled** inflow (+Total refund) | `amazon:inflow:<Message-Id>` |
   | Refund to the Amazon account balance | nothing (recorded as ignored): the balance works like a gift card, and balance spent later is not in a Grand Total | none |

   **Not read yet** (an email saved while the AI is busy or retrying): `/pending`, in the same "Amazon emails to review" area, shows one read-only line so an arrived email is never invisible: `1 Amazon email received, waiting to be read: "<subject>"`, or `N Amazon emails received, waiting to be read` when several wait. An email that failed an attempt adds `(retrying, next try ~HH:MM ET)` (the soonest, from `next_attempt_at`; `(retrying)` alone while a retry is running). The first read in progress is not called a retry. The line has no buttons and disappears when the email is done.

   Everything else becomes a **review item**: an order with no readable total, a cancellation or refund with no amount, an email for a closed or future month, or any email the AI could not read within 6 hours of being received. Each says why, on `/pending`, until confirmed or dismissed.

   **Confirming an order review item on `/pending`**: order-like review items show a dollar input (pre-filled from `suggested_amount` when the reader saw a positive figure, or empty when none was saved) and a **Confirm** button next to **Dismiss**. Non-order items (forwarding confirmations, refunds, cancellations, marketing or "review your purchase" emails) show **Dismiss** only. Clicking **Confirm** (`confirm_amazon_email_review`) creates the Settled charge through the exact same `plan_confirmed_order` path as automatic orders (`amazon:<order>` when an order number is present, or `amazon:msg:<Message-Id>` when none is present) and marks the review item done (`applied` / `already_applied`), so confirming twice or alongside a later automatic order never creates two charges.

   Duplicates: the same email again (Mailgun's retries) is one row (unique `(user_id, message_id)`); two deliveries at once, one wins the insert; the same order in two different emails is one charge (the unique `amazon:<order number>` key); and a crash after the ledger row is written but before the row is marked done is repaired on re-run, because `apply` finds the row by its key and records `already_applied`, never a second charge.
6. **Record**: every accepted email has a row in `inbound_emails` (migrations `m0020`, `m0027`, `m0028`): `status` (`received`, `reading`, `done`), and once done its kind, outcome (`applied`, `already_applied`, `ignored`, `needs_review`), order number, optional `suggested_amount` (`NUMERIC(18, 2)` for order-like review items), the transaction it touched, and the reason. The email text is kept only while the row is not done; the database refuses a done row that still holds it.

   The "not read yet" line comes from one light query (`InboundEmailRepository::list_unread`, served by `ix_inbound_emails_unfinished`) that returns only id, subject, status, attempts and `next_attempt_at` for rows not done; `email_text` and `from_address` are never selected and never sent to the browser. It runs when `/pending` loads (and when the page refreshes after an action), never on a timer, so the database can still sleep.

Email rows (`amazon:` keys) are never taken over by a Plaid transaction: `is_pre_plaid_pending` and `is_pre_plaid_charge` exclude them, so they stay the card's only source.

## Configuration

- `AMAZON_EMAIL_FORWARDER`: the owner's Gmail address. Unset: the route answers 404 and nothing is mounted.
- `AMAZON_EMAIL_ACCOUNT_ID` (optional): the ledger account id of the Amazon Store Card; rows land on it.
- `mailgun-webhook-signing-key`: in the vault named by `MAILGUN_KEY_VAULT_URL` (else `KEY_VAULT_URL`). Mailgun → Settings → API security → HTTP webhook signing key.
- The AI reader follows `AI_MODE`, like the rest of the app. If the AI is not configured, the route is not mounted.
- **Mailgun retries.** Mailgun waits at most 10 seconds for an answer, then retries for 8 hours. The route now answers as soon as the email is saved, so a slow or failing AI no longer causes a Mailgun retry: only a database that is down at that moment (`503`) does, and a retried delivery of a saved email gets `200` and changes nothing. Production runs exactly one replica (min 1, max 1).
- A rollback to a version before `m0027` while a `received` row exists answers `503` for that one email (the old code cannot read a row that has no kind yet); Mailgun retries it after the redeploy.

## Open

- **No cancellation or card-refund sample yet.** The first one should be checked on `/pending`: a review item there means a layout the reader missed.
- **Rewards points and Amazon balance** are subtracted before the Grand Total (the owner confirmed this on a real order), so the row is only what the card pays.
- **A cancellation and a refund for the same money** arrive as two emails and become two inflows. Delete one at triage.
- When Synchrony works on Plaid again, link it (`./scripts/plaid-link.sh synchrony transactions`) and retire the Gmail filter.
- The Guitar Center card (same Synchrony login) is not covered. It is rarely used.
