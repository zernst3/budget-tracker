//! Test doubles and helpers for the Amazon email route tests: an in-memory
//! `inbound_emails` table with the SAME claim rule as the SQL, an in-memory
//! ledger with the unique `amazon:` key, scripted readers, and a signed Mailgun
//! request builder. Every address, order number and amount is made up.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};
use hmac::{Hmac, Mac};
use sha2::Sha256;

use budget_domain::RepositoryError;
use budget_domain::auth::{AuthError, SecretVault};
use budget_domain::ids::{InboundEmailId, MonthId, TransactionId, UserId};
use budget_domain::inbound_email::{
    AmazonEmail, ClaimedEmail, EmailFinish, InboundEmail, InboundEmailOutcome::NeedsReview,
    InboundEmailRepository, InboundEmailStatus, InsertReceived, NewInboundEmail, UnfinishedEmail,
    UnreadEmailSummary,
};
use budget_domain::money::Money;
use budget_domain::transaction::Transaction;
use budget_infrastructure::advisor::amazon_email::EmailToRead;

use budget_ui::amazon_ingest::AmazonIngestState;
use budget_ui::amazon_ingest::ledger::AmazonLedger;
use budget_ui::amazon_ingest::reader::EmailReader;

pub const SIGNING_KEY: &str = "test-signing-key";
pub const FORWARDER: &str = "owner@example.com";

/// 2026-12-14 14:22:55 UTC, the moment the real bug happened.
pub fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 14, 14, 22, 55).unwrap()
}

// ---------- in-memory inbound_emails ----------

#[derive(Debug, Clone)]
pub struct Row {
    pub id: InboundEmailId,
    pub user_id: UserId,
    pub message_id: String,
    pub token: String,
    pub received_at: DateTime<Utc>,
    pub sender: String,
    pub subject: String,
    pub from_address: Option<String>,
    pub email_text: Option<String>,
    pub email_date: Option<NaiveDate>,
    pub status: InboundEmailStatus,
    pub attempts: i32,
    pub next_attempt_at: Option<DateTime<Utc>>,
    pub claimed_until: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub finished: Option<EmailFinish>,
    pub reviewed_at: Option<DateTime<Utc>>,
}

#[derive(Default)]
pub struct FakeInbound {
    pub rows: Mutex<Vec<Row>>,
    /// Every repository call, of any kind (a "database query").
    pub calls: AtomicUsize,
    pub fail_insert: AtomicBool,
    /// How many `finish` calls still fail (a crash before the status update).
    pub fail_finish: AtomicUsize,
}

impl FakeInbound {
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    pub fn rows(&self) -> Vec<Row> {
        self.rows.lock().unwrap().clone()
    }
    pub fn row(&self, id: InboundEmailId) -> Row {
        self.rows().into_iter().find(|r| r.id == id).unwrap()
    }
    fn bump(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }
    /// Put a row straight into the table (to set up a state before a restart).
    pub fn put(&self, row: Row) {
        self.rows.lock().unwrap().push(row);
    }
}

impl FakeInbound {
    /// How many review items `/pending` would list.
    pub async fn list_open_reviews_len(&self, user_id: UserId) -> usize {
        self.list_open_reviews(user_id).await.unwrap().len()
    }
}

pub fn received_row(user_id: UserId, n: u32, at: DateTime<Utc>) -> Row {
    Row {
        id: InboundEmailId::generate(),
        user_id,
        message_id: format!("<seed-{n}@example.com>"),
        token: format!("seed-token-{n}"),
        received_at: at,
        sender: FORWARDER.to_owned(),
        subject: format!("Your Amazon.com order {n}"),
        from_address: Some("auto-confirm@amazon.com".to_owned()),
        email_text: Some("Order Total: $20.00".to_owned()),
        email_date: Some(NaiveDate::from_ymd_opt(2026, 12, 14).unwrap()),
        status: InboundEmailStatus::Received,
        attempts: 0,
        next_attempt_at: None,
        claimed_until: None,
        last_error: None,
        finished: None,
        reviewed_at: None,
    }
}

