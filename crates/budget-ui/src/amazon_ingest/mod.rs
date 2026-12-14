//! `POST /api/ingest/amazon`: Mailgun's inbound route for the owner's
//! forwarded Amazon emails (`docs/AMAZON_EMAIL_INGEST.md`).
//!
//! The Amazon store card has no Plaid link; its orders reach the ledger here.
//! The route sits outside sign-in (Mailgun cannot sign in), so every request
//! must pass, in order:
//! 1. Mailgun's signature under the webhook signing key (forged requests),
//! 2. a signing time within a day (old captured requests),
//! 3. a Mailgun token never accepted before (replays),
//! 4. the owner's mail account as the forwarder and Amazon as the `From`
//!    domain, or Gmail's own forwarding confirmation (strangers), and
//! 5. no DMARC failure (spoofed Amazon mail).
//!
//! The request then only SAVES the email (`inbound_emails`, status `received`)
//! and answers; it never waits for the AI, because Mailgun gives up after 10 s.
//! A detached task ([`worker`]) reads it afterwards and changes the ledger.
//!
//! Replies follow Mailgun's retry rules: `200` when saved (or already saved),
//! `406` to refuse without a retry, `503` when something is briefly down so
//! Mailgun tries again (it retries for 8 hours). A retried delivery of an email
//! already saved gets `200` and changes nothing; one order can never become two
//! rows (`amazon:` keys are unique).

pub mod ledger;
pub mod reader;
pub mod worker;

use std::sync::Arc;

use axum::Form;
use axum::extract::{FromRequest, Multipart, Request};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, NaiveDate, Utc};

use budget_domain::auth::SecretVault;
use budget_domain::ids::{AccountId, InboundEmailId, UserId};
use budget_domain::inbound_email::{
    InboundEmailRepository, InsertReceived, NewInboundEmail, cap_email_text,
};
use budget_infrastructure::advisor::amazon_email::{EmailToRead, forwarding_confirmation};
use budget_infrastructure::inbound::{MailgunMessage, verify_signature};

use self::ledger::AmazonLedger;
use self::reader::EmailReader;

/// Key Vault secret holding Mailgun's HTTP webhook signing key (in the vault
/// that holds `mailgun-api-key`).
pub const SIGNING_KEY_SECRET: &str = "mailgun-webhook-signing-key";
/// The owner's mail account that forwards Amazon's emails.
pub const FORWARDER_ENV: &str = "AMAZON_EMAIL_FORWARDER";
/// Optional: the ledger account id of the Amazon store card.
pub const ACCOUNT_ENV: &str = "AMAZON_EMAIL_ACCOUNT_ID";

/// The clock the route and its worker read (tests replace it).
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Everything the route needs. Mounted only when [`FORWARDER_ENV`] is set and
/// the single user resolved.
#[derive(Clone)]
pub struct AmazonIngestState {
    /// The budget's owner.
    pub user_id: UserId,
    /// The owner's tracking start date (no rows before it).
    pub tracking_start_date: NaiveDate,
    /// The forwarding account.
    pub forwarder: String,
    /// The store card's ledger account, when configured.
    pub account_id: Option<AccountId>,
    /// Holds [`SIGNING_KEY_SECRET`].
    pub mailgun_vault: Arc<dyn SecretVault>,
    /// The email records.
    pub inbound: Arc<dyn InboundEmailRepository>,
    /// How emails are read.
    pub reader: Arc<dyn EmailReader>,
    /// The ledger the worker reads and writes.
    pub ledger: Arc<dyn AmazonLedger>,
    /// Now (UTC).
    pub now: Clock,
}

fn reply(status: StatusCode, msg: &'static str) -> Response {
    (status, msg).into_response()
}

