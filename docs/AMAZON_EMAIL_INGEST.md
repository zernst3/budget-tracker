# Amazon Store Card by Email (proposal, not built)

Status: proposed 2026-12-09, to be built as its own feature.

## Why

The Amazon Store Card (Synchrony) cannot be linked through Plaid. Plaid's status for both "Amazon.com Store Card" (`ins_110743`) and "Synchrony Bank" (`ins_116589`) showed logins **DOWN at 0% success**: since 2026-09-15 and 2026-11-13 respectively. In Ledger Plaid mode, CSV import and Paste Pending are blocked for the whole Ledger (`require_ledger_csv_mode`, `services/data_source.rs`), so this card would otherwise have no source of transactions after the switch.

Amazon emails the owner for every order and shipment. The owner is moving the Amazon account's email from live.com to Gmail. A Gmail filter forwards those emails to a budget address, and the app turns them into ledger rows waiting in triage.

## Flow

1. **Gmail filter**, after the Amazon account's email has moved to Gmail: from Amazon, with subject matching order, shipment, cancellation or refund emails, forward to the budget address.
   - **One-time setup only.** Gmail sends a single confirmation email with a code to a new forwarding address before it forwards anything. The owner types that code into Gmail's settings once, and forwarding is automatic from then on.
   - The endpoint recognises that one message (from Gmail's forwarding-noreply sender) and shows the code on `/pending`, because nobody reads the budget address's inbox. It is never parsed as an order.
   - After setup, ingest needs no action from the owner apart from triage.
2. **Mailgun inbound route** on `mg.zachary-ernst.dev`, using a hard-to-guess local part (e.g. `amazon-<random>@mg.zachary-ernst.dev`). It POSTs to `https://budget.zachary-ernst.dev/api/ingest/amazon`. This is the same pattern as the itinerary app's `/api/ingest`.
3. **Endpoint checks**, rejecting the mail if any fail:
   - **Mailgun signature:** timestamp + token + HMAC with the webhook signing key, read from Key Vault. The itinerary app's signing key could move to the shared vault.
   - **Sender:** the forwarding sender is the owner's Gmail address (from the forwarded headers), and Mailgun's SPF/DKIM results pass.
   - **Replay:** a reused token or an old timestamp is refused.
4. **Parse** with the existing Amazon-order parser (the assistant's "paste an Amazon order confirmation" path) under the no-fabrication rule. Extract the order number, date, items, total, and **the payment method**.
5. **Create rows for store-card orders only**, on the Amazon Store Card account, waiting in triage:
   - The **order confirmation** creates a **pending (committed)** row.
   - The **shipment email** marks the shipped part as **charged**, because Amazon charges at shipment. A split shipment charges only its own part, and the rest stays pending.
   - Orders paid with a card that Plaid covers (e.g. BofA) are skipped, or they would count twice.
   - The order number is stored so a re-sent email never creates a second row.

## Rules the parser must respect

- **An order is not a charge.** Amazon charges at shipment, can split one order into several charges, and can apply gift-card balance or points. Shipment emails are the closest proxy to the card's real charges. Without a link to Synchrony, amounts and dates won't line up exactly with the statement, and the owner accepts that.
- **Cancellations and refunds** come as separate emails. A cancellation removes the open expected row. A refund adds an inflow, never income (see the budget rule that deposits and held money are never income).
- **Never invent an amount.** If the total or payment method cannot be read, create nothing and flag the email for review.

## Effect on the Plaid switch

- The Ledger can switch to Plaid with this card fed by email. The ingest path must bypass `require_ledger_csv_mode` for accounts that have no Plaid link.
- When Synchrony works on Plaid again, link it (`./scripts/plaid-link.sh synchrony transactions`; the vault entry is still a placeholder) and retire the email rule.
- The Guitar Center card (same Synchrony login) is not covered. It is rarely used.
