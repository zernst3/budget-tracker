//! Splitting one payment into parts, and held money
//! (`docs/PLAID_SYNC_DESIGN.md` §2.11): the sublet's first payment is December
//! rent (income) plus a refundable deposit (held, never income); only the parts
//! count, the deposit balance is tracked, and its return brings it to zero.

use budget_domain::RepositoryError;
use budget_domain::enums::IncomeKind;
use budget_domain::error::DomainError;
use budget_domain::ids::{TransactionId, UserId};
use budget_domain::money::Money;
use budget_domain::predicates::counts_in_month_expense_remaining;
use budget_domain::repositories::TransactionRepository;
use budget_domain::transaction::Transaction;

use super::{
    Harness, Treatment, TriageInput, corrections_in, harness, march_rolled_into_april,
    oracle_counts_with_transfer, settled_uncategorized, utc, ymd,
};

const DEPOSIT: &str = "Sublet security deposit";

/// The sublet's first payment, waiting in the inbox: $3,308.71 in.
fn first_payment(h: &Harness) -> Transaction {
    let mut row = settled_uncategorized(h.user_id, h.month_id, Money::from_minor(330_871));
    row.description = "ZELLE FROM SUBLETTER".to_owned();
    h.transactions.insert(row.clone());
    row
}

fn now() -> chrono::DateTime<chrono::Utc> {
    utc(2026, 7, 20, 12)
}

fn inbox_ids(h: &Harness) -> Vec<TransactionId> {
    futures_lite_block(h.transactions.list_pending_inbox(h.user_id))
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect()
}

/// The fake repository is synchronous under the hood; poll its future once.
fn futures_lite_block<F: std::future::Future>(f: F) -> F::Output {
    let waker = std::task::Waker::noop();
    let mut cx = std::task::Context::from_waker(waker);
    let mut f = std::pin::pin!(f);
    match f.as_mut().poll(&mut cx) {
        std::task::Poll::Ready(v) => v,
        std::task::Poll::Pending => panic!("the fake repository never waits"),
    }
}

/// Income that counts in a month: income rows that are not transfers.
fn counted_income(h: &Harness) -> Money {
    h.transactions
        .store
        .lock()
        .unwrap()
        .txns
        .iter()
        .filter(|t| t.month_id == h.month_id && t.is_income() && !t.is_transfer)
        .fold(Money::ZERO, |sum, t| sum + t.amount)
}

/// Whether `t` counts in the month's expense math: the build's predicate, checked
/// against an independent oracle so the test cannot green on its own logic.
fn counts(t: &Transaction) -> bool {
    let built = counts_in_month_expense_remaining(t, &[], &[]);
    assert_eq!(
        built,
        oracle_counts_with_transfer(t, &[]),
        "predicate and oracle agree"
    );
    built
}

fn rent_and_deposit() -> [Money; 2] {
    [Money::from_minor(67_871), Money::from_minor(263_000)]
}

#[tokio::test]
async fn the_sublet_payment_counts_only_its_rent_and_holds_its_deposit() {
    let h = harness();
    let payment = first_payment(&h);

    let parts = h
        .triage
        .split(h.user_id, payment.id, &rent_and_deposit(), now())
        .await
        .unwrap();
    assert_eq!(parts.len(), 2);

    let parent = h.transactions.get(payment.id);
    assert!(parent.is_transfer, "the bank row stops counting");
    assert!(!counts(&parent));
    assert_eq!(inbox_ids(&h), parts, "both parts wait in the inbox");
    for id in &parts {
        let part = h.transactions.get(*id);
        assert_eq!(part.split_parent_id, Some(payment.id));
        assert_eq!((part.month_id, part.date), (payment.month_id, payment.date));
        assert_eq!(part.created_at, payment.created_at);
    }

    // December rent is income; the deposit is held.
    h.triage
        .triage(
            TriageInput {
                transaction_id: parts[0],
                category_id: None,
                comment: None,
                treatment: Treatment::CountAsIncome,
                settles_pending_id: None,
            },
            now(),
        )
        .await
        .unwrap();
    h.triage
        .hold(h.user_id, parts[1], DEPOSIT, None, now())
        .await
        .unwrap();

    assert!(inbox_ids(&h).is_empty());
    assert_eq!(counted_income(&h), Money::from_minor(67_871));
    assert_eq!(
        h.transactions.get(parts[0]).income_kind,
        Some(IncomeKind::New)
    );
    let deposit = h.transactions.get(parts[1]);
    assert!(deposit.is_transfer && deposit.is_held());
    assert!(!deposit.is_income());
    assert!(!counts(&deposit), "held money is never an expense");

    let held = h.triage.held_balances(h.user_id).await.unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].label, DEPOSIT);
    assert_eq!(held[0].balance, Money::from_minor(263_000));

    // Returning the deposit is held under the same name: the balance closes at zero
    // and the outflow is never an expense.
    let mut refund = settled_uncategorized(h.user_id, h.month_id, Money::from_minor(-263_000));
    refund.date = ymd(2026, 7, 28);
    refund.plaid_transaction_id = Some("plaid-refund".to_owned());
    let refund_id = refund.id;
    h.transactions.insert(refund);
    h.triage
        .hold(h.user_id, refund_id, &format!("  {DEPOSIT} "), None, now())
        .await
        .unwrap();
    assert!(!counts(&h.transactions.get(refund_id)));
    let held = h.triage.held_balances(h.user_id).await.unwrap();
    assert_eq!(held.len(), 1, "a trimmed name joins the same balance");
    assert_eq!(held[0].balance, Money::ZERO);
    assert_eq!(held[0].rows.len(), 2);
}