/// The route handler. Answers `404` when the route is not configured (no
/// [`AmazonIngestState`] mounted).
pub async fn handle(req: Request) -> Response {
    let Some(state) = req.extensions().get::<AmazonIngestState>().cloned() else {
        return reply(StatusCode::NOT_FOUND, "not found");
    };
    let fields = match extract_fields(req).await {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!("amazon ingest: unreadable request: {e}");
            return reply(StatusCode::NOT_ACCEPTABLE, "malformed request");
        }
    };
    let msg = MailgunMessage::from_fields(fields);
    let now = (state.now)();

    let message_id = match verify_request(&state, &msg, now).await {
        Ok(message_id) => message_id,
        Err(refusal) => return refusal,
    };

    // 4-5. Who sent it.
    let from_address = msg.from_address();
    let text = readable_text(&msg, &from_address);
    let email_date = email_date(&msg, now);
    let to_read = EmailToRead {
        subject: &msg.subject,
        from_address: &from_address,
        text: &text,
        date: email_date,
    };
    let is_gmail_confirmation = forwarding_confirmation(&to_read).is_some();
    let from_owner = msg.forwarded_by(&state.forwarder) && msg.from_domain_is("amazon.com");
    if !(is_gmail_confirmation || from_owner) {
        tracing::warn!("amazon ingest: refused mail not forwarded by the owner from Amazon");
        return reply(StatusCode::NOT_ACCEPTABLE, "sender not accepted");
    }
    if msg.dmarc_failed() {
        tracing::warn!("amazon ingest: refused mail that failed DMARC");
        return reply(StatusCode::NOT_ACCEPTABLE, "failed DMARC");
    }

    // Save it, then answer. The read happens in a detached task.
    let (kept_text, cut) = cap_email_text(&text);
    if cut {
        tracing::warn!(
            "amazon ingest: email text of {} bytes cut to {} bytes before saving",
            text.len(),
            kept_text.len()
        );
    }
    let id = InboundEmailId::generate();
    let saved = state
        .inbound
        .insert_received(&NewInboundEmail {
            id,
            user_id: state.user_id,
            message_id,
            mailgun_token: msg.token.clone(),
            received_at: now,
            sender: msg.sender.chars().take(320).collect(),
            subject: msg.subject.chars().take(500).collect(),
            from_address,
            email_text: kept_text.to_owned(),
            email_date,
        })
        .await;
    match saved {
        Ok(InsertReceived::Inserted) => {
            worker::spawn_read(state, id, None);
            reply(StatusCode::OK, "received")
        }
        // The same email arrived twice at once: the other delivery saved it.
        Ok(InsertReceived::DuplicateMessage) => reply(StatusCode::OK, "already received"),
        Ok(InsertReceived::DuplicateToken) => {
            tracing::warn!("amazon ingest: replayed Mailgun token");
            reply(StatusCode::NOT_ACCEPTABLE, "replayed request")
        }
        Err(e) => {
            tracing::error!("amazon ingest: saving the email failed: {e}");
            reply(StatusCode::SERVICE_UNAVAILABLE, "try again later")
        }
    }
}

/// Checks 1-3: Mailgun's signature, its age, a retried delivery of an email
/// already saved (`200`) and a replayed token. Returns the email's `Message-Id`
/// (or a stand-in) when the request may go on, else the response to send.
async fn verify_request(
    state: &AmazonIngestState,
    msg: &MailgunMessage,
    now: DateTime<Utc>,
) -> Result<String, Response> {
    let key = match state.mailgun_vault.get_secret(SIGNING_KEY_SECRET).await {
        Ok(k) => k,
        Err(e) => {
            tracing::error!("amazon ingest: signing key unavailable: {e}");
            return Err(reply(StatusCode::SERVICE_UNAVAILABLE, "try again later"));
        }
    };
    if !verify_signature(&msg.token, &msg.timestamp, &msg.signature, key.as_str()) {
        tracing::warn!("amazon ingest: bad Mailgun signature");
        return Err(reply(StatusCode::NOT_ACCEPTABLE, "bad signature"));
    }
    if !msg.is_fresh(now) {
        tracing::warn!("amazon ingest: request signed too long ago");
        return Err(reply(StatusCode::NOT_ACCEPTABLE, "stale request"));
    }

    let message_id = msg
        .message_id()
        .unwrap_or_else(|| format!("mailgun-token:{}", msg.token));
    match state
        .inbound
        .message_recorded(state.user_id, &message_id)
        .await
    {
        Ok(true) => return Err(reply(StatusCode::OK, "already received")),
        Ok(false) => {}
        Err(e) => {
            tracing::error!("amazon ingest: record lookup failed: {e}");
            return Err(reply(StatusCode::SERVICE_UNAVAILABLE, "try again later"));
        }
    }
    // 3. Single-use token.
    match state.inbound.token_used(&msg.token).await {
        Ok(false) => {}
        Ok(true) => {
            tracing::warn!("amazon ingest: replayed Mailgun token");
            return Err(reply(StatusCode::NOT_ACCEPTABLE, "replayed request"));
        }
        Err(e) => {
            tracing::error!("amazon ingest: token lookup failed: {e}");
            return Err(reply(StatusCode::SERVICE_UNAVAILABLE, "try again later"));
        }
    }
    Ok(message_id)
}

