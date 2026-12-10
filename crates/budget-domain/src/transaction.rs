//! The [`Transaction`] aggregate — the central record type (`SPEC §5`).
//!
//! Covers regular expenses/income (Plaid or manual), the system-generated
//! rollover line item (`is_rollover = true`, `BUDGET-ROLLOVER-INTEGRITY-1`),
//! expected-expense placeholders (`status = Expected`, `SPEC §4.10`), income
//! flows (`income_kind` set, `SPEC §4.8`), and internal transfers
//! (`is_transfer = true`, `BUDGET-TRANSFER-EXCLUDE-1`, `SPEC §4.11`).
//!
//! [`Transaction::amount`] is signed: **negative = expense, positive = inflow**
//! (the internal convention). Plaid amounts are flipped once at the mapper
//! boundary (`BUDGET-PLAID-SIGN-1`); no domain code re-interprets Plaid sign.
//! Amount uses [`Money`] (`BUDGET-MONEY-1`).
//!
//! Whether a transaction counts toward budget math is decided by
//! [`crate::predicates::counts_in_budget`] keyed on [`Transaction::status`]
//! (`BUDGET-STATUS-DRIVES-INCLUSION-1`) and [`Transaction::is_transfer`]
//! (`BUDGET-TRANSFER-EXCLUDE-1`) — never by inline status/flag checks scattered
//! through the codebase. The predicate
//! [`crate::predicates::counts_in_month_expense_remaining`] is the single place
//! both exclusion rules are composed.

use chrono::{DateTime, NaiveDate, Utc};

use crate::enums::{IncomeKind, TransactionSource, TransactionStatus};
use crate::ids::{AccountId, CategoryId, MonthId, TransactionId, UserId};
use crate::money::Money;
use crate::predicates::counts_in_budget;

