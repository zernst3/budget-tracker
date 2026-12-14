//! Which tables and columns the spreadsheet backup exports, and which it
//! deliberately leaves out (backlog item 10).
//!
//! Every table in the schema must appear in exactly one of [`EXPORTED_TABLES`]
//! or [`EXCLUDED_TABLES`], and every column of an exported table in exactly one
//! of its `columns` list or [`EXCLUDED_COLUMNS`]. The tests in
//! `super::tests` (migration scan, always on) and
//! `tests/data_export_live.rs` (live `information_schema`, gated on
//! `DATABASE_URL`) fail when a new table or column appears that nobody has
//! classified, so a new secret can never slip into the backup by default and a
//! new data table can never silently drop out of it.
//!
//! Column lists mirror the migrations in `crates/budget-migration/src`
//! (`m0001_genesis_schema.rs` through `m0021_transaction_local_name.rs`).

/// How a column is read from Postgres and written to the workbook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColumnKind {
    /// Read as text: `TEXT`, `VARCHAR`, `UUID`, Postgres enums and `JSONB` are
    /// cast with `::text` in the `SELECT`.
    Text,
    /// `INTEGER` / `BIGINT`, cast with `::bigint`.
    Integer,
    /// A money amount (`NUMERIC`), read exactly as a `Decimal`.
    Money,
    /// A non-money exact quantity (share counts, unit prices), read as a `Decimal`.
    Quantity,
    /// `BOOLEAN`.
    Bool,
    /// `DATE`.
    Date,
    /// `TIMESTAMPTZ`.
    Timestamp,
}

/// One exported column.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ExportColumn {
    /// The column name (also the sheet header).
    pub(crate) name: &'static str,
    /// How it is read and written.
    pub(crate) kind: ColumnKind,
}

/// How an exported table's rows are limited to the signed-in user
/// (`BUDGET-AUTH-GATE-1`: every query is scoped to `user_id`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UserScope {
    /// The table has its own `user_id` column.
    UserIdColumn,
    /// The `users` table itself: `id = user`.
    OwnRow,
    /// `categories`: owned through `budget_id -> budgets.user_id`.
    ThroughBudget,
}

/// One exported table: one worksheet.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ExportTable {
    /// Table name; also the worksheet name (at most 31 characters, an Excel limit).
    pub(crate) name: &'static str,
    /// How rows are limited to the signed-in user.
    pub(crate) scope: UserScope,
    /// `ORDER BY` columns, so the same data always produces the same sheet.
    pub(crate) order_by: &'static [&'static str],
    /// Exported columns, in sheet order.
    pub(crate) columns: &'static [ExportColumn],
}

const fn col(name: &'static str, kind: ColumnKind) -> ExportColumn {
    ExportColumn { name, kind }
}

use ColumnKind::{Bool, Date, Integer, Money, Quantity, Text, Timestamp};