#[async_trait]
impl InboundEmailRepository for FakeInbound {
    async fn message_recorded(
        &self,
        user_id: UserId,
        message_id: &str,
    ) -> Result<bool, RepositoryError> {
        self.bump();
        // Let a concurrent delivery run its own check before this returns.
        tokio::task::yield_now().await;
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.user_id == user_id && r.message_id == message_id))
    }

    async fn insert_received(
        &self,
        e: &NewInboundEmail,
    ) -> Result<InsertReceived, RepositoryError> {
        self.bump();
        if self.fail_insert.load(Ordering::SeqCst) {
            return Err(RepositoryError::Database("database is asleep".into()));
        }
        let mut rows = self.rows.lock().unwrap();
        if rows
            .iter()
            .any(|r| r.user_id == e.user_id && r.message_id == e.message_id)
        {
            return Ok(InsertReceived::DuplicateMessage);
        }
        if rows.iter().any(|r| r.token == e.mailgun_token) {
            return Ok(InsertReceived::DuplicateToken);
        }
        rows.push(Row {
            id: e.id,
            user_id: e.user_id,
            message_id: e.message_id.clone(),
            token: e.mailgun_token.clone(),
            received_at: e.received_at,
            sender: e.sender.clone(),
            subject: e.subject.clone(),
            from_address: Some(e.from_address.clone()),
            email_text: Some(e.email_text.clone()),
            email_date: Some(e.email_date),
            status: InboundEmailStatus::Received,
            attempts: 0,
            next_attempt_at: None,
            claimed_until: None,
            last_error: None,
            finished: None,
            reviewed_at: None,
        });
        Ok(InsertReceived::Inserted)
    }

    /// The same rule as the SQL `UPDATE ... WHERE id AND (received OR (reading
    /// AND claimed_until < now))`, atomic under the lock.
    async fn claim(
        &self,
        id: InboundEmailId,
        now: DateTime<Utc>,
        lease: Duration,
    ) -> Result<Option<ClaimedEmail>, RepositoryError> {
        self.bump();
        tokio::task::yield_now().await;
        let mut rows = self.rows.lock().unwrap();
        let Some(r) = rows.iter_mut().find(|r| r.id == id) else {
            return Ok(None);
        };
        let free = r.status == InboundEmailStatus::Received
            || (r.status == InboundEmailStatus::Reading
                && r.claimed_until.is_some_and(|until| until < now));
        if !free {
            return Ok(None);
        }
        r.status = InboundEmailStatus::Reading;
        r.claimed_until = Some(now + lease);
        r.attempts += 1;
        Ok(Some(ClaimedEmail {
            id: r.id,
            user_id: r.user_id,
            message_id: r.message_id.clone(),
            received_at: r.received_at,
            subject: r.subject.clone(),
            from_address: r.from_address.clone().unwrap(),
            email_text: r.email_text.clone().unwrap(),
            email_date: r.email_date.unwrap(),
            attempts: r.attempts,
        }))
    }

    async fn release_for_retry(
        &self,
        id: InboundEmailId,
        next_attempt_at: DateTime<Utc>,
        last_error: &str,
    ) -> Result<(), RepositoryError> {
        self.bump();
        let mut rows = self.rows.lock().unwrap();
        if let Some(r) = rows
            .iter_mut()
            .find(|r| r.id == id && r.status == InboundEmailStatus::Reading)
        {
            r.status = InboundEmailStatus::Received;
            r.claimed_until = None;
            r.next_attempt_at = Some(next_attempt_at);
            r.last_error = Some(last_error.to_owned());
        }
        Ok(())
    }

    async fn finish(
        &self,
        id: InboundEmailId,
        finish: &EmailFinish,
    ) -> Result<(), RepositoryError> {
        self.bump();
        if self
            .fail_finish
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(RepositoryError::Database("connection reset".into()));
        }
        let mut rows = self.rows.lock().unwrap();
        if let Some(r) = rows
            .iter_mut()
            .find(|r| r.id == id && r.status != InboundEmailStatus::Done)
        {
            r.status = InboundEmailStatus::Done;
            r.finished = Some(finish.clone());
            r.email_text = None;
            r.from_address = None;
            r.claimed_until = None;
            r.next_attempt_at = None;
        }
        Ok(())
    }

    async fn list_unfinished(&self) -> Result<Vec<UnfinishedEmail>, RepositoryError> {
        self.bump();
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.status != InboundEmailStatus::Done)
            .map(|r| UnfinishedEmail {
                id: r.id,
                status: r.status,
                next_attempt_at: r.next_attempt_at,
                claimed_until: r.claimed_until,
            })
            .collect())
    }

    async fn list_unread(
        &self,
        user_id: UserId,
    ) -> Result<Vec<UnreadEmailSummary>, RepositoryError> {
        self.bump();
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.user_id == user_id && r.status != InboundEmailStatus::Done)
            .map(|r| UnreadEmailSummary {
                id: r.id,
                subject: r.subject.clone(),
                status: r.status,
                attempts: r.attempts,
                next_attempt_at: r.next_attempt_at,
            })
            .collect())
    }

    async fn token_used(&self, mailgun_token: &str) -> Result<bool, RepositoryError> {
        self.bump();
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.token == mailgun_token))
    }

    async fn mark_reviewed(
        &self,
        _user_id: UserId,
        id: InboundEmailId,
        at: DateTime<Utc>,
    ) -> Result<(), RepositoryError> {
        self.bump();
        if let Some(r) = self.rows.lock().unwrap().iter_mut().find(|r| r.id == id) {
            r.reviewed_at.get_or_insert(at);
        }
        Ok(())
    }

    async fn resolve_review(
        &self,
        user_id: UserId,
        id: InboundEmailId,
        outcome: budget_domain::inbound_email::InboundEmailOutcome,
        transaction_id: budget_domain::ids::TransactionId,
        at: DateTime<Utc>,
    ) -> Result<bool, RepositoryError> {
        self.bump();
        let mut rows = self.rows.lock().unwrap();
        let Some(r) = rows.iter_mut().find(|r| {
            r.id == id
                && r.user_id == user_id
                && r.status == InboundEmailStatus::Done
                && r.reviewed_at.is_none()
        }) else {
            return Ok(false);
        };
        let Some(f) = r.finished.as_mut() else {
            return Ok(false);
        };
        if f.outcome != NeedsReview {
            return Ok(false);
        }
        f.outcome = outcome;
        f.transaction_id = Some(transaction_id);
        r.reviewed_at = Some(at);
        Ok(true)
    }

    async fn list_open_reviews(
        &self,
        user_id: UserId,
    ) -> Result<Vec<InboundEmail>, RepositoryError> {
        self.bump();
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.user_id == user_id && r.reviewed_at.is_none())
            .filter_map(|r| {
                let f = r.finished.as_ref().filter(|f| f.outcome == NeedsReview)?;
                Some(InboundEmail {
                    id: r.id,
                    user_id: r.user_id,
                    message_id: r.message_id.clone(),
                    mailgun_token: r.token.clone(),
                    received_at: r.received_at,
                    sender: r.sender.clone(),
                    subject: r.subject.clone(),
                    kind: f.kind,
                    outcome: f.outcome,
                    order_number: f.order_number.clone(),
                    transaction_id: f.transaction_id,
                    detail: f.detail.clone(),
                    reviewed_at: None,
                    email_date: r.email_date,
                    suggested_amount: f.suggested_amount,
                })
            })
            .collect())
    }

    async fn find(
        &self,
        user_id: UserId,
        id: InboundEmailId,
    ) -> Result<Option<InboundEmail>, RepositoryError> {
        self.bump();
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.id == id && r.user_id == user_id)
            .and_then(|r| {
                let f = r.finished.as_ref()?;
                Some(InboundEmail {
                    id: r.id,
                    user_id: r.user_id,
                    message_id: r.message_id.clone(),
                    mailgun_token: r.token.clone(),
                    received_at: r.received_at,
                    sender: r.sender.clone(),
                    subject: r.subject.clone(),
                    kind: f.kind,
                    outcome: f.outcome,
                    order_number: f.order_number.clone(),
                    transaction_id: f.transaction_id,
                    detail: f.detail.clone(),
                    reviewed_at: r.reviewed_at,
                    email_date: r.email_date,
                    suggested_amount: f.suggested_amount,
                })
            }))
    }
}

