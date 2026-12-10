//! Mapper: `budget-entities::cash_balances::Model` ↔ `budget-domain::portfolio::CashBalance`.
//!
//! The domain [`CashBalance`] is a thin value (no `id`, no `user_id`, no
//! timestamps): those columns are persistence concerns supplied at write time,
//! not part of the domain shape. So:
//!   - [`model_to_domain`] projects the entity down to the three domain fields
//!     (`account_label`, `balance`, `reserved`), dropping the persistence
//!     columns. Total — no validated newtypes on `CashBalance` — but returns
//!     `Result` for a uniform mapper signature (`MAPPER-1`).
//!   - [`to_active_model`] takes the persistence context (`id`, `user_id`, `now`)
//!     explicitly alongside the domain value, plus the bank's `available`
//!     figure (m0025), which is `None` for every write that does not come
//!     straight from a bank balance fetch.
//!   - [`model_to_account_balance`] projects the full row (including
//!     `available` and `updated_at`) into the Cash flow page's
//!     [`CashAccountBalance`] (`RUST-SEAORM-PROJECTION-TYPES-1`).
//!
//! Conversions:
//!   - `balance`: `Decimal` → `Money::from_decimal` / `.as_decimal()` (`BUDGET-MONEY-1`)
//!   - `reserved`: `bool` — pass through (`BUDGET-CASH-1`)
//!   - `created_at / updated_at`: `DateTimeWithTimeZone` (`now.into()` going out)

use chrono::{DateTime, Utc};
use sea_orm::ActiveValue::Set;

use budget_domain::cash_flow::CashAccountBalance;
use budget_domain::ids::UserId;
use budget_domain::money::Money;
use budget_domain::portfolio::CashBalance;

use budget_entities::cash_balances;

use crate::MapperError;

/// Translate a stored `cash_balances` [`cash_balances::Model`] into a domain
/// [`CashBalance`], dropping the persistence-only columns (`id`, `user_id`,
/// timestamps).
///
/// Total — no validated newtypes on `CashBalance`.
///
/// # Errors
/// Currently infallible; returns `Result` for a uniform mapper signature
/// (`MAPPER-1`).
pub fn model_to_domain(m: cash_balances::Model) -> Result<CashBalance, MapperError> {
    Ok(CashBalance {
        account_label: m.account_label,
        balance: Money::from_decimal(m.balance),
        reserved: m.reserved,
    })
}

/// Translate a stored `cash_balances` row into the Cash flow page's
/// [`CashAccountBalance`] projection: the domain triple plus the bank's
/// `available` figure and the time the row was last written (UTC,
/// `ARCH-UTC-TIMESTAMPS-1`).
#[must_use]
pub fn model_to_account_balance(m: cash_balances::Model) -> CashAccountBalance {
    CashAccountBalance {
        account_label: m.account_label,
        posted: Money::from_decimal(m.balance),
        bank_available: m.available.map(Money::from_decimal),
        reserved: m.reserved,
        updated_at: m.updated_at.with_timezone(&Utc),
    }
}

/// Translate a domain [`CashBalance`] into a `cash_balances`
/// [`cash_balances::ActiveModel`], supplying the persistence context (`id`,
/// `user_id`, `now`) the domain value does not carry.
///
/// `available` is the bank's own figure from the same fetch as `v.balance`
/// (m0025). Every other writer passes `None`: an "available" left over from an
/// earlier fetch would no longer belong to the new balance.
#[must_use]
pub fn to_active_model(
    id: uuid::Uuid,
    user_id: UserId,
    v: &CashBalance,
    available: Option<Money>,
    now: DateTime<Utc>,
) -> cash_balances::ActiveModel {
    cash_balances::ActiveModel {
        id: Set(id),
        user_id: Set(user_id.value()),
        account_label: Set(v.account_label.clone()),
        balance: Set(v.balance.as_decimal()),
        reserved: Set(v.reserved),
        available: Set(available.map(|a| a.as_decimal())),
        created_at: Set(now.into()),
        updated_at: Set(now.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use rust_decimal::Decimal;
    use uuid::Uuid;

    fn sample_model(reserved: bool) -> cash_balances::Model {
        let ts = Utc
            .with_ymd_and_hms(2026, 6, 10, 12, 0, 0)
            .single()
            .unwrap_or_else(Utc::now);
        cash_balances::Model {
            id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            account_label: "Emergency Fund".to_owned(),
            balance: Decimal::new(500_000, 2),
            reserved,
            available: None,
            created_at: ts.into(),
            updated_at: ts.into(),
        }
    }

    #[test]
    fn reserved_balance_round_trips() {
        let m = sample_model(true);
        let domain = model_to_domain(m).unwrap_or_else(|_| unreachable!());
        assert_eq!(domain.account_label, "Emergency Fund");
        assert_eq!(domain.balance, Money::from_minor(500_000));
        assert!(domain.reserved);

        let now = Utc
            .with_ymd_and_hms(2026, 6, 11, 0, 0, 0)
            .single()
            .unwrap_or_else(Utc::now);
        let id = Uuid::new_v4();
        let user_id = UserId::generate();
        let am = to_active_model(id, user_id, &domain, None, now);
        assert_eq!(am.balance, Set(Decimal::new(500_000, 2)));
        assert_eq!(am.reserved, Set(true));
        assert_eq!(
            am.available,
            Set(None),
            "a non-bank write carries no available"
        );
        assert_eq!(am.id, Set(id));
        assert_eq!(am.user_id, Set(user_id.value()));
    }

    #[test]
    fn non_reserved_balance_maps_correctly() {
        let m = sample_model(false);
        let domain = model_to_domain(m).unwrap_or_else(|_| unreachable!());
        assert!(!domain.reserved);
        let now = Utc::now();
        let am = to_active_model(Uuid::new_v4(), UserId::generate(), &domain, None, now);
        assert_eq!(am.reserved, Set(false));
    }

    #[test]
    fn bank_available_is_written_and_read_back() {
        let domain = model_to_domain(sample_model(false)).unwrap_or_else(|_| unreachable!());
        let am = to_active_model(
            Uuid::new_v4(),
            UserId::generate(),
            &domain,
            Some(Money::from_minor(450_000)),
            Utc::now(),
        );
        assert_eq!(am.available, Set(Some(Decimal::new(450_000, 2))));

        let mut stored = sample_model(true);
        stored.available = Some(Decimal::new(450_000, 2));
        let view = model_to_account_balance(stored.clone());
        assert_eq!(view.posted, Money::from_minor(500_000));
        assert_eq!(view.bank_available, Some(Money::from_minor(450_000)));
        assert!(view.reserved);
        assert_eq!(view.updated_at, stored.updated_at.with_timezone(&Utc));

        stored.available = None;
        assert_eq!(model_to_account_balance(stored).bank_available, None);
    }
}
