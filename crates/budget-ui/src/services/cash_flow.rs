//! Server function for the Cash flow page (`/cash-flow`), gated by session
//! auth (`BUDGET-AUTH-GATE-1`).
//!
//! The calculation lives in [`budget_domain::cash_flow::build_cash_flow`]
//! (pure, unit-tested). This wrapper only:
//!
//! 1. makes sure the current month exists (the same lazy, idempotent call the
//!    ledger makes, `BUDGET-IDEMPOTENT-MONTH-INIT-1`);
//! 2. loads the four inputs in parallel, one query each
//!    (`ARCH-PARALLEL-INDEPENDENT-1`, `SQL-DB-NPLUSONE-1`): the month's
//!    transactions, the open pending rows, the account rows and the stored
//!    balances;
//! 3. pairs each checking/savings account with its stored balance using the
//!    same label rule the Plaid sync uses to update a balance in place
//!    ([`super::plaid_vault_sync::match_existing_label`]);
//! 4. maps the report to DTOs (`ARCH-API-DTOS-1`).
//!
//! A balance that pairs with no bank account is shown apart, under "Other cash
//! balances", and kept out of the totals: it may be a brokerage's cash or a
//! hand-entered figure, and the page does not guess which.

use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

use budget_domain::money::Money;

/// The whole Cash flow page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashFlowDto {
    /// "December 2026".
    pub month_label: String,
    /// Section 1: one row per bank account.
    pub accounts: Vec<CashAccountDto>,
    /// Section 1: the total row.
    pub totals: CashTotalsDto,
    /// Balances on file that belong to no bank account (not in the totals).
    pub other_balances: Vec<CashAccountDto>,
    /// Section 2: every line, money in first.
    pub lines: Vec<FlowLineDto>,
    /// Section 2: sum of money in (positive).
    pub money_in: Money,
    /// Section 2: sum of money out (positive).
    pub money_out: Money,
    /// Section 2: money in minus money out.
    pub net_change: Money,
    /// Posted rows this month with no account (left out of Section 2).
    pub rows_without_account: usize,
    /// Section 3.
    pub after_pending: AfterPendingDto,
    /// Whether the ledger can open filtered to a line's rows. It cannot yet,
    /// so each line lists its rows on this page instead.
    pub ledger_filter_supported: bool,
    /// Problems loading part of the page, in plain words.
    pub warnings: Vec<String>,
}

/// One bank account (or other balance) row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashAccountDto {
    /// The account's name on the page.
    pub label: String,
    /// Posted balance; `None` when none is on file.
    pub posted: Option<Money>,
    /// Pending money out not yet in the bank's balance (positive): what
    /// "after pending clears" subtracts.
    pub pending_out: Money,
    /// The listed pending rows' money out (positive), counted or not.
    pub pending_out_listed: Money,
    /// Pending money in (positive); shown, never counted.
    pub pending_in: Money,
    /// Available; `None` when no balance is on file.
    pub available: Option<Money>,
    /// `true` when `available` was computed here (posted minus pending out)
    /// rather than reported by the bank.
    pub available_computed: bool,
    /// Emergency-fund (reserved) account.
    pub reserved: bool,
    /// Last sync or import, home time zone ("Dec 10, 9:41 AM").
    pub last_synced: Option<String>,
    /// `false` when no account row is linked, so pending money is unknown.
    pub linked: bool,
}

/// The Section 1 total row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CashTotalsDto {
    /// Sum of posted balances.
    pub posted: Money,
    /// Sum of pending money out.
    pub pending_out: Money,
    /// Sum of pending money in (never counted).
    pub pending_in: Money,
    /// Sum of available figures.
    pub available: Money,
    /// Posted money in reserved accounts.
    pub reserved_posted: Money,
    /// Accounts with no balance on file.
    pub accounts_without_balance: usize,
}

/// One Section 2 line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowLineDto {
    /// Stable key (`income`, `card_payments`, …).
    pub key: String,
    /// The line's name.
    pub label: String,
    /// One-line explanation.
    pub hint: String,
    /// `true` for money in, `false` for money out.
    pub money_in: bool,
    /// `true` for an "Unclassified" line.
    pub unclassified: bool,
    /// Total (positive).
    pub total: Money,
    /// The rows behind the line.
    pub rows: Vec<FlowTxnDto>,
}