// ---------- in-memory ledger ----------

#[derive(Default)]
pub struct FakeLedger {
    pub rows: Mutex<Vec<Transaction>>,
    /// Every save fails (a constraint the row breaks, say).
    pub fail_save: AtomicBool,
    /// Every `save_row` call, failed or not.
    pub save_calls: AtomicUsize,
}

impl FakeLedger {
    pub fn rows(&self) -> Vec<Transaction> {
        self.rows.lock().unwrap().clone()
    }
}

#[async_trait]
impl AmazonLedger for FakeLedger {
    async fn find_by_key(&self, user_id: UserId, key: &str) -> Result<Option<Transaction>, String> {
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .find(|t| t.user_id == user_id && t.plaid_transaction_id.as_deref() == Some(key))
            .cloned())
    }

    async fn open_month_for(
        &self,
        _user_id: UserId,
        _date: NaiveDate,
        _tracking_start_date: NaiveDate,
    ) -> Result<MonthId, String> {
        Ok(MonthId::new(uuid::Uuid::from_u128(0xDEC_2026)))
    }

    /// The unique index on `plaid_transaction_id`.
    async fn save_row(&self, row: &Transaction) -> Result<(), String> {
        self.save_calls.fetch_add(1, Ordering::SeqCst);
        if self.fail_save.load(Ordering::SeqCst) {
            return Err("check constraint \"ck_transactions_amount\" violated".to_owned());
        }
        let mut rows = self.rows.lock().unwrap();
        if rows.iter().any(|t| {
            t.plaid_transaction_id.is_some() && t.plaid_transaction_id == row.plaid_transaction_id
        }) {
            return Err("duplicate key value violates unique constraint".to_owned());
        }
        rows.push(row.clone());
        Ok(())
    }
}

