//! Bridge years: which accounts can be drawn at a given retirement age, before
//! the usual 59½ (`docs/PORTFOLIO_REVIEW_REDESIGN.md` §3).
//!
//! Classification uses only what the owner entered on each account's profile
//! (`investment_account_profiles`). Nothing is assumed:
//!
//! - **Taxable** brokerage: reachable at any age.
//! - **Roth** 401(k) / IRA: *partly* reachable. Contributions can be taken
//!   out, earnings generally cannot; the app does not know the split, so it
//!   says "partly" and never puts a number on it.
//! - **Traditional 401(k)**: reachable at the retirement age when the owner
//!   marked it rule-of-55 eligible AND the age is 55 or more; otherwise by
//!   the access age entered.
//! - **Traditional IRA, HSA, other**: by the access age entered.
//! - An account with no `accounts` record, no profile, no kind, or (where
//!   the kind needs one) no access age is **unknown access**, never assumed
//!   reachable or locked.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::retirement::InvestmentAccountKind;

/// The youngest age the rule of 55 can apply at.
const RULE_OF_55_AGE: i32 = 55;

/// What the owner has said about one account's access.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AccountProfileState {
    /// The app knows the account only by its holdings' label; no `accounts`
    /// row exists, so no profile can be saved for it yet.
    NoAccountRecord,
    /// An `accounts` row exists but no profile has been saved.
    NoProfile,
    /// The saved profile.
    Profile {
        /// Kind, if set.
        kind: Option<InvestmentAccountKind>,
        /// Penalty-free access age (59.5 = 59½), if set.
        access_age: Option<Decimal>,
        /// Rule-of-55 answer, if given.
        rule_of_55_eligible: Option<bool>,
    },
}

/// Why an account is reachable at the age.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReachableBecause {
    /// A taxable account: any age.
    Taxable,
    /// A 401(k) marked rule-of-55 eligible, retiring at 55 or later.
    RuleOf55,
    /// The access age entered is at or below the retirement age.
    AccessAge(Decimal),
}

/// Why an account's access is unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnknownBecause {
    /// No `accounts` row for the label.
    NoAccountRecord,
    /// No profile saved.
    NoProfile,
    /// The profile has no kind.
    NoKind,
    /// The kind needs an access age and none was entered.
    NoAccessAge,
}

/// One account's access at one retirement age.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Access {
    /// Can be drawn at the age.
    Reachable(ReachableBecause),
    /// A Roth account: contributions yes, earnings generally not; split
    /// unknown.
    Partly,
    /// Not reachable until the access age shown.
    Locked(Decimal),
    /// Not enough information to say.
    Unknown(UnknownBecause),
}

impl Access {
    /// What the owner (and the AI review) reads.
    #[must_use]
    pub fn describe(self) -> String {
        match self {
            Self::Reachable(ReachableBecause::Taxable) => "Reachable (taxable)".to_owned(),
            Self::Reachable(ReachableBecause::RuleOf55) => "Reachable (rule of 55)".to_owned(),
            Self::Reachable(ReachableBecause::AccessAge(age)) => {
                format!("Reachable (access age {})", age.normalize())
            }
            Self::Partly => {
                "Partly (Roth: contributions yes, earnings generally not; split unknown)".to_owned()
            }
            Self::Locked(age) => format!("Locked until {}", age.normalize()),
            Self::Unknown(why) => format!(
                "Unknown access ({})",
                match why {
                    UnknownBecause::NoAccountRecord => "no account record",
                    UnknownBecause::NoProfile => "no profile saved",
                    UnknownBecause::NoKind => "no kind set",
                    UnknownBecause::NoAccessAge => "no access age set",
                }
            ),
        }
    }
}

/// Classify one account at `retirement_age` from what the owner entered.
#[must_use]
pub fn access_at(profile: AccountProfileState, retirement_age: i32) -> Access {
    let (kind, access_age, rule_of_55) = match profile {
        AccountProfileState::NoAccountRecord => {
            return Access::Unknown(UnknownBecause::NoAccountRecord);
        }
        AccountProfileState::NoProfile => return Access::Unknown(UnknownBecause::NoProfile),
        AccountProfileState::Profile {
            kind,
            access_age,
            rule_of_55_eligible,
        } => (kind, access_age, rule_of_55_eligible),
    };
    let Some(kind) = kind else {
        return Access::Unknown(UnknownBecause::NoKind);
    };
    match kind {
        InvestmentAccountKind::Taxable => Access::Reachable(ReachableBecause::Taxable),
        InvestmentAccountKind::Roth401k | InvestmentAccountKind::RothIra => Access::Partly,
        InvestmentAccountKind::Traditional401k
            if rule_of_55 == Some(true) && retirement_age >= RULE_OF_55_AGE =>
        {
            Access::Reachable(ReachableBecause::RuleOf55)
        }
        InvestmentAccountKind::Traditional401k
        | InvestmentAccountKind::TraditionalIra
        | InvestmentAccountKind::Hsa
        | InvestmentAccountKind::Other => by_access_age(access_age, retirement_age),
    }
}

fn by_access_age(access_age: Option<Decimal>, retirement_age: i32) -> Access {
    match access_age {
        None => Access::Unknown(UnknownBecause::NoAccessAge),
        Some(a) if a <= Decimal::from(retirement_age) => {
            Access::Reachable(ReachableBecause::AccessAge(a))
        }
        Some(a) => Access::Locked(a),
    }
}