/// A transaction record.
///
/// `is_rollover`, `is_fund_draw`, `is_carryover_correction` and `is_transfer`
/// are independent flags, each mirroring its own column, not a state machine,
/// so the `struct_excessive_bools` lint is allowed here.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    /// Stable identity.
    pub id: TransactionId,
    /// Owning user.
    pub user_id: UserId,
    /// The month this transaction belongs to (always non-null; expected expenses
    /// targeting a future month eager-create that month, `SPEC §4.10`).
    pub month_id: MonthId,
    /// Assigned category; `None` = uncategorized (freshly pulled, awaiting assignment).
    pub category_id: Option<CategoryId>,
    /// Linked account; `None` for a manual entry without an account.
    pub account_id: Option<AccountId>,
    /// Actual purchase / post date.
    pub date: NaiveDate,
    /// Signed amount: negative = expense, positive = inflow (`BUDGET-PLAID-SIGN-1`).
    pub amount: Money,
    /// Description / payee. Free-form, no validation.
    pub description: String,
    /// Whether this came from Plaid or was entered manually.
    pub source: TransactionSource,
    /// Plaid stable transaction id for dedup; `None` for manual rows. UNIQUE at
    /// the DB level when present (`ENTITIES-8`).
    pub plaid_transaction_id: Option<String>,
    /// Settlement / inclusion status (drives [`Transaction::counts_in_budget`]).
    pub status: TransactionStatus,
    /// Income sub-kind for income-flow rows; `None` for expense/rollover rows.
    pub income_kind: Option<IncomeKind>,
    /// `true` for the system-generated 1st-of-month rollover line item
    /// (`BUDGET-ROLLOVER-INTEGRITY-1`). A DB partial unique on `(month_id) WHERE
    /// is_rollover` prevents double-posting.
    pub is_rollover: bool,
    /// `true` for a fund DRAW that must NOT be re-charged against the month budget
    /// (surplus draw, sinking payout; `BUDGET-NO-DOUBLE-CHARGE-1` / D6 Model A).
    ///
    /// Under D6 Model A the money was already expensed at CONTRIBUTION time (the
    /// contribution counts in the net); the later draw is a fund-draw, not a
    /// re-charged budget expense, so it is excluded from the month
    /// expense-remaining sum
    /// ([`crate::predicates::counts_in_month_expense_remaining`]). Contributions,
    /// installments, and sinking accruals are NOT draws — they leave this `false`
    /// and therefore COUNT. The buffer-financed full-price tracking row uses its own
    /// obligation-keyed exclusion (`SPEC §4.9` D7) and leaves this `false`.
    pub is_fund_draw: bool,
    /// `true` for a system **carryover correction** (migration m0016,
    /// `BUDGET-ROLLOVER-INTEGRITY-1` / `BUDGET-NO-DOUBLE-CHARGE-1`).
    ///
    /// A month's net is frozen into the next month's rollover row, which is never
    /// edited. When a later change lands in such a frozen month (a March pending
    /// charge settled by an April bank charge, or a late-imported row dated in a
    /// closed month), the difference is posted as one of these rows in the
    /// current month, in the rollover bucket. Like the rollover row it COUNTS in
    /// the month net (it is carryover, not spending) and is excluded from expense
    /// totals, annual actuals, and every user edit path ([`Transaction::is_carryover`]).
    pub is_carryover_correction: bool,
    /// The real transaction that settled this `expected` placeholder
    /// (`SPEC §4.10` / `§12`, `BUDGET-SETTLE-ON-MATCH-1`). `Some` ONLY on an
    /// `expected` placeholder that has been matched to a real charge; `None`
    /// otherwise.
    ///
    /// While this is `Some`, the placeholder is **matched** and is excluded from
    /// budget math (the real transaction counts instead), so the pair counts
    /// exactly once (`BUDGET-NO-DOUBLE-CHARGE-1`). The reverse path (Plaid
    /// `removed`) reads this to find and restore the placeholder, then clears it
    /// back to `None`.
    pub matched_transaction_id: Option<TransactionId>,
    /// User's free-text note on this expense (`SPEC §5` / `§7`, migration m0005).
    /// Distinct from [`Transaction::description`] (the Plaid/merchant string).
    /// `None` = no note.
    ///
    /// Inline-editable on a transaction row in the month ledger; also settable
    /// during Pending triage. No validation — any UTF-8 string is accepted.
    pub comment: Option<String>,
    /// `true` when this row is an **internal account movement** — a credit-card
    /// payment or a checking↔savings transfer (`SPEC §4.11`, D10, migration m0006,
    /// `BUDGET-TRANSFER-EXCLUDE-1`).
    ///
    /// A transfer is **tracked** (visible in the ledger with distinct styling) but
    /// **excluded** from budget math on BOTH legs: the funding-account outflow and
    /// the destination-account inflow. The exclusion is enforced by the single
    /// [`crate::predicates::counts_in_month_expense_remaining`] predicate (which
    /// adds `&& !txn.is_transfer`) and every SQL aggregate that mirrors it; no
    /// other code should re-implement this exclusion.
    ///
    /// `is_transfer` is set **only at triage** (the 4th "Transfer / card payment"
    /// treatment). It is **never auto-applied** by the ingest path — Plaid's
    /// `plaid_category` (below) drives an AUTO-SUGGEST only; the user confirms.
    /// Defaults `false` for all rows.
    pub is_transfer: bool,
    /// Plaid `personal_finance_category.detailed` string, captured at ingest
    /// (`SPEC §4.11`, D10, migration m0006).
    ///
    /// Examples: `LOAN_PAYMENTS_CREDIT_CARD_PAYMENT`, `TRANSFER_OUT`,
    /// `TRANSFER_IN`. Present only on Plaid-sourced rows where Plaid provided a
    /// category. `None` for manual rows, rollover rows, or Plaid rows where the
    /// field was absent.
    ///
    /// **Audit/suggestion only** — drives the triage Transfer AUTO-SUGGEST but is
    /// never used in budget math. The actual exclusion is driven by
    /// [`Transaction::is_transfer`].
    pub plaid_category: Option<String>,
    /// For one part of a split payment: the bank row it was split from (migration
    /// m0018, `docs/PLAID_SYNC_DESIGN.md` §2.11). The bank row is then a transfer
    /// (excluded from budget math) and only its parts count. `None` otherwise.
    pub split_parent_id: Option<TransactionId>,
    /// For held money, money that is not the user's to spend (migration m0018,
    /// §2.11): the name of the balance the row belongs to, e.g. "Sublet security
    /// deposit". The row is also a transfer, so it never counts as income or
    /// expense; the label's sum is what is still held (positive: held for someone
    /// else; negative: owed back to the user). `None` otherwise.
    pub held_label: Option<String>,
    /// The owner's own name for the row (migration m0021), shown in place of
    /// `description` when set. `description` keeps the bank's text, which is
    /// what every matcher reads; nothing matches on this, and no sync or
    /// take-over overwrites it. `None` = not renamed.
    pub local_name: Option<String>,
    /// When the row was created (UTC, `DOMAIN-7`).
    pub created_at: DateTime<Utc>,
    /// When the row was last updated (UTC, `DOMAIN-7`).
    pub updated_at: DateTime<Utc>,
}