// ---------- readers ----------

/// A reader that returns scripted answers, then `fallback` forever.
pub struct ScriptedReader {
    pub script: Mutex<VecDeque<Result<AmazonEmail, String>>>,
    pub fallback: Result<AmazonEmail, String>,
    pub calls: AtomicUsize,
    /// How long one read takes (virtual time).
    pub takes: std::time::Duration,
}

impl ScriptedReader {
    pub fn always(answer: Result<AmazonEmail, String>) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::default(),
            fallback: answer,
            calls: AtomicUsize::new(0),
            takes: std::time::Duration::ZERO,
        })
    }
    pub fn slow(answer: Result<AmazonEmail, String>, takes: std::time::Duration) -> Arc<Self> {
        Arc::new(Self {
            script: Mutex::default(),
            fallback: answer,
            calls: AtomicUsize::new(0),
            takes,
        })
    }
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl EmailReader for ScriptedReader {
    async fn read(&self, _email: &EmailToRead<'_>) -> Result<AmazonEmail, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if !self.takes.is_zero() {
            tokio::time::sleep(self.takes).await;
        }
        let next = self.script.lock().unwrap().pop_front();
        next.unwrap_or_else(|| self.fallback.clone())
    }
}

/// Gemini stalled behind 503 retries: never answers.
pub struct HangingReader {
    pub calls: AtomicUsize,
}

#[async_trait]
impl EmailReader for HangingReader {
    async fn read(&self, _email: &EmailToRead<'_>) -> Result<AmazonEmail, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        std::future::pending().await
    }
}