/// One transaction listed on the page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlowTxnDto {
    /// Transaction id.
    pub id: String,
    /// ISO `YYYY-MM-DD`.
    pub date: String,
    /// The ledger's name for it.
    pub name: String,
    /// Signed: negative = out.
    pub amount: Money,
    /// The account's name, when known.
    pub account: Option<String>,
}

/// Section 3.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AfterPendingDto {
    /// Posted balances (accounts with a balance on file).
    pub posted: Money,
    /// Pending money out on those accounts.
    pub pending_out: Money,
    /// Posted minus pending out. Pending inflows are never added.
    pub expected_cash: Money,
    /// The same, leaving out reserved accounts.
    pub expected_cash_excluding_reserved: Money,
    /// Whether any account is reserved (show the line above only then).
    pub has_reserved: bool,
    /// Pending inflows, "not counted until it posts".
    pub pending_inflows: Vec<FlowTxnDto>,
    /// Their sum, display only.
    pub pending_inflows_total: Money,
    /// Pending outflows with no account.
    pub unassigned_pending_out: Vec<FlowTxnDto>,
    /// Expected cash if those all come out of the bank accounts.
    pub expected_cash_if_unassigned_from_bank: Money,
}

/// The Cash flow page for the signed-in user, current month only.
///
/// # Errors
/// HTTP 401 without a session; HTTP 500 when the month or its transactions
/// cannot be loaded.
#[allow(clippy::unused_async)]
#[server]
pub async fn get_cash_flow() -> Result<CashFlowDto, ServerFnError> {
    server_impl::load().await
}

#[cfg(feature = "server")]
mod server_impl {
    use std::collections::{HashMap, HashSet};
    use std::sync::Arc;

    use chrono::{DateTime, Utc};
    use dioxus::prelude::ServerFnError;

    use budget_domain::account::Account;
    use budget_domain::cash_flow::{
        AvailableSource, CashAccount, CashAccountBalance, CashAccountRow, CashFlowReport, FlowLine,
        FlowTxn, build_cash_flow,
    };
    use budget_domain::enums::AccountType;
    use budget_domain::ids::{AccountId, UserId};
    use budget_domain::repositories::{CashBalanceRepository, PlaidItemRepository};
    use budget_domain::{DomainError, RepositoryError};

    use super::{
        AfterPendingDto, CashAccountDto, CashFlowDto, CashTotalsDto, FlowLineDto, FlowTxnDto,
    };
    use crate::server_state::{MonthViewState, PortfolioState, TriageState};
    use crate::services::gate::require_authed_user;
    use crate::services::plaid_vault_sync::match_existing_label;

    pub(super) async fn load() -> Result<CashFlowDto, ServerFnError> {
        let user = require_authed_user().await?;
        let month_view = MonthViewState::extract().await?;
        let accounts_repo = TriageState::extract().await.ok().and_then(|t| t.accounts);
        let balances_repo = PortfolioState::extract()
            .await
            .ok()
            .map(|p| p.balance_source);

        let month = month_view
            .lifecycle
            .ensure_current_month(user.id(), Utc::now())
            .await
            .map_err(|e| server_error(&e))?;

        let mut warnings = Vec::new();
        let (month_rows, open_pending, accounts, balances) = tokio::try_join!(
            month_view.transactions.list_for_month(month.id),
            month_view.transactions.list_open_pending_charges(user.id()),
            load_accounts(accounts_repo.as_ref(), user.id()),
            load_balances(balances_repo.as_ref(), user.id()),
        )
        .map_err(|e| server_error(&DomainError::Repository(e)))?;
        if accounts_repo.is_none() {
            warnings.push("Bank accounts are not wired on this server.".to_owned());
        }
        if balances_repo.is_none() {
            warnings.push(
                "Stored balances are not available on this server (they are kept by the \
                 Portfolio feature, which is not set up here), so posted balances and \
                 expected cash are blank. Money in and out and pending money below are \
                 still complete."
                    .to_owned(),
            );
        }

        let (bank_accounts, other_balances) = pair_accounts(&accounts, balances);
        let report = build_cash_flow(&bank_accounts, &month_rows, &open_pending);

        let names: HashMap<AccountId, String> =
            accounts.iter().map(|a| (a.id, account_name(a))).collect();
        Ok(to_dto(
            &report,
            &other_balances,
            &names,
            month_label(month.year, month.month),
            warnings,
        ))
    }