impl Transaction {
    /// Whether this transaction counts toward budget math, via the single shared
    /// inclusion predicate (`BUDGET-STATUS-DRIVES-INCLUSION-1`). This is a thin
    /// convenience over [`counts_in_budget`]; it does NOT re-implement the rule.
    #[must_use]
    pub const fn counts_in_budget(&self) -> bool {
        counts_in_budget(self.status)
    }

    /// `true` for a system carryover line: the 1st-of-month rollover row or a
    /// carryover correction (`BUDGET-ROLLOVER-INTEGRITY-1`). These count in the
    /// month net but are not spending, and no user path may edit or delete them.
    #[must_use]
    pub const fn is_carryover(&self) -> bool {
        self.is_rollover || self.is_carryover_correction
    }

    /// `true` for a pending charge entered outside Plaid (Paste Pending, a CSV
    /// pending row): pending, no Plaid id, not a system row. After the Ledger
    /// switches to Plaid, a sync hands each one to its Plaid transaction when one
    /// matches (`docs/PLAID_SYNC_DESIGN.md` §2.10); the user removes the rest.
    #[must_use]
    pub fn is_pre_plaid_pending(&self) -> bool {
        matches!(self.status, TransactionStatus::Pending)
            && !self.carries_plaid_id()
            && !self.came_from_email()
            && !self.is_carryover()
            && !self.is_fund_draw
    }

    /// `true` once the user has decided what this row is: a category, the
    /// transfer flag, or an income kind. The exact inverse of triage-inbox
    /// membership (`SPEC §7`), which lists rows with none of the three. Bank syncs
    /// never set these, so a bank-imported row is untriaged until the user acts.
    #[must_use]
    pub const fn is_triaged(&self) -> bool {
        self.category_id.is_some() || self.is_transfer || self.income_kind.is_some()
    }

    /// `true` when this row represents an income inflow (`income_kind` is set).
    #[must_use]
    pub const fn is_income(&self) -> bool {
        self.income_kind.is_some()
    }

    /// `true` when this is an `expected` placeholder that has been matched to a
    /// real transaction (`BUDGET-SETTLE-ON-MATCH-1`). A matched placeholder no
    /// longer reserves budget — the real transaction it links to counts instead,
    /// so the pair counts exactly once (`BUDGET-NO-DOUBLE-CHARGE-1`).
    ///
    /// This is keyed on the link, not on status: only an `expected` row ever
    /// carries `matched_transaction_id`, but checking the status as well keeps the
    /// predicate honest if a non-placeholder row is ever mislabeled.
    #[must_use]
    pub const fn is_matched_placeholder(&self) -> bool {
        matches!(self.status, TransactionStatus::Expected) && self.matched_transaction_id.is_some()
    }
}

impl Transaction {
    /// The name to show: the owner's `local_name` when set (and not blank),
    /// otherwise the bank's `description`. Never use this for matching.
    #[must_use]
    pub fn display_name(&self) -> &str {
        self.local_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or(&self.description)
    }

    /// Whether this row is held money (not the user's to spend, §2.11).
    #[must_use]
    pub const fn is_held(&self) -> bool {
        self.held_label.is_some()
    }

    /// Whether this row is one part of a split payment (§2.11).
    #[must_use]
    pub const fn is_split_part(&self) -> bool {
        self.split_parent_id.is_some()
    }
}

