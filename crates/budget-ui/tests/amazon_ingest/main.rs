//! The Amazon email route saves an email and answers Mailgun at once; a
//! detached worker reads it afterwards (`docs/AMAZON_EMAIL_INGEST.md`).
//!
//! These tests run the REAL handler and worker against in-memory stand-ins for
//! the `inbound_emails` table and the ledger, with a paused clock so hours of
//! retries take no time. The SQL itself is proven against Postgres in
//! `budget-infrastructure/tests/inbound_emails_live.rs`.
#![cfg(feature = "server")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod confirm_review;
mod harness;
mod request_path;
mod worker_path;