    async fn load_accounts(
        repo: Option<&Arc<dyn PlaidItemRepository>>,
        user_id: UserId,
    ) -> Result<Vec<Account>, RepositoryError> {
        match repo {
            Some(r) => r.list_accounts(user_id).await,
            None => Ok(Vec::new()),
        }
    }

    async fn load_balances(
        repo: Option<&Arc<dyn CashBalanceRepository>>,
        user_id: UserId,
    ) -> Result<Vec<CashAccountBalance>, RepositoryError> {
        match repo {
            Some(r) => r.list_account_balances(user_id).await,
            None => Ok(Vec::new()),
        }
    }

    fn is_bank(a: &Account) -> bool {
        matches!(a.account_type, AccountType::Checking | AccountType::Savings)
    }

    fn account_name(a: &Account) -> String {
        budget_domain::account::format_institution_mask_label(
            a.institution_name.as_deref(),
            a.account_mask.as_deref(),
        )
        .unwrap_or_else(|| a.name.clone())
    }

    /// The stored balance label an account row owns, by the Plaid sync's own
    /// in-place update rule (same institution, mask claimed among the masks
    /// at the same login).
    fn label_for(account: &Account, accounts: &[Account], labels: &[&str]) -> Option<String> {
        let institution = account.institution_name.as_deref()?;
        let siblings: Vec<&str> = accounts
            .iter()
            .filter(|o| match (o.plaid_item_id, account.plaid_item_id) {
                (Some(x), Some(y)) => x == y,
                _ => o.institution_name.as_deref() == Some(institution),
            })
            .filter_map(|o| o.account_mask.as_deref())
            .collect();
        match_existing_label(
            labels.iter().copied(),
            institution,
            account.account_mask.as_deref(),
            &siblings,
        )
    }

    /// Bank accounts with their balances, plus the balances no bank account
    /// claims. A balance that a card or investment account claims is not
    /// bank cash and is dropped.
    pub(super) fn pair_accounts(
        accounts: &[Account],
        balances: Vec<CashAccountBalance>,
    ) -> (Vec<CashAccount>, Vec<CashAccount>) {
        let labels: Vec<&str> = balances.iter().map(|b| b.account_label.as_str()).collect();
        let mut claimed: HashSet<String> = HashSet::new();
        let mut bank: Vec<(String, AccountId, Option<String>)> = Vec::new();
        for a in accounts {
            let label = label_for(a, accounts, &labels).filter(|l| !claimed.contains(l));
            if let Some(l) = &label {
                claimed.insert(l.clone());
            }
            if is_bank(a) {
                bank.push((account_name(a), a.id, label));
            }
        }
        let mut by_label: HashMap<String, CashAccountBalance> = balances
            .into_iter()
            .map(|b| (b.account_label.clone(), b))
            .collect();
        let bank_labels: HashSet<&String> =
            bank.iter().filter_map(|(_, _, l)| l.as_ref()).collect();
        let non_bank_claimed: HashSet<String> = claimed
            .iter()
            .filter(|l| !bank_labels.contains(l))
            .cloned()
            .collect();

        let mut bank_accounts: Vec<CashAccount> = bank
            .iter()
            .map(|(name, id, label)| CashAccount {
                label: label.clone().unwrap_or_else(|| name.clone()),
                account_id: Some(*id),
                balance: label.as_ref().and_then(|l| by_label.remove(l)),
            })
            .collect();
        bank_accounts.sort_by(|a, b| a.label.cmp(&b.label));

        let mut other: Vec<CashAccount> = by_label
            .into_values()
            .filter(|b| !non_bank_claimed.contains(&b.account_label))
            .map(|b| CashAccount {
                label: b.account_label.clone(),
                account_id: None,
                balance: Some(b),
            })
            .collect();
        other.sort_by(|a, b| a.label.cmp(&b.label));
        (bank_accounts, other)
    }

    fn month_label(year: i32, month: i32) -> String {
        u32::try_from(month)
            .ok()
            .and_then(|m| chrono::NaiveDate::from_ymd_opt(year, m, 1))
            .map_or_else(
                || format!("{year}-{month:02}"),
                |d| d.format("%B %Y").to_string(),
            )
    }