/// The text the reader sees. Gmail's confirmation link may sit only in an
/// HTML href, which the text conversion drops, so for Gmail's forwarding
/// sender the raw HTML is appended (only Google-hosted links are ever taken
/// from it).
fn readable_text(msg: &MailgunMessage, from_address: &str) -> String {
    if from_address == "forwarding-noreply@google.com" {
        format!("{}\n{}", msg.body_text(), msg.body_html)
    } else {
        msg.body_text()
    }
}

/// The email's own date in the home time zone (its `Date` header), else today.
fn email_date(msg: &MailgunMessage, now: DateTime<Utc>) -> NaiveDate {
    let when = msg
        .header("Date")
        .and_then(|d| DateTime::parse_from_rfc2822(d.trim()).ok())
        .map_or(now, |d| d.with_timezone(&Utc));
    when.with_timezone(&chrono_tz::America::New_York)
        .date_naive()
}

/// The posted fields: `multipart/form-data` when the email has attachments,
/// `application/x-www-form-urlencoded` otherwise (Mailgun's docs).
async fn extract_fields(req: Request) -> Result<Vec<(String, String)>, String> {
    let multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("multipart/form-data"));
    if multipart {
        let mut form = Multipart::from_request(req, &())
            .await
            .map_err(|e| e.to_string())?;
        let mut fields = Vec::new();
        while let Some(field) = form.next_field().await.map_err(|e| e.to_string())? {
            let name = field.name().unwrap_or_default().to_owned();
            // Attachments are not needed; only text fields are kept.
            if name.is_empty() || name.starts_with("attachment-") {
                continue;
            }
            if let Ok(text) = field.text().await {
                fields.push((name, text));
            }
        }
        Ok(fields)
    } else {
        let Form(fields) = Form::<Vec<(String, String)>>::from_request(req, &())
            .await
            .map_err(|e| e.to_string())?;
        Ok(fields)
    }
}

impl AmazonIngestState {
    /// Build from the environment, or `None` (route not mounted) when
    /// [`FORWARDER_ENV`] is unset.
    ///
    /// `reader` is the AI selection made for the rest of the app (`AI_MODE`);
    /// without one the route is not mounted, so production can never fall back
    /// to the offline reader silently.
    ///
    /// # Errors
    /// A message when [`ACCOUNT_ENV`] is not a UUID or the vault URL is invalid.
    pub fn from_env(
        user_id: UserId,
        tracking_start_date: NaiveDate,
        reader: Option<Arc<dyn EmailReader>>,
        ledger: Arc<dyn AmazonLedger>,
        db: sea_orm::DatabaseConnection,
    ) -> Result<Option<Self>, String> {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let Some(forwarder) = env(FORWARDER_ENV) else {
            tracing::info!("{FORWARDER_ENV} not set: the Amazon email route is not mounted");
            return Ok(None);
        };
        let Some(reader) = reader else {
            tracing::warn!(
                "{FORWARDER_ENV} is set but the AI reader is not configured (AI_MODE): the \
                 Amazon email route is not mounted"
            );
            return Ok(None);
        };
        let account_id = env(ACCOUNT_ENV)
            .map(|raw| {
                uuid::Uuid::parse_str(raw.trim())
                    .map(AccountId::new)
                    .map_err(|_| format!("{ACCOUNT_ENV} is not a UUID"))
            })
            .transpose()?;
        // The signing key sits with the Mailgun API key (the shared vault),
        // else in the app's own vault, else (local runs) in the environment.
        let vault_url = env(crate::server_state::signin::MAILGUN_KEY_VAULT_URL_ENV)
            .or_else(|| env("KEY_VAULT_URL"));
        let mailgun_vault: Arc<dyn SecretVault> = match vault_url {
            Some(url) => Arc::new(
                budget_infrastructure::auth::AzureKeyVault::new(&url).map_err(|e| e.to_string())?,
            ),
            None => Arc::new(budget_infrastructure::auth::EnvSecretVault::from_env()),
        };
        Ok(Some(Self {
            user_id,
            tracking_start_date,
            forwarder,
            account_id,
            mailgun_vault,
            inbound: Arc::new(budget_infrastructure::PostgresInboundEmailRepository::new(
                db,
            )),
            reader,
            ledger,
            now: Arc::new(Utc::now),
        }))
    }
}
