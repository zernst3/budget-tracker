//! Demo rows for the Cash flow page (`/cash-flow`), planted by
//! `seed-local-demo`. Every value is made up (public repo).
//!
//! - a reserved savings account next to the demo checking account;
//! - balances: checking with the bank's own "available" figure, savings
//!   without one (so the page shows a computed figure);
//! - posted this month on checking: a paycheck (income), a refund, a card
//!   payment (a transfer, never spending), a transfer to savings (and its
//!   inflow on savings), and one row nobody has triaged (unclassified);
//! - pending on checking: one charge (money out) and one deposit (money in,
//!   never counted until it posts).
//!
//! Deterministic ids, so re-running updates the same rows.

use anyhow::{Context, Result};
use chrono::{NaiveDate, Utc};

use budget_domain::account::Account;
use budget_domain::enums::{AccountType, IncomeKind, TransactionSource, TransactionStatus};
use budget_domain::ids::{AccountId, CategoryId, MonthId, PlaidItemId, TransactionId, UserId};
use budget_domain::money::Money;
use budget_domain::portfolio::CashBalance;
use budget_domain::repositories::{
    CashBalanceRepository, PlaidItemRepository, TransactionRepository,
};
use budget_domain::transaction::Transaction;
use budget_infrastructure::{
    ManualCashBalanceSource, PostgresPlaidItemRepository, PostgresTransactionRepository,
};

/// What the caller already built and this module hangs rows off.
pub struct Ctx<'a> {
    pub user_id: UserId,
    pub month_id: MonthId,
    pub plaid_item_id: PlaidItemId,
    pub checking: &'a Account,
    pub date: NaiveDate,
    pub id: &'a dyn Fn(&str) -> uuid::Uuid,
}

fn row(ctx: &Ctx<'_>, key: &str, account: AccountId, cents: i64, name: &str) -> Transaction {
    let now = Utc::now();
    Transaction {
        id: TransactionId::new((ctx.id)(key)),
        user_id: ctx.user_id,
        month_id: ctx.month_id,
        category_id: None,
        account_id: Some(account),
        date: ctx.date,
        amount: Money::from_minor(cents),
        description: name.to_owned(),
        source: TransactionSource::Manual,
        plaid_transaction_id: None,
        status: TransactionStatus::Settled,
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

fn savings_account(ctx: &Ctx<'_>) -> Account {
    Account {
        id: AccountId::new((ctx.id)("account-savings")),
        user_id: ctx.user_id,
        name: "BoA Savings".to_owned(),
        account_type: AccountType::Savings,
        plaid_account_id: None,
        plaid_item_id: Some(ctx.plaid_item_id),
        institution_name: ctx.checking.institution_name.clone(),
        account_mask: Some("9012".to_owned()),
    }
}

fn transactions(ctx: &Ctx<'_>, savings: AccountId) -> Vec<Transaction> {
    let chk = ctx.checking.id;
    let groceries = CategoryId::new((ctx.id)("cat-groceries"));
    let dining = CategoryId::new((ctx.id)("cat-dining"));

    let mut pay = row(ctx, "cf-paycheck", chk, 320_000, "DEMO EMPLOYER PAYROLL");
    pay.income_kind = Some(IncomeKind::Budgeted);

    let mut refund = row(ctx, "cf-refund", chk, 1_999, "DEMO GROCER REFUND");
    refund.category_id = Some(groceries);

    let mut card_payment = row(ctx, "cf-card-payment", chk, -45_000, "DEMO CARD AUTOPAY");
    card_payment.is_transfer = true;
    card_payment.plaid_category = Some("LOAN_PAYMENTS_CREDIT_CARD_PAYMENT".to_owned());

    let mut to_savings = row(ctx, "cf-to-savings", chk, -30_000, "TRANSFER TO SAVINGS");
    to_savings.is_transfer = true;
    to_savings.plaid_category = Some("TRANSFER_OUT_SAVINGS".to_owned());
    let mut into_savings = row(
        ctx,
        "cf-into-savings",
        savings,
        30_000,
        "TRANSFER FROM CHECKING",
    );
    into_savings.is_transfer = true;
    into_savings.plaid_category = Some("TRANSFER_IN_ACCOUNT_TRANSFER".to_owned());

    let untriaged = row(ctx, "cf-untriaged", chk, -1_200, "DEMO KIOSK 0042");

    let mut pending_out = row(ctx, "cf-pending-out", chk, -6_215, "DEMO BISTRO");
    pending_out.status = TransactionStatus::Pending;
    pending_out.category_id = Some(dining);
    let mut pending_in = row(ctx, "cf-pending-in", chk, 12_500, "MOBILE DEPOSIT");
    pending_in.status = TransactionStatus::Pending;

    vec![
        pay,
        refund,
        card_payment,
        to_savings,
        into_savings,
        untriaged,
        pending_out,
        pending_in,
    ]
}

/// Plant the Cash flow demo rows. Idempotent.
///
/// # Errors
/// Any persistence failure.
pub async fn persist(database_url: &str, ctx: &Ctx<'_>) -> Result<()> {
    let connect = || async {
        sea_orm::Database::connect(database_url)
            .await
            .context("connecting to the database")
    };

    let savings = savings_account(ctx);
    PostgresPlaidItemRepository::new(connect().await?)
        .save_account(&savings, None)
        .await
        .context("saving demo savings account")?;

    let txns = PostgresTransactionRepository::new(connect().await?);
    for t in transactions(ctx, savings.id) {
        txns.save(&t, None)
            .await
            .with_context(|| format!("saving cash-flow demo row '{}'", t.description))?;
    }

    let balances = ManualCashBalanceSource::new(connect().await?, ctx.user_id);
    let inst = ctx.checking.institution_name.clone().unwrap_or_default();
    let checking_label = format!(
        "{inst} ••••{}",
        ctx.checking.account_mask.clone().unwrap_or_default()
    );
    balances
        .upsert_with_available(
            ctx.user_id,
            &CashBalance {
                account_label: checking_label,
                balance: Money::from_minor(421_055),
                reserved: false,
            },
            Some(Money::from_minor(414_840)),
        )
        .await
        .context("saving demo checking balance")?;
    balances
        .upsert(
            ctx.user_id,
            &CashBalance {
                account_label: format!("{inst} ••••9012"),
                balance: Money::from_minor(600_000),
                reserved: true,
            },
        )
        .await
        .context("saving demo savings balance")?;
    Ok(())
}
