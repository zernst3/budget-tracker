//! Mapper: `budget-entities::investment_account_profiles::Model` ↔
//! `budget-domain::retirement::InvestmentAccountProfile` (m0023). Total in both
//! directions; the pg-enum maps one-to-one onto the domain enum.

use chrono::Utc;
use sea_orm::ActiveValue::Set;

use budget_domain::ids::{AccountId, InvestmentAccountProfileId, UserId};
use budget_domain::retirement::{InvestmentAccountKind, InvestmentAccountProfile};

use budget_entities::investment_account_profiles as e;

const fn kind_to_domain(k: e::InvestmentAccountKind) -> InvestmentAccountKind {
    match k {
        e::InvestmentAccountKind::Taxable => InvestmentAccountKind::Taxable,
        e::InvestmentAccountKind::Traditional401k => InvestmentAccountKind::Traditional401k,
        e::InvestmentAccountKind::TraditionalIra => InvestmentAccountKind::TraditionalIra,
        e::InvestmentAccountKind::Roth401k => InvestmentAccountKind::Roth401k,
        e::InvestmentAccountKind::RothIra => InvestmentAccountKind::RothIra,
        e::InvestmentAccountKind::Hsa => InvestmentAccountKind::Hsa,
        e::InvestmentAccountKind::Other => InvestmentAccountKind::Other,
    }
}

const fn kind_to_entity(k: InvestmentAccountKind) -> e::InvestmentAccountKind {
    match k {
        InvestmentAccountKind::Taxable => e::InvestmentAccountKind::Taxable,
        InvestmentAccountKind::Traditional401k => e::InvestmentAccountKind::Traditional401k,
        InvestmentAccountKind::TraditionalIra => e::InvestmentAccountKind::TraditionalIra,
        InvestmentAccountKind::Roth401k => e::InvestmentAccountKind::Roth401k,
        InvestmentAccountKind::RothIra => e::InvestmentAccountKind::RothIra,
        InvestmentAccountKind::Hsa => e::InvestmentAccountKind::Hsa,
        InvestmentAccountKind::Other => e::InvestmentAccountKind::Other,
    }
}

/// Row → domain.
#[must_use]
pub fn model_to_domain(m: e::Model) -> InvestmentAccountProfile {
    InvestmentAccountProfile {
        id: InvestmentAccountProfileId::new(m.id),
        user_id: UserId::new(m.user_id),
        account_id: AccountId::new(m.account_id),
        kind: m.kind.map(kind_to_domain),
        access_age: m.access_age,
        rule_of_55_eligible: m.rule_of_55_eligible,
        notes: m.notes,
        created_at: m.created_at.with_timezone(&Utc),
        updated_at: m.updated_at.with_timezone(&Utc),
    }
}

/// Domain → `ActiveModel` for insert or update.
#[must_use]
pub fn domain_to_active_model(p: &InvestmentAccountProfile) -> e::ActiveModel {
    e::ActiveModel {
        id: Set(p.id.value()),
        user_id: Set(p.user_id.value()),
        account_id: Set(p.account_id.value()),
        kind: Set(p.kind.map(kind_to_entity)),
        access_age: Set(p.access_age),
        rule_of_55_eligible: Set(p.rule_of_55_eligible),
        notes: Set(p.notes.clone()),
        created_at: Set(p.created_at.fixed_offset()),
        updated_at: Set(p.updated_at.fixed_offset()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_maps_both_ways() {
        for k in InvestmentAccountKind::ALL {
            assert_eq!(kind_to_domain(kind_to_entity(k)), k);
        }
    }
}