    /// A last-sync time in the home time zone (`America/New_York`, D2,
    /// `UI-UTC-DATES-1`: the zone is pinned, never the browser's).
    fn fmt_synced(at: DateTime<Utc>) -> String {
        at.with_timezone(&chrono_tz::America::New_York)
            .format("%b %-d, %-I:%M %p")
            .to_string()
    }

    fn account_dto(r: &CashAccountRow) -> CashAccountDto {
        CashAccountDto {
            label: r.label.clone(),
            posted: r.posted,
            pending_out: r.pending_out,
            pending_out_listed: r.pending_out_listed,
            pending_in: r.pending_in,
            available: r.available,
            available_computed: r.available_source == Some(AvailableSource::Computed),
            reserved: r.reserved,
            last_synced: r.last_synced.map(fmt_synced),
            linked: r.account_id.is_some(),
        }
    }

    fn txn_dto(t: &FlowTxn, names: &HashMap<AccountId, String>) -> FlowTxnDto {
        FlowTxnDto {
            id: t.id.to_string(),
            date: t.date.to_string(),
            name: t.name.clone(),
            amount: t.amount,
            account: t.account_id.and_then(|id| names.get(&id).cloned()),
        }
    }

    fn line_text(line: FlowLine) -> (&'static str, &'static str, &'static str) {
        match line {
            FlowLine::Income => ("income", "Income", "Posted deposits marked as income"),
            FlowLine::Refunds => ("refunds", "Refunds", "Money back on a purchase"),
            FlowLine::TransfersIn => ("transfers_in", "Transfers in", "From your other accounts"),
            FlowLine::HeldIn => (
                "held_in",
                "Held money in",
                "Received for someone else; not income",
            ),
            FlowLine::UnclassifiedIn => (
                "unclassified_in",
                "Unclassified in",
                "Not triaged yet; classify it on Pending",
            ),
            FlowLine::Spending => (
                "spending",
                "Spending",
                "Purchases from the bank account; card payments are not in here",
            ),
            FlowLine::CardPayments => (
                "card_payments",
                "Card payments",
                "Cash leaving to pay a card; not spending, the purchases were counted when made",
            ),
            FlowLine::TransfersOut => (
                "transfers_out",
                "Transfers out",
                "To savings, investments or other accounts (and card payments the bank gave no category)",
            ),
            FlowLine::HeldOut => (
                "held_out",
                "Held money out",
                "Paid back or passed on; not spending",
            ),
            FlowLine::UnclassifiedOut => (
                "unclassified_out",
                "Unclassified out",
                "Not triaged yet; classify it on Pending",
            ),
        }
    }

    fn to_dto(
        report: &CashFlowReport,
        other: &[CashAccount],
        names: &HashMap<AccountId, String>,
        month_label: String,
        warnings: Vec<String>,
    ) -> CashFlowDto {
        let other_report = build_cash_flow(other, &[], &[]);
        let ap = &report.after_pending;
        CashFlowDto {
            month_label,
            accounts: report.accounts.iter().map(account_dto).collect(),
            totals: CashTotalsDto {
                posted: report.totals.posted,
                pending_out: report.totals.pending_out,
                pending_in: report.totals.pending_in,
                available: report.totals.available,
                reserved_posted: report.totals.reserved_posted,
                accounts_without_balance: report.totals.accounts_without_balance,
            },
            other_balances: other_report.accounts.iter().map(account_dto).collect(),
            lines: report
                .month
                .lines
                .iter()
                .map(|l| {
                    let (key, label, hint) = line_text(l.line);
                    FlowLineDto {
                        key: key.to_owned(),
                        label: label.to_owned(),
                        hint: hint.to_owned(),
                        money_in: l.line.direction() == budget_domain::cash_flow::FlowDirection::In,
                        unclassified: matches!(
                            l.line,
                            FlowLine::UnclassifiedIn | FlowLine::UnclassifiedOut
                        ),
                        total: l.total,
                        rows: l.transactions.iter().map(|t| txn_dto(t, names)).collect(),
                    }
                })
                .collect(),
            money_in: report.month.money_in,
            money_out: report.month.money_out,
            net_change: report.month.net_change,
            rows_without_account: report.month.rows_without_account,
            after_pending: AfterPendingDto {
                posted: ap.posted,
                pending_out: ap.pending_out,
                expected_cash: ap.expected_cash,
                expected_cash_excluding_reserved: ap.expected_cash_excluding_reserved,
                has_reserved: report.accounts.iter().any(|a| a.reserved),
                pending_inflows: ap
                    .pending_inflows
                    .iter()
                    .map(|t| txn_dto(t, names))
                    .collect(),
                pending_inflows_total: ap.pending_inflows_total,
                unassigned_pending_out: ap
                    .unassigned_pending_out
                    .iter()
                    .map(|t| txn_dto(t, names))
                    .collect(),
                expected_cash_if_unassigned_from_bank: ap.expected_cash_if_unassigned_from_bank,
            },
            ledger_filter_supported: false,
            warnings,
        }
    }