/// Every exported table, in worksheet order.
pub(crate) const EXPORTED_TABLES: &[ExportTable] = &[
    ExportTable {
        name: "users",
        scope: UserScope::OwnRow,
        order_by: &["id"],
        // password_hash and totp_secret are excluded (EXCLUDED_COLUMNS).
        columns: &[
            col("id", Text),
            col("email", Text),
            col("tracking_start_date", Date),
            col("created_at", Timestamp),
            col("ledger_plaid_mode", Bool),
            col("portfolio_plaid_mode", Bool),
            col("ledger_plaid_since", Date),
        ],
    },
    ExportTable {
        name: "budgets",
        scope: UserScope::UserIdColumn,
        order_by: &["effective_from", "id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("name", Text),
            col("effective_from", Date),
            col("effective_to", Date),
            col("created_at", Timestamp),
        ],
    },
    ExportTable {
        name: "categories",
        scope: UserScope::ThroughBudget,
        order_by: &["budget_id", "sort_order", "id"],
        columns: &[
            col("id", Text),
            col("budget_id", Text),
            col("category_key", Text),
            col("name", Text),
            col("amount", Money),
            col("grp", Text),
            col("settle_type", Text),
            col("expected_bills", Integer),
            col("is_rollover_bucket", Bool),
            col("cadence", Text),
            col("period_months", Integer),
            col("fund_balance", Money),
            col("next_due_date", Date),
            col("sort_order", Integer),
            col("effective_until", Date),
        ],
    },
    ExportTable {
        name: "months",
        scope: UserScope::UserIdColumn,
        order_by: &["year", "month", "id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("budget_id", Text),
            col("year", Integer),
            col("month", Integer),
            col("status", Text),
            col("opened_at", Timestamp),
            col("closed_at", Timestamp),
        ],
    },
    ExportTable {
        name: "transactions",
        scope: UserScope::UserIdColumn,
        order_by: &["date", "created_at", "id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("month_id", Text),
            col("category_id", Text),
            col("account_id", Text),
            col("date", Date),
            col("amount", Money),
            col("description", Text),
            col("source", Text),
            col("plaid_transaction_id", Text),
            col("status", Text),
            col("income_kind", Text),
            col("is_rollover", Bool),
            col("is_fund_draw", Bool),
            col("created_at", Timestamp),
            col("updated_at", Timestamp),
            col("matched_transaction_id", Text),
            col("comment", Text),
            col("is_transfer", Bool),
            col("plaid_category", Text),
            col("is_carryover_correction", Bool),
            col("split_parent_id", Text),
            col("held_label", Text),
            col("local_name", Text),
        ],
    },
    ExportTable {
        name: "accounts",
        scope: UserScope::UserIdColumn,
        order_by: &["name", "id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("name", Text),
            col("type", Text),
            col("plaid_account_id", Text),
            col("plaid_item_id", Text),
            col("institution_name", Text),
            col("account_mask", Text),
        ],
    },
    ExportTable {
        name: "plaid_items",
        scope: UserScope::UserIdColumn,
        order_by: &["created_at", "id"],
        // access_token_ref and sync_cursor are excluded (EXCLUDED_COLUMNS).
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("institution_name", Text),
            col("last_synced_at", Timestamp),
            col("created_at", Timestamp),
        ],
    },
    ExportTable {
        name: "funds",
        scope: UserScope::UserIdColumn,
        order_by: &["created_at", "id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("name", Text),
            col("kind", Text),
            col("balance", Money),
            col("target_balance", Money),
            col("compulsory_repayment", Bool),
            col("created_at", Timestamp),
        ],
    },
    ExportTable {
        name: "repayment_obligations",
        scope: UserScope::UserIdColumn,
        order_by: &["created_at", "id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("fund_id", Text),
            col("transaction_id", Text),
            col("total_amount", Money),
            col("remaining_amount", Money),
            col("installment_amount", Money),
            col("months_remaining", Integer),
            col("status", Text),
            col("created_at", Timestamp),
            col("source", Text),
            col("origin_month_id", Text),
        ],
    },
    ExportTable {
        name: "paycheck_config",
        scope: UserScope::UserIdColumn,
        order_by: &["id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("income_mode", Text),
            col("paycheck_type", Text),
            col("amount", Money),
            col("anchor_date", Date),
            col("surplus_routing", Text),
            col("smoothing_buffer", Money),
            col("monthly_amount_override", Money),
        ],
    },
    ExportTable {
        name: "positions",
        scope: UserScope::UserIdColumn,
        order_by: &["account_label", "ticker", "id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("ticker", Text),
            col("account_label", Text),
            col("account_type", Text),
            col("shares", Quantity),
            col("cost_basis", Money),
            col("created_at", Timestamp),
            col("updated_at", Timestamp),
            col("drip_enabled", Bool),
            col("baseline_as_of", Timestamp),
            col("institution_name", Text),
            col("account_mask", Text),
            col("manual_unit_price", Quantity),
            col("benchmark_base_price", Quantity),
        ],
    },
    ExportTable {
        name: "cash_balances",
        scope: UserScope::UserIdColumn,
        order_by: &["account_label", "id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("account_label", Text),
            col("balance", Money),
            col("reserved", Bool),
            col("created_at", Timestamp),
            col("updated_at", Timestamp),
            // m0025: the bank's own available balance (Plaid); NULL in CSV mode.
            col("available", Money),
        ],
    },
    ExportTable {
        name: "drip_applications",
        scope: UserScope::UserIdColumn,
        order_by: &["pay_date", "ticker", "id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("position_id", Text),
            col("ticker", Text),
            col("pay_date", Date),
            col("amount_per_share", Quantity),
            col("price_used", Quantity),
            col("shares_added", Quantity),
            col("cash_added", Money),
            col("drip_on_at_apply", Bool),
            col("applied_at", Timestamp),
        ],
    },
    ExportTable {
        name: "portfolio_account_settings",
        scope: UserScope::UserIdColumn,
        order_by: &["account_label"],
        columns: &[
            col("user_id", Text),
            col("account_label", Text),
            col("auto_payroll_enabled", Bool),
            col("per_paycheck_amount", Money),
            col("last_applied_paycheck_date", Date),
            col("api_managed", Bool),
            col("updated_at", Timestamp),
        ],
    },
    ExportTable {
        name: "external_sync_connections",
        scope: UserScope::UserIdColumn,
        order_by: &["provider", "account_label", "id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("provider", Text),
            col("external_account_id", Text),
            col("institution_name", Text),
            col("account_label", Text),
            col("account_type", Text),
            col("status", Text),
            col("reported_balance", Money),
            col("last_synced_at", Timestamp),
            col("last_checked_at", Timestamp),
            col("error_message", Text),
        ],
    },
    ExportTable {
        name: "review_runs",
        scope: UserScope::UserIdColumn,
        order_by: &["occurred_at", "id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("model_id", Text),
            col("prompt_hash", Text),
            col("raw_output", Text),
            col("snapshot", Text),
            col("outcomes", Text),
            col("recommendations", Text),
            col("terminal_state", Text),
            col("prompt_tokens", Integer),
            col("completion_tokens", Integer),
            col("finish_reason", Text),
            col("latency_ms", Integer),
            col("occurred_at", Timestamp),
        ],
    },
    ExportTable {
        name: "inbound_emails",
        scope: UserScope::UserIdColumn,
        order_by: &["received_at", "id"],
        // mailgun_token is excluded (EXCLUDED_COLUMNS).
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("message_id", Text),
            col("received_at", Timestamp),
            col("sender", Text),
            col("subject", Text),
            col("kind", Text),
            col("outcome", Text),
            col("order_number", Text),
            col("transaction_id", Text),
            col("detail", Text),
            col("reviewed_at", Timestamp),
            // m0027: processing state. The other new columns are excluded
            // (EXCLUDED_COLUMNS).
            col("status", Text),
            col("attempts", Integer),
        ],
    },
    // m0022-m0024 (goals-based review, stages 1-2): the owner's own inputs and
    // history, so they are backed up like the rest of the ledger.
    ExportTable {
        name: "retirement_goals",
        scope: UserScope::UserIdColumn,
        order_by: &["user_id"],
        columns: &[
            col("user_id", Text),
            col("birth_year", Integer),
            col("retirement_age_low", Integer),
            col("retirement_age_high", Integer),
            col("target_monthly_spending_low", Money),
            col("target_monthly_spending_high", Money),
            col("spending_base_year", Integer),
            col("inflation_pct", Quantity),
            col("nominal_return_low_pct", Quantity),
            col("nominal_return_high_pct", Quantity),
            col("withdrawal_rate_low_pct", Quantity),
            col("withdrawal_rate_high_pct", Quantity),
            col("retirement_tax_rate_pct", Quantity),
            col("employer_match_text", Text),
            col("employer_match_pct", Quantity),
            col("employer_match_cap_pct", Quantity),
            col("include_social_security", Bool),
            col("social_security_monthly", Money),
            col("include_pension", Bool),
            col("pension_monthly", Money),
            col("include_partner_income", Bool),
            col("partner_income_monthly", Money),
            col("target_allocation", Text),
            col("standing_rules", Text),
            col("created_at", Timestamp),
            col("updated_at", Timestamp),
        ],
    },
    ExportTable {
        name: "investment_account_profiles",
        scope: UserScope::UserIdColumn,
        order_by: &["account_id", "id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("account_id", Text),
            col("kind", Text),
            col("access_age", Quantity),
            col("rule_of_55_eligible", Bool),
            col("notes", Text),
            col("created_at", Timestamp),
            col("updated_at", Timestamp),
        ],
    },
    ExportTable {
        name: "account_value_snapshots",
        scope: UserScope::UserIdColumn,
        order_by: &["snapshot_date", "account_label", "id"],
        columns: &[
            col("id", Text),
            col("user_id", Text),
            col("account_id", Text),
            col("account_label", Text),
            col("snapshot_date", Date),
            col("value", Money),
            col("value_basis", Text),
            col("captured_at", Timestamp),
        ],
    },
];