pub fn order(number: &str, cents: i64) -> AmazonEmail {
    AmazonEmail::Order {
        order_number: number.to_owned(),
        date: NaiveDate::from_ymd_opt(2026, 12, 14).unwrap(),
        total: Money::from_minor(cents),
    }
}

// ---------- the rig ----------

struct FakeVault;

#[async_trait]
impl SecretVault for FakeVault {
    async fn get_secret(&self, _name: &str) -> Result<String, AuthError> {
        Ok(SIGNING_KEY.to_owned())
    }

    async fn set_secret(&self, _name: &str, _value: &str) -> Result<(), AuthError> {
        Ok(())
    }
}

pub struct Rig {
    pub state: AmazonIngestState,
    pub inbound: Arc<FakeInbound>,
    pub ledger: Arc<FakeLedger>,
    pub start: tokio::time::Instant,
}

impl Rig {
    /// `AI` time is virtual: the clock is `t0()` plus the paused runtime's
    /// elapsed time, so sleeping hours moves both together.
    pub fn new(reader: Arc<dyn EmailReader>) -> Self {
        let start = tokio::time::Instant::now();
        let inbound = Arc::new(FakeInbound::default());
        let ledger = Arc::new(FakeLedger::default());
        let state = AmazonIngestState {
            user_id: UserId::new(uuid::Uuid::from_u128(1)),
            tracking_start_date: NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(),
            forwarder: FORWARDER.to_owned(),
            account_id: None,
            mailgun_vault: Arc::new(FakeVault),
            inbound: inbound.clone(),
            reader,
            ledger: ledger.clone(),
            now: Arc::new(move || {
                t0() + Duration::from_std(tokio::time::Instant::now() - start).unwrap()
            }),
        };
        Self {
            state,
            inbound,
            ledger,
            start,
        }
    }

    pub fn now(&self) -> DateTime<Utc> {
        (self.state.now)()
    }

    /// POST one signed Amazon email the way Mailgun would; the status code.
    pub async fn deliver(&self, token: &str, message_id: &str, subject: &str) -> StatusCode {
        self.deliver_with(token, message_id, subject, "Order Total: $20.00", FORWARDER)
            .await
    }

    pub async fn deliver_with(
        &self,
        token: &str,
        message_id: &str,
        subject: &str,
        body: &str,
        envelope_sender: &str,
    ) -> StatusCode {
        let timestamp = self.now().timestamp().to_string();
        let mut mac = Hmac::<Sha256>::new_from_slice(SIGNING_KEY.as_bytes()).unwrap();
        mac.update(timestamp.as_bytes());
        mac.update(token.as_bytes());
        let signature = hex::encode(mac.finalize().into_bytes());
        let headers = serde_json::json!([
            ["Message-Id", message_id],
            ["Date", "Mon, 14 Dec 2026 09:20:00 -0500"],
        ])
        .to_string();
        let fields = [
            ("token", token),
            ("timestamp", timestamp.as_str()),
            ("signature", signature.as_str()),
            ("sender", envelope_sender),
            ("from", "Amazon.com <auto-confirm@amazon.com>"),
            ("subject", subject),
            ("body-plain", body),
            ("message-headers", headers.as_str()),
        ];
        let body = fields
            .iter()
            .map(|(k, v)| format!("{}={}", form_encode(k), form_encode(v)))
            .collect::<Vec<_>>()
            .join("&");
        let mut req = Request::builder()
            .method("POST")
            .uri("/api/ingest/amazon")
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap();
        req.extensions_mut().insert(self.state.clone());
        axum::response::IntoResponse::into_response(budget_ui::amazon_ingest::handle(req).await)
            .status()
    }
}

fn form_encode(s: &str) -> String {
    use std::fmt::Write;
    s.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            write!(out, "%{b:02X}").unwrap();
        }
        out
    })
}

/// Let spawned tasks run until they are all waiting on something.
pub async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

pub fn txn_id() -> TransactionId {
    TransactionId::generate()
}