    fn server_error(e: &DomainError) -> ServerFnError {
        ServerFnError::ServerError {
            message: e.to_string(),
            code: 500,
            details: None,
        }
    }

    #[cfg(test)]
    mod tests {
        #![allow(clippy::unwrap_used, clippy::expect_used)]

        use chrono::TimeZone;

        use super::*;
        use budget_domain::ids::{PlaidItemId, UserId};
        use budget_domain::money::Money;

        fn account(name: &str, ty: AccountType, mask: &str, item: PlaidItemId) -> Account {
            Account {
                id: AccountId::generate(),
                user_id: UserId::generate(),
                name: name.to_owned(),
                account_type: ty,
                plaid_account_id: None,
                plaid_item_id: Some(item),
                institution_name: Some("Demo Bank".to_owned()),
                account_mask: Some(mask.to_owned()),
            }
        }

        fn bal(label: &str, reserved: bool) -> CashAccountBalance {
            CashAccountBalance {
                account_label: label.to_owned(),
                posted: Money::from_minor(10_000),
                bank_available: None,
                reserved,
                updated_at: Utc.with_ymd_and_hms(2026, 12, 10, 14, 41, 0).unwrap(),
            }
        }

        #[test]
        fn balances_pair_with_bank_accounts_and_the_rest_are_kept_apart() {
            let item = PlaidItemId::generate();
            let accounts = vec![
                account("Checking", AccountType::Checking, "0001", item),
                account("Savings", AccountType::Savings, "0002", item),
                account("Card", AccountType::Credit, "0003", item),
            ];
            let balances = vec![
                bal("Demo Bank ••••0001", false),
                // A CSV-era 3-digit mask still pairs by the sync's own rule.
                bal("Demo Bank ••••002", true),
                bal("Demo Bank ••••0003", false),
                bal("Brokerage cash", false),
            ];
            let (bank, other) = pair_accounts(&accounts, balances);

            assert_eq!(bank.len(), 2);
            assert_eq!(bank[0].label, "Demo Bank ••••0001");
            assert_eq!(bank[0].account_id, Some(accounts[0].id));
            assert!(bank[0].balance.is_some());
            assert_eq!(bank[1].label, "Demo Bank ••••002");
            assert!(bank[1].balance.as_ref().unwrap().reserved);

            let other_labels: Vec<&str> = other.iter().map(|o| o.label.as_str()).collect();
            assert_eq!(
                other_labels,
                vec!["Brokerage cash"],
                "the card's balance is not bank cash; the unknown one is kept apart"
            );
        }

        #[test]
        fn a_bank_account_without_a_balance_is_still_listed() {
            let item = PlaidItemId::generate();
            let accounts = vec![account("Checking", AccountType::Checking, "0001", item)];
            let (bank, other) = pair_accounts(&accounts, Vec::new());
            assert_eq!(bank.len(), 1);
            assert_eq!(bank[0].label, "Demo Bank ••••0001");
            assert!(bank[0].balance.is_none());
            assert!(other.is_empty());
        }

        #[test]
        fn sync_time_is_shown_in_the_home_time_zone() {
            let at = Utc.with_ymd_and_hms(2026, 12, 10, 14, 41, 0).unwrap();
            assert_eq!(fmt_synced(at), "Dec 10, 9:41 AM");
            assert_eq!(month_label(2026, 12), "December 2026");
        }
    }
}