#[tokio::test]
async fn parts_must_add_up_to_the_payment_to_the_cent() {
    let h = harness();
    let payment = first_payment(&h);
    let err = h
        .triage
        .split(
            h.user_id,
            payment.id,
            &[Money::from_minor(67_871), Money::from_minor(263_001)],
            now(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::Invariant(_)), "{err:?}");
    let untouched = h.transactions.get(payment.id);
    assert!(!untouched.is_transfer, "a refused split writes nothing");
    assert_eq!(inbox_ids(&h), vec![payment.id]);
}

#[tokio::test]
async fn a_split_needs_two_non_zero_parts_going_the_payments_way() {
    let h = harness();
    let payment = first_payment(&h);
    for parts in [
        vec![Money::from_minor(330_871)],
        vec![Money::from_minor(330_871), Money::ZERO],
        vec![Money::from_minor(340_871), Money::from_minor(-10_000)],
    ] {
        let err = h
            .triage
            .split(h.user_id, payment.id, &parts, now())
            .await
            .unwrap_err();
        assert!(
            matches!(err, DomainError::Invariant(_)),
            "{parts:?}: {err:?}"
        );
    }
}

#[tokio::test]
async fn only_an_untriaged_posted_row_can_be_split_and_parts_never_split_again() {
    let h = harness();
    let payment = first_payment(&h);
    let parts = h
        .triage
        .split(h.user_id, payment.id, &rent_and_deposit(), now())
        .await
        .unwrap();

    // The bank row is now a transfer, out of the inbox.
    let err = h
        .triage
        .split(h.user_id, payment.id, &rent_and_deposit(), now())
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::IllegalState(_)), "{err:?}");

    let err = h
        .triage
        .split(
            h.user_id,
            parts[1],
            &[Money::from_minor(130_000), Money::from_minor(133_000)],
            now(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::IllegalState(_)), "{err:?}");
}

#[tokio::test]
async fn undoing_a_split_deletes_its_parts_and_returns_the_payment_to_the_inbox() {
    let h = harness();
    let payment = first_payment(&h);
    let parts = h
        .triage
        .split(h.user_id, payment.id, &rent_and_deposit(), now())
        .await
        .unwrap();
    h.triage
        .hold(h.user_id, parts[1], DEPOSIT, None, now())
        .await
        .unwrap();

    // Undo on the held part undoes only the hold: it is still a part.
    h.triage
        .undo_split_or_hold(h.user_id, parts[1], now())
        .await
        .unwrap();
    let deposit = h.transactions.get(parts[1]);
    assert!(!deposit.is_held() && deposit.is_split_part());
    assert!(h.transactions.get(payment.id).is_transfer);
    h.triage
        .hold(h.user_id, parts[1], DEPOSIT, None, now())
        .await
        .unwrap();

    // Undo on the other part undoes the whole split, held part included.
    h.triage
        .undo_split_or_hold(h.user_id, parts[0], now())
        .await
        .unwrap();
    for id in &parts {
        assert!(h.transactions.find_by_id(*id).await.unwrap().is_none());
    }
    assert!(!h.transactions.get(payment.id).is_transfer);
    assert_eq!(inbox_ids(&h), vec![payment.id]);
    assert!(h.triage.held_balances(h.user_id).await.unwrap().is_empty());
    assert!(corrections_in(&h, h.month_id).is_empty());
}

