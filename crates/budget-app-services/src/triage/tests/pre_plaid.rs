//! Removing a pre-Plaid pending charge that never posted
//! (`docs/PLAID_SYNC_DESIGN.md` §2.10): only that kind of row, only the user's
//! own, and with the carryover correction a rolled month needs.

use budget_domain::enums::{TransactionSource, TransactionStatus};
use budget_domain::error::DomainError;
use budget_domain::money::Money;
use budget_domain::repositories::TransactionRepository;
use budget_domain::{RepositoryError, ids::UserId};

use super::{corrections_in, harness, march_rolled_into_april, open_charge, utc, ymd};

/// Plaid's own pending charge.
fn plaid_pending(
    h: &super::Harness,
    month_id: budget_domain::ids::MonthId,
    amount: Money,
) -> budget_domain::transaction::Transaction {
    let mut row = open_charge(h.user_id, month_id, amount, TransactionStatus::Pending);
    row.source = TransactionSource::Plaid;
    row.plaid_transaction_id = Some(format!("plaid-{}", row.id));
    row
}

/// A Paste Pending / CSV pending charge: manual, no Plaid id.
fn pre_plaid_pending(
    h: &super::Harness,
    month_id: budget_domain::ids::MonthId,
    amount: Money,
) -> budget_domain::transaction::Transaction {
    let mut row = open_charge(h.user_id, month_id, amount, TransactionStatus::Pending);
    row.source = TransactionSource::Manual;
    row.plaid_transaction_id = None;
    row
}

#[tokio::test]
async fn lists_only_pre_plaid_pending_charges() {
    let h = harness();
    let legacy = pre_plaid_pending(&h, h.month_id, Money::from_minor(-1_927));
    let plaid_pending = plaid_pending(&h, h.month_id, Money::from_minor(-500));
    let legacy_id = legacy.id;
    h.transactions.insert(legacy);
    h.transactions.insert(plaid_pending);

    let listed = h.triage.pre_plaid_pending(h.user_id).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0].id, legacy_id,
        "Plaid's own pending charge is not listed"
    );
}

#[tokio::test]
async fn removes_a_running_month_charge_without_a_correction() {
    let h = harness();
    let legacy = pre_plaid_pending(&h, h.month_id, Money::from_minor(-1_927));
    let id = legacy.id;
    h.transactions.insert(legacy);

    h.triage
        .remove_pre_plaid_pending(h.user_id, id, utc(2026, 7, 20, 12))
        .await
        .unwrap();
    assert!(h.transactions.find_by_id(id).await.unwrap().is_none());
    assert!(corrections_in(&h, h.month_id).is_empty());
}

#[tokio::test]
async fn removing_a_charge_from_a_rolled_month_posts_one_correction() {
    let h = harness();
    let (march, april) = march_rolled_into_april(&h);
    let mut legacy = pre_plaid_pending(&h, march, Money::from_minor(-2_930));
    legacy.date = ymd(2026, 3, 28);
    // Entered before March rolled into April, so April's rollover subtracted it.
    legacy.created_at = utc(2026, 3, 28, 12);
    let id = legacy.id;
    h.transactions.insert(legacy);

    h.triage
        .remove_pre_plaid_pending(h.user_id, id, utc(2026, 4, 12, 9))
        .await
        .unwrap();
    assert!(h.transactions.find_by_id(id).await.unwrap().is_none());
    let corrections = corrections_in(&h, april);
    assert_eq!(corrections.len(), 1, "exactly one correction");
    // +29.30 gives back what April's rollover already charged for a charge that
    // never happened.
    assert_eq!(corrections[0].amount, Money::from_minor(2_930));
}

#[tokio::test]
async fn refuses_plaid_rows_settled_rows_and_other_users() {
    let h = harness();
    let plaid_pending = plaid_pending(&h, h.month_id, Money::from_minor(-500));
    let mut settled_manual = pre_plaid_pending(&h, h.month_id, Money::from_minor(-700));
    settled_manual.status = TransactionStatus::Settled;
    let legacy = pre_plaid_pending(&h, h.month_id, Money::from_minor(-900));
    let (plaid_id, settled_id, legacy_id) = (plaid_pending.id, settled_manual.id, legacy.id);
    h.transactions.insert(plaid_pending);
    h.transactions.insert(settled_manual);
    h.transactions.insert(legacy);
    let now = utc(2026, 7, 20, 12);

    for id in [plaid_id, settled_id] {
        let err = h
            .triage
            .remove_pre_plaid_pending(h.user_id, id, now)
            .await
            .unwrap_err();
        assert!(matches!(err, DomainError::IllegalState(_)), "{err:?}");
        assert!(h.transactions.find_by_id(id).await.unwrap().is_some());
    }
    let err = h
        .triage
        .remove_pre_plaid_pending(UserId::generate(), legacy_id, now)
        .await
        .unwrap_err();
    assert!(
        matches!(err, DomainError::Repository(RepositoryError::NotFound)),
        "{err:?}"
    );
    assert!(
        h.transactions
            .find_by_id(legacy_id)
            .await
            .unwrap()
            .is_some()
    );
}
