#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;

fn now() -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(1_800_000_000, 0).unwrap()
}

fn day(d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, d).unwrap()
}

fn input<'a>(existing: Option<&'a Transaction>, month: Result<MonthId, String>) -> PlanInput<'a> {
    PlanInput {
        user_id: UserId::generate(),
        account_id: Some(AccountId::generate()),
        message_id: "<msg-1@amazon.com>",
        existing,
        month,
        now: now(),
    }
}

fn order(total_cents: i64) -> AmazonEmail {
    AmazonEmail::Order {
        order_number: "112-1111111-2222222".to_owned(),
        date: day(8),
        total: Money::from_minor(total_cents),
    }
}

fn created(plan: &Plan) -> &Transaction {
    match &plan.change {
        LedgerChange::Create(t) => t,
        other => panic!("expected a new row, got {other:?}"),
    }
}

#[test]
fn an_order_adds_an_uncategorized_pending_charge_on_the_store_card() {
    let month = MonthId::generate();
    let inp = input(None, Ok(month));
    let plan = plan(&order(4_820), &inp);
    let row = created(&plan);
    assert_eq!(plan.outcome, InboundEmailOutcome::Applied);
    assert_eq!(plan.kind, InboundEmailKind::Order);
    assert_eq!(plan.transaction_id, Some(row.id));
    assert_eq!(row.amount, Money::from_minor(-4_820), "an outflow");
    assert_eq!(
        row.status,
        TransactionStatus::Pending,
        "committed, not yet charged"
    );
    assert_eq!(row.category_id, None, "always triaged by the owner");
    assert!(!row.is_triaged());
    assert_eq!(row.account_id, inp.account_id);
    assert_eq!(row.month_id, month);
    assert_eq!(row.date, day(8));
    assert_eq!(
        row.plaid_transaction_id.as_deref(),
        Some("amazon:112-1111111-2222222")
    );
    assert!(row.came_from_email() && !row.is_pre_plaid_pending());
    assert_eq!(row.description, "Amazon order 112-1111111-2222222");
}

#[test]
fn the_same_order_twice_adds_nothing() {
    let first = plan(&order(4_820), &input(None, Ok(MonthId::generate())));
    let row = created(&first).clone();
    let again = plan(&order(4_820), &input(Some(&row), Ok(MonthId::generate())));
    assert_eq!(again.change, LedgerChange::None);
    assert_eq!(again.outcome, InboundEmailOutcome::AlreadyApplied);
    assert_eq!(again.transaction_id, Some(row.id));
}

#[test]
fn an_order_in_a_closed_month_waits_for_review() {
    let plan = plan(
        &order(4_820),
        &input(None, Err("month 2026-11 is closed".into())),
    );
    assert_eq!(plan.change, LedgerChange::None);
    assert_eq!(plan.outcome, InboundEmailOutcome::NeedsReview);
    assert!(plan.detail.unwrap().contains("month 2026-11 is closed"));
}

#[test]
fn a_zero_total_order_waits_for_review() {
    let plan = plan(&order(0), &input(None, Ok(MonthId::generate())));
    assert_eq!(plan.outcome, InboundEmailOutcome::NeedsReview);
    assert_eq!(plan.change, LedgerChange::None);
}

#[test]
fn a_shipment_settles_the_order_and_keeps_the_owners_decisions() {
    let mut row = created(&plan(&order(4_820), &input(None, Ok(MonthId::generate())))).clone();
    row.category_id = Some(budget_domain::ids::CategoryId::generate());
    row.comment = Some("cables".into());
    let ship = AmazonEmail::Shipment {
        order_number: "112-1111111-2222222".into(),
        date: day(10),
    };
    let plan = plan(&ship, &input(Some(&row), Err("unused".into())));
    let LedgerChange::Update(settled) = &plan.change else {
        panic!("expected the order row to be updated");
    };
    assert_eq!(settled.id, row.id);
    assert_eq!(settled.status, TransactionStatus::Settled);
    assert_eq!(settled.amount, row.amount);
    assert_eq!(settled.date, row.date, "the date (and month) never move");
    assert_eq!(settled.category_id, row.category_id);
    assert_eq!(settled.comment, row.comment);
    assert_eq!(plan.outcome, InboundEmailOutcome::Applied);
}

