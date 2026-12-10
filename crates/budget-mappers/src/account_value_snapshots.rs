//! Mapper: `budget-entities::account_value_snapshots::Model` ↔
//! `budget-domain::account_snapshot::AccountValueSnapshot` (m0024). Total in
//! both directions.

use chrono::Utc;
use sea_orm::ActiveValue::Set;

use budget_domain::account_snapshot::{AccountValueBasis, AccountValueSnapshot};
use budget_domain::ids::{AccountId, AccountValueSnapshotId, UserId};
use budget_domain::money::Money;

use budget_entities::account_value_snapshots as e;

/// Entity enum → domain enum.
#[must_use]
pub const fn basis_to_domain(b: e::AccountValueBasis) -> AccountValueBasis {
    match b {
        e::AccountValueBasis::Reported => AccountValueBasis::Reported,
        e::AccountValueBasis::Estimated => AccountValueBasis::Estimated,
        e::AccountValueBasis::Partial => AccountValueBasis::Partial,
    }
}

/// Domain enum → entity enum.
#[must_use]
pub const fn basis_to_entity(b: AccountValueBasis) -> e::AccountValueBasis {
    match b {
        AccountValueBasis::Reported => e::AccountValueBasis::Reported,
        AccountValueBasis::Estimated => e::AccountValueBasis::Estimated,
        AccountValueBasis::Partial => e::AccountValueBasis::Partial,
    }
}

/// Row → domain.
#[must_use]
pub fn model_to_domain(m: e::Model) -> AccountValueSnapshot {
    AccountValueSnapshot {
        id: AccountValueSnapshotId::new(m.id),
        user_id: UserId::new(m.user_id),
        account_id: m.account_id.map(AccountId::new),
        account_label: m.account_label,
        snapshot_date: m.snapshot_date,
        value: Money::from_decimal(m.value),
        value_basis: basis_to_domain(m.value_basis),
        captured_at: m.captured_at.with_timezone(&Utc),
    }
}

/// Domain → `ActiveModel` for insert.
#[must_use]
pub fn domain_to_active_model(s: &AccountValueSnapshot) -> e::ActiveModel {
    e::ActiveModel {
        id: Set(s.id.value()),
        user_id: Set(s.user_id.value()),
        account_id: Set(s.account_id.map(|a| a.value())),
        account_label: Set(s.account_label.clone()),
        snapshot_date: Set(s.snapshot_date),
        value: Set(s.value.round_to_cents().as_decimal()),
        value_basis: Set(basis_to_entity(s.value_basis)),
        captured_at: Set(s.captured_at.fixed_offset()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_basis_maps_both_ways() {
        for b in [
            AccountValueBasis::Reported,
            AccountValueBasis::Estimated,
            AccountValueBasis::Partial,
        ] {
            assert_eq!(basis_to_domain(basis_to_entity(b)), b);
        }
    }
}
