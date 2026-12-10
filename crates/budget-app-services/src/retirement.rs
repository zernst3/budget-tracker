//! Retirement goals and investment account profiles: the stage-1 use cases
//! behind the `/account` "Retirement goals" section
//! (`docs/PORTFOLIO_REVIEW_REDESIGN.md` §1, §3).
//!
//! The service validates at the boundary it is handed
//! (`ARCH-BOUNDARY-VALIDATION-1`), keeps a profile's `created_at` across
//! saves, and never attaches a profile to an account the user does not own.
//!
//! ## Which accounts get a profile
//!
//! [`investment_account_rows`] lists every investment account the app knows:
//! each distinct `positions.account_label`, plus each `accounts` row of type
//! investment. A label is linked to its `accounts` row by
//! [`account_for_label`]. A label with NO account row is still listed, with
//! `account: None`, so the form can say "no account record" instead of the
//! app inventing a row: `positions` and `cash_balances` reference accounts
//! only by label, and a profile needs a real `accounts.id` (m0023).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};

use budget_domain::account::Account;
use budget_domain::account_snapshot::account_for_label;
use budget_domain::enums::AccountType;
use budget_domain::error::{DomainError, ValidationError};
use budget_domain::ids::{AccountId, InvestmentAccountProfileId, UserId};
use budget_domain::portfolio::{Position, PositionSource};
use budget_domain::repositories::PlaidItemRepository;
use budget_domain::retirement::{
    InvestmentAccountKind, InvestmentAccountProfile, InvestmentAccountProfileRepository,
    RetirementGoals, RetirementGoalsRepository,
};

use crate::error::ServiceError;

/// One investment account in the profile editor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvestmentAccountRow {
    /// The label the app shows for the account (the position label, or the
    /// account's name when it has no positions).
    pub label: String,
    /// The `accounts` row, when one exists. `None` = "no account record".
    pub account: Option<Account>,
    /// The saved profile, when there is one.
    pub profile: Option<InvestmentAccountProfile>,
    /// How many holdings carry this label.
    pub holdings: usize,
}

/// The editable part of an account profile, as the form submits it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileInput {
    /// The account the profile is for.
    pub account_id: AccountId,
    /// Kind, if chosen.
    pub kind: Option<InvestmentAccountKind>,
    /// Access age, if entered.
    pub access_age: Option<rust_decimal::Decimal>,
    /// Rule-of-55 flag, if answered.
    pub rule_of_55_eligible: Option<bool>,
    /// Notes.
    pub notes: Option<String>,
}

/// The goals and profile use cases.
pub struct RetirementGoalsService {
    goals: Arc<dyn RetirementGoalsRepository>,
    profiles: Arc<dyn InvestmentAccountProfileRepository>,
    accounts: Arc<dyn PlaidItemRepository>,
    positions: Arc<dyn PositionSource>,
}

impl RetirementGoalsService {
    /// Wire the service.
    #[must_use]
    pub fn new(
        goals: Arc<dyn RetirementGoalsRepository>,
        profiles: Arc<dyn InvestmentAccountProfileRepository>,
        accounts: Arc<dyn PlaidItemRepository>,
        positions: Arc<dyn PositionSource>,
    ) -> Self {
        Self {
            goals,
            profiles,
            accounts,
            positions,
        }
    }

    /// The user's goals; `None` before the first save.
    ///
    /// # Errors
    /// [`ServiceError`] on a persistence failure.
    pub async fn goals(&self, user_id: UserId) -> Result<Option<RetirementGoals>, ServiceError> {
        Ok(self.goals.find(user_id).await?)
    }

    /// Validate and save `goals` for `user_id` (the `user_id` field is
    /// overwritten with it), keeping the first save's `created_at`.
    ///
    /// # Errors
    /// [`ServiceError::Domain`] wrapping a [`ValidationError`] for a bad field,
    /// or a persistence failure.
    pub async fn save_goals(
        &self,
        user_id: UserId,
        mut goals: RetirementGoals,
        now: DateTime<Utc>,
    ) -> Result<RetirementGoals, ServiceError> {
        goals.validate().map_err(DomainError::from)?;
        let existing = self.goals.find(user_id).await?;
        goals.user_id = user_id;
        goals.created_at = existing.map_or(now, |g| g.created_at);
        goals.updated_at = now;
        self.goals.save(&goals).await?;
        Ok(goals)
    }

