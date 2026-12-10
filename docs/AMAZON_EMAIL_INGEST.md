# Amazon Store Card by Email

Status: built 2026-12-09 (branch `feat/amazon-email-ingest`), checked against four real Amazon emails (order, shipment, delivery, refund to the Amazon balance).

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
3. **Endpoint checks** (`crates/budget-ui/src/amazon_ingest.rs`, `crates/budget-infrastructure/src/inbound/`), in order:
   - Mailgun's signature: HMAC-SHA256 of timestamp + token under the HTTP webhook signing key (vault secret `mailgun-webhook-signing-key`). Failure: `406`.
   - Signed at most 24 hours ago. Failure: `406`.
   - A `Message-Id` already recorded: `200`, nothing changes (Mailgun retried a delivery).
   - A Mailgun token already used: `406` (replay).
   - The owner's Gmail forwarded it (envelope sender `owner+caf_=…@gmail.com`, or Gmail's `X-Forwarded-For`) and `From` is at `amazon.com`; or it is Gmail's forwarding confirmation. Otherwise `406`.
   - No `dmarc=fail` in the authentication headers. Otherwise `406`.
4. **Read** (`crates/budget-infrastructure/src/advisor/amazon_email.rs`): Gemini, under the no-fabrication rule, says what kind of email it is and copies its order number and amount. Then every field is checked against the email: the order number must appear in it, in Amazon's `123-1234567-1234567` shape, and the amount must be written in it exactly. A field that fails makes the email a review item instead of a row. The date is the email's own `Date` header (home time zone), never read by the AI. With `AI_MODE=mock` an offline reader (subject keywords, first "Order Total" figure) stands in, with the same checks.
5. **Apply** (`crates/budget-app-services/src/amazon_email.rs`), each row keyed in `plaid_transaction_id` so a re-sent email never makes a second row:

   | Email | Ledger change | Key |
   |---|---|---|
   | Order confirmation | new **Settled** row, −Grand Total, "Amazon order N" (Committed and Actual) | `amazon:N` |
   | Shipped / out for delivery / delivered | nothing (recorded as ignored) | none |
   | Cancellation with an amount | new **Settled** inflow (+amount) | `amazon:inflow:<Message-Id>` |
   | Refund to the card, with an amount | new **Settled** inflow (+Total refund) | `amazon:inflow:<Message-Id>` |
   | Refund to the Amazon account balance | nothing (recorded as ignored): the balance works like a gift card, and balance spent later is not in a Grand Total | none |

   Everything else becomes a **review item**: an order with no readable total, a cancellation or refund with no amount, an email for a closed or future month, or any email the AI could not read after about 6 hours of Mailgun retries. Each says why, on `/pending`, until dismissed.

6. **Record**: every accepted email gets a row in `inbound_emails` (migration `m0020`): kind, outcome (`applied`, `already_applied`, `ignored`, `needs_review`), order number, the transaction it touched, and the reason.

Email rows (`amazon:` keys) are never taken over by a Plaid transaction: `is_pre_plaid_pending` and `is_pre_plaid_charge` exclude them, so they stay the card's only source.

## Configuration

- `AMAZON_EMAIL_FORWARDER`: the owner's Gmail address. Unset: the route answers 404 and nothing is mounted.
- `AMAZON_EMAIL_ACCOUNT_ID` (optional): the ledger account id of the Amazon Store Card; rows land on it.
- `mailgun-webhook-signing-key`: in the vault named by `MAILGUN_KEY_VAULT_URL` (else `KEY_VAULT_URL`). Mailgun → Settings → API security → HTTP webhook signing key.
- The AI reader follows `AI_MODE`, like the rest of the app. If the AI is not configured, the route is not mounted.
- The app scales to zero; Mailgun waits about 10 seconds and then retries for 8 hours, so a cold start costs one retry, never an email.

## Open

- **No cancellation or card-refund sample yet.** The first one should be checked on `/pending`: a review item there means a layout the reader missed.
- **Rewards points and Amazon balance** are subtracted before the Grand Total (the owner confirmed this on a real order), so the row is only what the card pays.
- **A cancellation and a refund for the same money** arrive as two emails and become two inflows. Delete one at triage.
- When Synchrony works on Plaid again, link it (`./scripts/plaid-link.sh synchrony transactions`) and retire the Gmail filter.
- The Guitar Center card (same Synchrony login) is not covered. It is rarely used.