#[test]
fn a_second_shipment_changes_nothing() {
    let mut row = created(&plan(&order(4_820), &input(None, Ok(MonthId::generate())))).clone();
    row.status = TransactionStatus::Settled;
    let ship = AmazonEmail::Shipment {
        order_number: "112-1111111-2222222".into(),
        date: day(11),
    };
    let plan = plan(&ship, &input(Some(&row), Err("unused".into())));
    assert_eq!(plan.change, LedgerChange::None);
    assert_eq!(plan.outcome, InboundEmailOutcome::Ignored);
}

#[test]
fn a_shipment_without_its_order_waits_for_review() {
    let ship = AmazonEmail::Shipment {
        order_number: "112-9".into(),
        date: day(10),
    };
    let plan = plan(&ship, &input(None, Err("unused".into())));
    assert_eq!(plan.change, LedgerChange::None);
    assert_eq!(plan.outcome, InboundEmailOutcome::NeedsReview);
    assert!(plan.detail.unwrap().contains("112-9"));
}

#[test]
fn a_refund_adds_a_settled_inflow_and_a_cancellation_a_pending_one() {
    for (email, status) in [
        (
            AmazonEmail::Refund {
                order_number: Some("112-1".into()),
                date: day(12),
                amount: Some(Money::from_minor(1_999)),
            },
            TransactionStatus::Settled,
        ),
        (
            AmazonEmail::Cancellation {
                order_number: None,
                date: day(12),
                amount: Some(Money::from_minor(1_999)),
            },
            TransactionStatus::Pending,
        ),
    ] {
        let plan = plan(&email, &input(None, Ok(MonthId::generate())));
        let row = created(&plan);
        assert_eq!(row.amount, Money::from_minor(1_999), "an inflow");
        assert_eq!(row.status, status);
        assert_eq!(row.category_id, None);
        assert_eq!(row.income_kind, None, "never marked income automatically");
        assert_eq!(
            row.plaid_transaction_id.as_deref(),
            Some("amazon:inflow:<msg-1@amazon.com>")
        );
    }
}

#[test]
fn an_inflow_without_an_amount_waits_for_review() {
    let email = AmazonEmail::Refund {
        order_number: Some("112-1".into()),
        date: day(12),
        amount: None,
    };
    assert_eq!(lookup_for(&email, "<m>"), None);
    let plan = plan(&email, &input(None, Ok(MonthId::generate())));
    assert_eq!(plan.change, LedgerChange::None);
    assert_eq!(plan.outcome, InboundEmailOutcome::NeedsReview);
}

#[test]
fn the_forwarding_confirmation_shows_its_code_for_review() {
    let email = AmazonEmail::ForwardingConfirmation {
        code: Some("123456789".into()),
    };
    let plan = plan(&email, &input(None, Err("unused".into())));
    assert_eq!(plan.kind, InboundEmailKind::ForwardingConfirmation);
    assert_eq!(plan.outcome, InboundEmailOutcome::NeedsReview);
    assert!(plan.detail.unwrap().contains("123456789"));
}

#[test]
fn lookups_key_orders_and_shipments_alike_and_inflows_by_message() {
    let o = lookup_for(&order(100), "<m>").unwrap();
    let s = lookup_for(
        &AmazonEmail::Shipment {
            order_number: "112-1111111-2222222".into(),
            date: day(9),
        },
        "<m>",
    )
    .unwrap();
    assert_eq!(o.key, s.key);
    assert_eq!(o.new_row_date, Some(day(8)));
    assert_eq!(s.new_row_date, None);
    let r = lookup_for(
        &AmazonEmail::Refund {
            order_number: None,
            date: day(9),
            amount: Some(Money::from_minor(5)),
        },
        "<m>",
    )
    .unwrap();
    assert_eq!(r.key, "amazon:inflow:<m>");
    assert_eq!(
        lookup_for(&AmazonEmail::Unreadable { reason: "x".into() }, "<m>"),
        None
    );
}
