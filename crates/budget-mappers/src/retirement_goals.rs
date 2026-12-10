//! Mapper: `budget-entities::retirement_goals::Model` ↔
//! `budget-domain::retirement::RetirementGoals` (m0022). Total in both
//! directions: ranges are flattened into `_low` / `_high` columns, and money
//! is exact `NUMERIC` (`BUDGET-MONEY-1`).

use chrono::Utc;
use sea_orm::ActiveValue::Set;

use budget_domain::ids::UserId;
use budget_domain::money::Money;
use budget_domain::retirement::{EmployerMatch, OptionalRange, OtherIncome, RetirementGoals};

use budget_entities::retirement_goals as e;

/// Row → domain.
#[must_use]
pub fn model_to_domain(m: e::Model) -> RetirementGoals {
    let money = |d: Option<rust_decimal::Decimal>| d.map(Money::from_decimal);
    RetirementGoals {
        user_id: UserId::new(m.user_id),
        birth_year: m.birth_year,
        retirement_age: OptionalRange::new(m.retirement_age_low, m.retirement_age_high),
        target_monthly_spending: OptionalRange::new(
            money(m.target_monthly_spending_low),
            money(m.target_monthly_spending_high),
        ),
        spending_base_year: m.spending_base_year,
        inflation_pct: m.inflation_pct,
        nominal_return_pct: OptionalRange::new(m.nominal_return_low_pct, m.nominal_return_high_pct),
        withdrawal_rate_pct: OptionalRange::new(
            m.withdrawal_rate_low_pct,
            m.withdrawal_rate_high_pct,
        ),
        retirement_tax_rate_pct: m.retirement_tax_rate_pct,
        employer_match: EmployerMatch {
            text: m.employer_match_text,
            match_pct: m.employer_match_pct,
            cap_pct: m.employer_match_cap_pct,
        },
        social_security: OtherIncome {
            include: m.include_social_security,
            monthly: money(m.social_security_monthly),
        },
        pension: OtherIncome {
            include: m.include_pension,
            monthly: money(m.pension_monthly),
        },
        partner_income: OtherIncome {
            include: m.include_partner_income,
            monthly: money(m.partner_income_monthly),
        },
        target_allocation: m.target_allocation,
        standing_rules: m.standing_rules,
        created_at: m.created_at.with_timezone(&Utc),
        updated_at: m.updated_at.with_timezone(&Utc),
    }
}

/// Domain → `ActiveModel` for insert or update.
#[must_use]
pub fn domain_to_active_model(g: &RetirementGoals) -> e::ActiveModel {
    let dec = |m: Option<Money>| m.map(|v| v.as_decimal());
    e::ActiveModel {
        user_id: Set(g.user_id.value()),
        birth_year: Set(g.birth_year),
        retirement_age_low: Set(g.retirement_age.low),
        retirement_age_high: Set(g.retirement_age.high),
        target_monthly_spending_low: Set(dec(g.target_monthly_spending.low)),
        target_monthly_spending_high: Set(dec(g.target_monthly_spending.high)),
        spending_base_year: Set(g.spending_base_year),
        inflation_pct: Set(g.inflation_pct),
        nominal_return_low_pct: Set(g.nominal_return_pct.low),
        nominal_return_high_pct: Set(g.nominal_return_pct.high),
        withdrawal_rate_low_pct: Set(g.withdrawal_rate_pct.low),
        withdrawal_rate_high_pct: Set(g.withdrawal_rate_pct.high),
        retirement_tax_rate_pct: Set(g.retirement_tax_rate_pct),
        employer_match_text: Set(g.employer_match.text.clone()),
        employer_match_pct: Set(g.employer_match.match_pct),
        employer_match_cap_pct: Set(g.employer_match.cap_pct),
        include_social_security: Set(g.social_security.include),
        social_security_monthly: Set(dec(g.social_security.monthly)),
        include_pension: Set(g.pension.include),
        pension_monthly: Set(dec(g.pension.monthly)),
        include_partner_income: Set(g.partner_income.include),
        partner_income_monthly: Set(dec(g.partner_income.monthly)),
        target_allocation: Set(g.target_allocation.clone()),
        standing_rules: Set(g.standing_rules.clone()),
        created_at: Set(g.created_at.fixed_offset()),
        updated_at: Set(g.updated_at.fixed_offset()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use rust_decimal::Decimal;
    use sea_orm::ActiveValue;

    #[test]
    fn a_full_profile_round_trips() {
        let now = Utc::now();
        let mut g = RetirementGoals::empty(UserId::generate(), now);
        g.birth_year = Some(1985);
        g.retirement_age = OptionalRange::new(Some(50), Some(55));
        g.target_monthly_spending = OptionalRange::new(
            Some(Money::from_major(8_000)),
            Some(Money::from_major(10_000)),
        );
        g.withdrawal_rate_pct =
            OptionalRange::new(Some(Decimal::new(5, 0)), Some(Decimal::new(6, 0)));
        g.pension = OtherIncome {
            include: Some(false),
            monthly: None,
        };
        g.standing_rules = Some("rule".to_owned());

        let am = domain_to_active_model(&g);
        let model = e::Model {
            user_id: unwrap(am.user_id),
            birth_year: unwrap(am.birth_year),
            retirement_age_low: unwrap(am.retirement_age_low),
            retirement_age_high: unwrap(am.retirement_age_high),
            target_monthly_spending_low: unwrap(am.target_monthly_spending_low),
            target_monthly_spending_high: unwrap(am.target_monthly_spending_high),
            spending_base_year: unwrap(am.spending_base_year),
            inflation_pct: unwrap(am.inflation_pct),
            nominal_return_low_pct: unwrap(am.nominal_return_low_pct),
            nominal_return_high_pct: unwrap(am.nominal_return_high_pct),
            withdrawal_rate_low_pct: unwrap(am.withdrawal_rate_low_pct),
            withdrawal_rate_high_pct: unwrap(am.withdrawal_rate_high_pct),
            retirement_tax_rate_pct: unwrap(am.retirement_tax_rate_pct),
            employer_match_text: unwrap(am.employer_match_text),
            employer_match_pct: unwrap(am.employer_match_pct),
            employer_match_cap_pct: unwrap(am.employer_match_cap_pct),
            include_social_security: unwrap(am.include_social_security),
            social_security_monthly: unwrap(am.social_security_monthly),
            include_pension: unwrap(am.include_pension),
            pension_monthly: unwrap(am.pension_monthly),
            include_partner_income: unwrap(am.include_partner_income),
            partner_income_monthly: unwrap(am.partner_income_monthly),
            target_allocation: unwrap(am.target_allocation),
            standing_rules: unwrap(am.standing_rules),
            created_at: unwrap(am.created_at),
            updated_at: unwrap(am.updated_at),
        };
        assert_eq!(model_to_domain(model), g);
    }

    fn unwrap<T: Into<sea_orm::Value>>(v: ActiveValue<T>) -> T {
        match v {
            ActiveValue::Set(x) | ActiveValue::Unchanged(x) => x,
            ActiveValue::NotSet => panic_not_set(),
        }
    }

    #[allow(clippy::panic)]
    fn panic_not_set() -> ! {
        panic!("every column is Set by the mapper")
    }
}