/// Prefix of the duplicate-check key a CSV import stores in
/// `plaid_transaction_id` (`"csv:<uuid-v5>"`). Such a row did not come from Plaid.
pub const CSV_DEDUP_KEY_PREFIX: &str = "csv:";

impl Transaction {
    /// Whether this row came from Plaid's feed: it carries a real Plaid
    /// transaction id, not a CSV import's or a forwarded email's duplicate-check
    /// key.
    #[must_use]
    pub fn carries_plaid_id(&self) -> bool {
        self.plaid_transaction_id.as_deref().is_some_and(|id| {
            !id.starts_with(CSV_DEDUP_KEY_PREFIX)
                && !id.starts_with(crate::inbound_email::AMAZON_KEY_PREFIX)
        })
    }

    /// Whether a forwarded email created this row (the Amazon store card,
    /// `docs/AMAZON_EMAIL_INGEST.md`). Such a row belongs to an account Plaid
    /// does not cover: Plaid never takes it over, and it is not a pre-Plaid
    /// charge for the owner to clear after the switch.
    #[must_use]
    pub fn came_from_email(&self) -> bool {
        self.plaid_transaction_id
            .as_deref()
            .is_some_and(|id| id.starts_with(crate::inbound_email::AMAZON_KEY_PREFIX))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn pasted_pending() -> Transaction {
        let now = Utc::now();
        Transaction {
            id: TransactionId::generate(),
            user_id: UserId::generate(),
            month_id: MonthId::generate(),
            category_id: Some(CategoryId::generate()),
            account_id: None,
            date: NaiveDate::from_ymd_opt(2026, 12, 7).unwrap(),
            amount: Money::from_minor(-1_927),
            description: "SQ SHARDA OFFICE SUPP".to_owned(),
            source: TransactionSource::Manual,
            plaid_transaction_id: None,
            status: TransactionStatus::Pending,
            income_kind: None,
            is_rollover: false,
            is_fund_draw: false,
            is_carryover_correction: false,
            split_parent_id: None,
            held_label: None,
            local_name: None,
            matched_transaction_id: None,
            comment: None,
            is_transfer: false,
            plaid_category: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn an_email_order_is_neither_plaid_nor_pre_plaid() {
        let mut order = pasted_pending();
        order.plaid_transaction_id = Some(crate::inbound_email::amazon_order_key("112-1"));
        assert!(order.came_from_email());
        assert!(!order.carries_plaid_id(), "an email key is not a Plaid id");
        assert!(
            !order.is_pre_plaid_pending(),
            "Plaid never takes over, and the owner never clears, an email order"
        );
        let mut csv = pasted_pending();
        csv.plaid_transaction_id = Some(format!("{CSV_DEDUP_KEY_PREFIX}x"));
        assert!(!csv.came_from_email());
        assert!(!pasted_pending().came_from_email());
    }

    #[test]
    fn only_a_pending_charge_entered_outside_plaid_is_pre_plaid() {
        assert!(pasted_pending().is_pre_plaid_pending());

        let mut plaid = pasted_pending();
        plaid.plaid_transaction_id = Some("p-1".to_owned());
        assert!(!plaid.is_pre_plaid_pending(), "Plaid's own pending charge");

        let mut settled = pasted_pending();
        settled.status = TransactionStatus::Settled;
        assert!(!settled.is_pre_plaid_pending());

        let mut expected = pasted_pending();
        expected.status = TransactionStatus::Expected;
        assert!(
            !expected.is_pre_plaid_pending(),
            "a placeholder, not a charge"
        );

        let mut correction = pasted_pending();
        correction.is_carryover_correction = true;
        assert!(!correction.is_pre_plaid_pending());

        let mut csv_keyed = pasted_pending();
        csv_keyed.plaid_transaction_id = Some("csv:0b7c".to_owned());
        assert!(
            csv_keyed.is_pre_plaid_pending(),
            "a CSV duplicate-check key is not a Plaid id"
        );

        let mut draw = pasted_pending();
        draw.is_fund_draw = true;
        assert!(!draw.is_pre_plaid_pending());
    }
}