/// Tables left out of the backup entirely, with the reason. Tables outside the
/// `public` schema are written `schema.table`.
// Read only by the coverage tests; kept here, beside the export list, so every
// include/exclude decision is recorded in one place.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const EXCLUDED_TABLES: &[(&str, &str)] = &[
    (
        "webauthn_credentials",
        "passkeys: credential ids and public keys are sign-in material",
    ),
    (
        "login_challenges",
        "emailed sign-in codes (hashed) and their attempt counters",
    ),
    (
        "tower_sessions.session",
        "server-side sign-in sessions (created by the session store, not a migration)",
    ),
    ("seaql_migrations", "migration bookkeeping, not user data"),
    (
        "dividend_events",
        "shared market-data cache with no user_id; re-fetched from the price providers",
    ),
    (
        "ai_model_tiers",
        "app-wide AI model choice per tier with no user_id; re-picked from Google's model list",
    ),
];

/// Columns left out of otherwise exported tables, as `(table, column, reason)`.
// Read only by the coverage tests; kept here, beside the export list, so every
// include/exclude decision is recorded in one place.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const EXCLUDED_COLUMNS: &[(&str, &str, &str)] = &[
    ("users", "password_hash", "password hash (sign-in secret)"),
    (
        "users",
        "totp_secret",
        "authenticator-app secret (sign-in secret)",
    ),
    (
        "plaid_items",
        "access_token_ref",
        "Key Vault reference to the Plaid access token (BUDGET-PLAID-TOKEN-VAULT-1)",
    ),
    (
        "plaid_items",
        "sync_cursor",
        "opaque Plaid sync token; only meaningful to Plaid",
    ),
    (
        "inbound_emails",
        "mailgun_token",
        "Mailgun webhook signature token",
    ),
    (
        "inbound_emails",
        "next_attempt_at",
        "retry scheduling state (m0027); only meaningful to the running app",
    ),
    (
        "inbound_emails",
        "claimed_until",
        "worker claim lease (m0027); only meaningful to the running app",
    ),
    (
        "inbound_emails",
        "last_error",
        "diagnostic text of the last failed read attempt (m0027)",
    ),
    (
        "inbound_emails",
        "from_address",
        "email content kept only until the email is read (m0027)",
    ),
    (
        "inbound_emails",
        "email_text",
        "email content kept only until the email is read (m0027)",
    ),
    (
        "inbound_emails",
        "email_date",
        "email content kept only until the email is read (m0027)",
    ),
];

/// Exported column names that look secret by name but are not, each reviewed.
/// The secret-name test rejects every other exported column whose name contains
/// one of [`SECRET_NAME_FRAGMENTS`].
// Read only by the coverage tests; kept here, beside the export list, so every
// include/exclude decision is recorded in one place.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const REVIEWED_SECRET_LOOKALIKES: &[(&str, &str, &str)] = &[
    (
        "categories",
        "category_key",
        "a lineage id shared by one category's versions, not a key",
    ),
    (
        "review_runs",
        "prompt_hash",
        "a digest of the prompt sent to the AI advisor, kept for audit",
    ),
    (
        "review_runs",
        "prompt_tokens",
        "a count of AI model tokens used, not a credential",
    ),
    (
        "review_runs",
        "completion_tokens",
        "a count of AI model tokens used, not a credential",
    ),
];

/// Name fragments that mark a column as possibly holding a secret.
// Read only by the coverage tests; kept here, beside the export list, so every
// include/exclude decision is recorded in one place.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const SECRET_NAME_FRAGMENTS: &[&str] = &[
    "password",
    "secret",
    "token",
    "key",
    "hash",
    "credential",
    "cursor",
    "salt",
];