    /// Every investment account with its profile, sorted by label.
    ///
    /// # Errors
    /// [`ServiceError`] on a persistence failure.
    pub async fn investment_accounts(
        &self,
        user_id: UserId,
    ) -> Result<Vec<InvestmentAccountRow>, ServiceError> {
        // Three independent reads (ARCH-PARALLEL-INDEPENDENT-1).
        let (accounts, positions, profiles) = futures::try_join!(
            self.accounts.list_accounts(user_id),
            self.positions.positions_for_user(user_id),
            self.profiles.list_for_user(user_id),
        )?;
        Ok(investment_account_rows(&accounts, &positions, profiles))
    }

    /// Validate and save the profile for `input.account_id`, which must be one
    /// of `user_id`'s accounts.
    ///
    /// # Errors
    /// [`ServiceError::Domain`] with [`ValidationError`] for a bad field or an
    /// account the user does not own; a persistence failure otherwise.
    pub async fn save_profile(
        &self,
        user_id: UserId,
        input: ProfileInput,
        now: DateTime<Utc>,
    ) -> Result<InvestmentAccountProfile, ServiceError> {
        let (account, existing) = futures::try_join!(
            self.accounts.find_account(input.account_id),
            self.profiles.list_for_user(user_id),
        )?;
        if account.is_none_or(|a| a.user_id != user_id) {
            return Err(DomainError::from(ValidationError::Format {
                field: "account_id",
                reason: "no such account".to_owned(),
            })
            .into());
        }
        let previous = existing
            .into_iter()
            .find(|p| p.account_id == input.account_id);
        let profile = InvestmentAccountProfile {
            id: previous
                .as_ref()
                .map_or_else(InvestmentAccountProfileId::generate, |p| p.id),
            user_id,
            account_id: input.account_id,
            kind: input.kind,
            access_age: input.access_age,
            rule_of_55_eligible: input.rule_of_55_eligible,
            notes: input.notes,
            created_at: previous.map_or(now, |p| p.created_at),
            updated_at: now,
        };
        profile.validate().map_err(DomainError::from)?;
        self.profiles.save(&profile).await?;
        Ok(profile)
    }
}

/// Build the editor's rows: one per distinct position label (linked to its
/// `accounts` row when [`account_for_label`] finds one) plus one per
/// investment-type account no label reached. Sorted by label.
#[must_use]
pub fn investment_account_rows(
    accounts: &[Account],
    positions: &[Position],
    profiles: Vec<InvestmentAccountProfile>,
) -> Vec<InvestmentAccountRow> {
    let mut holdings_by_label: BTreeMap<&str, usize> = BTreeMap::new();
    for p in positions {
        *holdings_by_label.entry(p.account_label.trim()).or_insert(0) += 1;
    }
    let mut profile_by_account: BTreeMap<AccountId, InvestmentAccountProfile> =
        profiles.into_iter().map(|p| (p.account_id, p)).collect();

    let mut rows = Vec::new();
    let mut linked: BTreeSet<AccountId> = BTreeSet::new();
    for (label, holdings) in holdings_by_label {
        let account = account_for_label(label, accounts).cloned();
        if let Some(a) = &account {
            linked.insert(a.id);
        }
        rows.push(InvestmentAccountRow {
            label: label.to_owned(),
            profile: account
                .as_ref()
                .and_then(|a| profile_by_account.remove(&a.id)),
            account,
            holdings,
        });
    }
    for a in accounts
        .iter()
        .filter(|a| a.account_type == AccountType::Investment && !linked.contains(&a.id))
    {
        rows.push(InvestmentAccountRow {
            label: a.name.clone(),
            profile: profile_by_account.remove(&a.id),
            account: Some(a.clone()),
            holdings: 0,
        });
    }
    rows.sort_by(|x, y| x.label.cmp(&y.label));
    rows
}

#[cfg(test)]
pub(crate) mod tests;