#[tokio::test]
async fn undoing_a_hold_returns_the_row_to_the_inbox() {
    let h = harness();
    let payment = first_payment(&h);
    h.triage
        .hold(h.user_id, payment.id, DEPOSIT, None, now())
        .await
        .unwrap();
    h.triage
        .undo_split_or_hold(h.user_id, payment.id, now())
        .await
        .unwrap();
    let row = h.transactions.get(payment.id);
    assert!(!row.is_transfer && !row.is_held());
    assert_eq!(inbox_ids(&h), vec![payment.id]);

    let err = h
        .triage
        .undo_split_or_hold(h.user_id, payment.id, now())
        .await
        .unwrap_err();
    assert!(matches!(err, DomainError::IllegalState(_)), "{err:?}");
}

#[tokio::test]
async fn held_money_needs_a_name() {
    let h = harness();
    let payment = first_payment(&h);
    for label in ["   ", &"x".repeat(81)] {
        let err = h
            .triage
            .hold(h.user_id, payment.id, label, None, now())
            .await
            .unwrap_err();
        assert!(matches!(err, DomainError::Invariant(_)), "{err:?}");
    }
    assert!(!h.transactions.get(payment.id).is_held());
}

#[tokio::test]
async fn another_users_row_cannot_be_split_held_or_undone() {
    let h = harness();
    let payment = first_payment(&h);
    let stranger = UserId::generate();
    let not_found =
        |e: &DomainError| matches!(e, DomainError::Repository(RepositoryError::NotFound));
    assert!(not_found(
        &h.triage
            .split(stranger, payment.id, &rent_and_deposit(), now())
            .await
            .unwrap_err()
    ));
    assert!(not_found(
        &h.triage
            .hold(stranger, payment.id, DEPOSIT, None, now())
            .await
            .unwrap_err()
    ));
    assert!(not_found(
        &h.triage
            .undo_split_or_hold(stranger, payment.id, now())
            .await
            .unwrap_err()
    ));
}

#[tokio::test]
async fn holding_a_row_the_freeze_counted_carries_the_change_forward_and_undo_reverses_it() {
    let h = harness();
    let (march, april) = march_rolled_into_april(&h);
    let mut deposit = settled_uncategorized(h.user_id, march, Money::from_minor(263_000));
    deposit.date = ymd(2026, 3, 25);
    deposit.created_at = utc(2026, 3, 25, 12);
    let id = deposit.id;
    h.transactions.insert(deposit);

    h.triage
        .hold(h.user_id, id, DEPOSIT, None, utc(2026, 4, 10, 15))
        .await
        .unwrap();
    let corrections = corrections_in(&h, april);
    assert_eq!(corrections.len(), 1);
    assert_eq!(
        corrections[0].amount,
        Money::from_minor(-263_000),
        "March's leftover had the deposit in it; April gives it back"
    );

    h.triage
        .undo_split_or_hold(h.user_id, id, utc(2026, 4, 11, 15))
        .await
        .unwrap();
    let total = corrections_in(&h, april)
        .iter()
        .fold(Money::ZERO, |sum, t| sum + t.amount);
    assert_eq!(total, Money::ZERO, "undo puts it back exactly");
}

#[tokio::test]
async fn splitting_a_row_in_a_rolled_month_needs_no_correction() {
    let h = harness();
    let (march, april) = march_rolled_into_april(&h);
    let mut payment = settled_uncategorized(h.user_id, march, Money::from_minor(330_871));
    payment.date = ymd(2026, 3, 25);
    payment.created_at = utc(2026, 3, 25, 12);
    let id = payment.id;
    h.transactions.insert(payment);

    let parts = h
        .triage
        .split(h.user_id, id, &rent_and_deposit(), utc(2026, 4, 10, 15))
        .await
        .unwrap();
    assert!(corrections_in(&h, april).is_empty());

    // Undoing it also changes nothing March counted.
    h.triage
        .undo_split_or_hold(h.user_id, parts[0], utc(2026, 4, 11, 15))
        .await
        .unwrap();
    let total = corrections_in(&h, april)
        .iter()
        .fold(Money::ZERO, |sum, t| sum + t.amount);
    assert_eq!(total, Money::ZERO);
}
