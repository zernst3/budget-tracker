# Amazon Store Card by Email (proposal, not built)

Status: proposed 2026-12-09, to be built as its own feature.

## Why

The Amazon Store Card (Synchrony) cannot be linked through Plaid. Plaid's status for both "Amazon.com Store Card" (`ins_110743`) and "Synchrony Bank" (`ins_116589`) showed logins **DOWN at 0% success**: since 2026-09-15 and 2026-11-13 respectively. In Ledger Plaid mode, CSV import and Paste Pending are blocked for the whole Ledger (`require_ledger_csv_mode`, `services/data_source.rs`), so this card would otherwise have no source of transactions after the switch.

Every Amazon order sends a confirmation email to the owner's live.com address. An Outlook rule forwards those emails to a budget address, and the app turns each one into an expected charge waiting in triage.

## Flow

1. **Outlook.com rule:** sender is Amazon and the subject is an order or refund confirmation, then forward to the budget address. Check once that Outlook.com allows automatic forwarding to an outside address for this account.
2. **Mailgun inbound route** on `mg.zachary-ernst.dev`, using a hard-to-guess local part (e.g. `amazon-<random>@mg.zachary-ernst.dev`). It POSTs to `https://budget.zachary-ernst.dev/api/ingest/amazon`. This is the same pattern as the itinerary app's `/api/ingest`.
3. **Endpoint checks**, rejecting the mail if any fail:
   - **Mailgun signature:** timestamp + token + HMAC with the webhook signing key, read from Key Vault. The itinerary app's signing key could move to the shared vault.
   - **Sender:** the forwarding sender is the owner's Live address (from the forwarded headers), and Mailgun's SPF/DKIM results pass.
   - **Replay:** a reused token or an old timestamp is refused.
4. **Parse** with the existing Amazon-order parser (the assistant's "paste an Amazon order confirmation" path) under the no-fabrication rule. Extract the order number, date, items, total, and **the payment method**.
5. **Create rows for store-card orders only**, as `Expected` charges on the Amazon Store Card account, waiting in triage:
   - Orders paid with a card that Plaid covers (e.g. BofA) are skipped, or they would count twice.
   - The order number is stored so a re-sent email never creates a second row.

## Rules the parser must respect

- **An order is not a charge.** Amazon charges at shipment, can split one order into several charges, and can apply gift-card balance or points. Rows are expected charges that the owner confirms in triage, not posted spending.
- **Cancellations and refunds** come as separate emails. A cancellation removes the open expected row. A refund adds an inflow, never income (see the budget rule that deposits and held money are never income).
- **Never invent an amount.** If the total or payment method cannot be read, create nothing and flag the email for review.

## Effect on the Plaid switch

- The Ledger can switch to Plaid with this card fed by email. The ingest path must bypass `require_ledger_csv_mode` for accounts that have no Plaid link.
- When Synchrony works on Plaid again, link it (`./scripts/plaid-link.sh synchrony transactions`; the vault entry is still a placeholder) and retire the email rule.
- The Guitar Center card (same Synchrony login) is not covered. It is rarely used.
