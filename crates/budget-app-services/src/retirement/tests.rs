//! Goals/profile use cases with in-memory fakes (`ORCH-NEW-PATH-TESTS-1`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::Utc;
use rust_decimal::Decimal;

use budget_domain::account::Account;
use budget_domain::enums::AccountType;
use budget_domain::error::{DomainError, RepositoryError, ValidationError};
use budget_domain::ids::{AccountId, PlaidItemId, PositionId, UserId};
use budget_domain::plaid_item::PlaidItem;
use budget_domain::portfolio::{Position, PositionSource, Ticker};
use budget_domain::repositories::PlaidItemRepository;
use budget_domain::retirement::{
    InvestmentAccountKind, InvestmentAccountProfile, InvestmentAccountProfileRepository,
    OptionalRange, RetirementGoals, RetirementGoalsRepository,
};
use budget_domain::uow::UnitOfWork;

use super::{ProfileInput, RetirementGoalsService, investment_account_rows};
use crate::error::ServiceError;

// ---------------------------------------------------------------------------
// Fakes
// ---------------------------------------------------------------------------

#[derive(Default)]
pub(crate) struct FakeAccounts(pub(crate) Vec<Account>);

#[async_trait]
impl PlaidItemRepository for FakeAccounts {
    async fn find_by_id(&self, _id: PlaidItemId) -> Result<Option<PlaidItem>, RepositoryError> {
        Ok(None)
    }
    async fn list_for_user(&self, _u: UserId) -> Result<Vec<PlaidItem>, RepositoryError> {
        Ok(vec![])
    }
    async fn get_sync_cursor(&self, _id: PlaidItemId) -> Result<Option<String>, RepositoryError> {
        Ok(None)
    }
    async fn update_sync_cursor(
        &self,
        _id: PlaidItemId,
        _c: &str,
        _uow: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }
    async fn save(
        &self,
        _i: &PlaidItem,
        _u: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }
    async fn list_accounts(&self, user_id: UserId) -> Result<Vec<Account>, RepositoryError> {
        Ok(self
            .0
            .iter()
            .filter(|a| a.user_id == user_id)
            .cloned()
            .collect())
    }
    async fn find_account(&self, id: AccountId) -> Result<Option<Account>, RepositoryError> {
        Ok(self.0.iter().find(|a| a.id == id).cloned())
    }
    async fn find_account_by_plaid_id(&self, _p: &str) -> Result<Option<Account>, RepositoryError> {
        Ok(None)
    }
    async fn save_account(
        &self,
        _a: &Account,
        _u: Option<&dyn UnitOfWork>,
    ) -> Result<(), RepositoryError> {
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct FakeGoals(pub(crate) Mutex<Option<RetirementGoals>>);

#[async_trait]
impl RetirementGoalsRepository for FakeGoals {
    async fn find(&self, _u: UserId) -> Result<Option<RetirementGoals>, RepositoryError> {
        Ok(self.0.lock().unwrap().clone())
    }
    async fn save(&self, g: &RetirementGoals) -> Result<(), RepositoryError> {
        *self.0.lock().unwrap() = Some(g.clone());
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct FakeProfiles(pub(crate) Mutex<Vec<InvestmentAccountProfile>>);

#[async_trait]
impl InvestmentAccountProfileRepository for FakeProfiles {
    async fn list_for_user(
        &self,
        u: UserId,
    ) -> Result<Vec<InvestmentAccountProfile>, RepositoryError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.user_id == u)
            .cloned()
            .collect())
    }
    async fn save(&self, p: &InvestmentAccountProfile) -> Result<(), RepositoryError> {
        let mut all = self.0.lock().unwrap();
        all.retain(|x| x.account_id != p.account_id);
        all.push(p.clone());
        Ok(())
    }
}

pub(crate) struct FakePositions(pub(crate) Vec<Position>);

#[async_trait]
impl PositionSource for FakePositions {
    async fn positions_for_user(&self, _u: UserId) -> Result<Vec<Position>, RepositoryError> {
        Ok(self.0.clone())
    }
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

pub(crate) fn account(user_id: UserId, name: &str, inst: &str, mask: &str) -> Account {
    Account {
        id: AccountId::generate(),
        user_id,
        name: name.to_owned(),
        account_type: AccountType::Investment,
        plaid_account_id: None,
        plaid_item_id: None,
        institution_name: Some(inst.to_owned()),
        account_mask: Some(mask.to_owned()),
    }
}

pub(crate) fn position(user_id: UserId, label: &str, sym: &str) -> Position {
    let now = Utc::now();
    Position {
        id: PositionId::generate(),
        user_id,
        ticker: Ticker::try_new(sym).unwrap(),
        account_label: label.to_owned(),
        account_type: AccountType::Investment,
        shares: Decimal::ONE,
        cost_basis: None,
        drip_enabled: false,
        baseline_as_of: now,
        created_at: now,
        updated_at: now,
    }
}

fn service(
    accounts: Vec<Account>,
    positions: Vec<Position>,
) -> (RetirementGoalsService, Arc<FakeProfiles>) {
    let profiles = Arc::new(FakeProfiles::default());
    let svc = RetirementGoalsService::new(
        Arc::new(FakeGoals::default()),
        Arc::clone(&profiles) as Arc<dyn InvestmentAccountProfileRepository>,
        Arc::new(FakeAccounts(accounts)),
        Arc::new(FakePositions(positions)),
    );
    (svc, profiles)
}

fn validation_field(e: &ServiceError) -> &'static str {
    match e {
        ServiceError::Domain(DomainError::Validation(
            ValidationError::Format { field, .. }
            | ValidationError::Money { field, .. }
            | ValidationError::TooLong { field, .. }
            | ValidationError::Empty { field },
        )) => field,
        other => panic!("expected a validation error, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

#[test]
fn labels_without_an_account_row_are_listed_as_unlinked() {
    let user = UserId::generate();
    let linked = account(
        user,
        "Example Brokerage ••••1234",
        "Example Brokerage",
        "1234",
    );
    let positions = vec![
        position(user, "Example Brokerage ••••1234", "VTI"),
        position(user, "Example Brokerage ••••1234", "VXUS"),
        position(user, "Workplace 401(k)", "CITFUND"),
    ];
    let rows = investment_account_rows(std::slice::from_ref(&linked), &positions, vec![]);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].label, "Example Brokerage ••••1234");
    assert_eq!(rows[0].account.as_ref().map(|a| a.id), Some(linked.id));
    assert_eq!(rows[0].holdings, 2);
    assert_eq!(rows[1].label, "Workplace 401(k)");
    assert!(
        rows[1].account.is_none(),
        "no account record: none is invented"
    );
}

#[test]
fn investment_accounts_without_holdings_are_listed_once() {
    let user = UserId::generate();
    let a = account(user, "Example Roth ••••9999", "Example", "9999");
    let mut checking = account(user, "Checking ••••1111", "Bank", "1111");
    checking.account_type = AccountType::Checking;
    let rows = investment_account_rows(&[a.clone(), checking], &[], vec![]);
    assert_eq!(rows.len(), 1, "only investment-type accounts are added");
    assert_eq!(rows[0].account.as_ref().map(|x| x.id), Some(a.id));
    assert_eq!(rows[0].holdings, 0);
}

// ---------------------------------------------------------------------------
// Service
// ---------------------------------------------------------------------------

#[tokio::test]
async fn saving_goals_validates_and_keeps_created_at() {
    let user = UserId::generate();
    let (svc, _) = service(vec![], vec![]);
    let t0 = Utc::now();
    let mut g = RetirementGoals::empty(UserId::generate(), t0);
    g.withdrawal_rate_pct = OptionalRange::new(Some(Decimal::new(5, 0)), Some(Decimal::new(6, 0)));
    let saved = svc.save_goals(user, g.clone(), t0).await.unwrap();
    assert_eq!(saved.user_id, user, "the caller's user, not the payload's");

    let t1 = t0 + chrono::Duration::minutes(5);
    let again = svc.save_goals(user, g.clone(), t1).await.unwrap();
    assert_eq!(again.created_at, t0);
    assert_eq!(again.updated_at, t1);

    g.withdrawal_rate_pct = OptionalRange::new(Some(Decimal::new(7, 0)), Some(Decimal::new(6, 0)));
    let err = svc.save_goals(user, g, t1).await.unwrap_err();
    assert_eq!(validation_field(&err), "withdrawal_rate_pct");
}

#[tokio::test]
async fn a_profile_is_saved_once_per_account_and_only_for_own_accounts() {
    let user = UserId::generate();
    let mine = account(user, "Example 401(k) ••••1234", "Example", "1234");
    let theirs = account(UserId::generate(), "Other ••••5555", "Other", "5555");
    let (svc, profiles) = service(vec![mine.clone(), theirs.clone()], vec![]);
    let input = |id, notes: &str| ProfileInput {
        account_id: id,
        kind: Some(InvestmentAccountKind::Traditional401k),
        access_age: Some(Decimal::new(595, 1)),
        rule_of_55_eligible: Some(true),
        notes: Some(notes.to_owned()),
    };

    let t0 = Utc::now();
    let first = svc
        .save_profile(user, input(mine.id, "a"), t0)
        .await
        .unwrap();
    let second = svc
        .save_profile(user, input(mine.id, "b"), t0 + chrono::Duration::minutes(1))
        .await
        .unwrap();
    assert_eq!(second.id, first.id, "the same row is updated");
    assert_eq!(second.created_at, t0);
    assert_eq!(profiles.0.lock().unwrap().len(), 1);

    let err = svc
        .save_profile(user, input(theirs.id, "x"), t0)
        .await
        .unwrap_err();
    assert_eq!(validation_field(&err), "account_id");

    let mut bad = input(mine.id, "x");
    bad.access_age = Some(Decimal::new(5955, 2));
    let err = svc.save_profile(user, bad, t0).await.unwrap_err();
    assert_eq!(validation_field(&err), "access_age");
}

#[tokio::test]
async fn the_editor_lists_profiles_against_their_accounts() {
    let user = UserId::generate();
    let a = account(user, "Example 401(k) ••••1234", "Example", "1234");
    let (svc, _) = service(
        vec![a.clone()],
        vec![
            position(user, "Example 401(k) ••••1234", "VTI"),
            position(user, "Unlinked CSV account", "VXUS"),
        ],
    );
    svc.save_profile(
        user,
        ProfileInput {
            account_id: a.id,
            kind: Some(InvestmentAccountKind::Roth401k),
            access_age: None,
            rule_of_55_eligible: None,
            notes: None,
        },
        Utc::now(),
    )
    .await
    .unwrap();
    let rows = svc.investment_accounts(user).await.unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0].profile.as_ref().and_then(|p| p.kind),
        Some(InvestmentAccountKind::Roth401k)
    );
    assert!(rows[1].account.is_none() && rows[1].profile.is_none());
}
