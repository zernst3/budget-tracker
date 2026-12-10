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
//! Replies follow Mailgun's retry rules: `200` when handled (including emails
//! that only wait for review), `406` to refuse without a retry, `503` when
//! something is briefly down so Mailgun tries again (it retries for 8 hours).
//! A retried delivery of an email already recorded gets `200` and changes
//! nothing; one order can never become two rows (`amazon:` keys are unique).

use std::sync::Arc;

use axum::Form;
use axum::extract::{FromRequest, Multipart, Request};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, NaiveDate, Utc};

use budget_app_services::amazon_email::{LedgerChange, PlanInput, lookup_for, plan};
use budget_domain::auth::SecretVault;
use budget_domain::ids::{AccountId, InboundEmailId, UserId};
use budget_domain::inbound_email::{AmazonEmail, InboundEmail, InboundEmailRepository};
use budget_infrastructure::advisor::amazon_email::{
    EmailToRead, forwarding_confirmation, read_offline, read_with_gemini,
};
use budget_infrastructure::inbound::{MailgunMessage, verify_signature};

use crate::server_state::MonthViewState;

/// Key Vault secret holding Mailgun's HTTP webhook signing key (in the vault
/// that holds `mailgun-api-key`).
pub const SIGNING_KEY_SECRET: &str = "mailgun-webhook-signing-key";
/// The owner's mail account that forwards Amazon's emails.
pub const FORWARDER_ENV: &str = "AMAZON_EMAIL_FORWARDER";
/// Optional: the ledger account id of the Amazon store card.
pub const ACCOUNT_ENV: &str = "AMAZON_EMAIL_ACCOUNT_ID";

/// After this long, a request that still cannot be read (the AI is down) is
/// kept as a review item instead of asking Mailgun to retry, so no email is
/// lost when Mailgun's 8 hours of retries run out.
const GIVE_UP_RETRYING_AFTER_HOURS: i64 = 6;

/// How the email text is read.
#[derive(Clone)]
pub enum EmailReader {
    /// `AI_MODE=mock`: the offline reader, no network.
    Offline,
    /// Gemini through `vault`, trying `models` in order.
    Gemini {
        /// Holds `gemini-api-key`.
        vault: Arc<dyn SecretVault>,
        /// Allowed model ids (`GEMINI_MODEL_IDS`).
        models: Vec<String>,
    },
}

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
    pub reader: EmailReader,
}

fn reply(status: StatusCode, msg: &'static str) -> Response {
    (status, msg).into_response()
}

/// The route handler. Answers `404` when the route is not configured (no
/// [`AmazonIngestState`] mounted).
pub async fn handle(req: Request) -> Response {
    let (Some(state), Some(month_view)) = (
        req.extensions().get::<AmazonIngestState>().cloned(),
        req.extensions().get::<MonthViewState>().cloned(),
    ) else {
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
    let now = Utc::now();

    // 1-2. Signature and age.
    let key = match state.mailgun_vault.get_secret(SIGNING_KEY_SECRET).await {
        Ok(k) => k,
        Err(e) => {
            tracing::error!("amazon ingest: signing key unavailable: {e}");
            return reply(StatusCode::SERVICE_UNAVAILABLE, "try again later");
        }
    };
    if !verify_signature(&msg.token, &msg.timestamp, &msg.signature, key.as_str()) {
        tracing::warn!("amazon ingest: bad Mailgun signature");
        return reply(StatusCode::NOT_ACCEPTABLE, "bad signature");
    }
    if !msg.is_fresh(now) {
        tracing::warn!("amazon ingest: request signed too long ago");
        return reply(StatusCode::NOT_ACCEPTABLE, "stale request");
    }

    // A retried delivery of an email already handled: nothing to do.
    let message_id = msg
        .message_id()
        .unwrap_or_else(|| format!("mailgun-token:{}", msg.token));
    match state
        .inbound
        .find_by_message_id(state.user_id, &message_id)
        .await
    {
        Ok(Some(_)) => return reply(StatusCode::OK, "already received"),
        Ok(None) => {}
        Err(e) => {
            tracing::error!("amazon ingest: record lookup failed: {e}");
            return reply(StatusCode::SERVICE_UNAVAILABLE, "try again later");
        }
    }
    // 3. Single-use token.
    match state.inbound.token_used(&msg.token).await {
        Ok(false) => {}
        Ok(true) => {
            tracing::warn!("amazon ingest: replayed Mailgun token");
            return reply(StatusCode::NOT_ACCEPTABLE, "replayed request");
        }
        Err(e) => {
            tracing::error!("amazon ingest: token lookup failed: {e}");
            return reply(StatusCode::SERVICE_UNAVAILABLE, "try again later");
        }
    }

    // 4-5. Who sent it.
    let from_address = msg.from_address();
    let text = readable_text(&msg, &from_address);
    let to_read = EmailToRead {
        subject: &msg.subject,
        from_address: &from_address,
        text: &text,
        date: email_date(&msg, now),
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

    // Read it.
    let email = match read(&state.reader, &to_read).await {
        Ok(e) => e,
        Err(why) if signed_hours_ago(&msg, now) < GIVE_UP_RETRYING_AFTER_HOURS => {
            tracing::warn!("amazon ingest: could not read the email yet, retry: {why}");
            return reply(StatusCode::SERVICE_UNAVAILABLE, "try again later");
        }
        Err(why) => AmazonEmail::Unreadable {
            reason: format!(
                "\"{}\" could not be read after hours of retries ({why}). Check it in your \
                 mail and add it by hand if needed.",
                msg.subject
            ),
        },
    };

    match apply(&state, &month_view, &msg, &message_id, &email, now).await {
        Ok(()) => reply(StatusCode::OK, "received"),
        Err(e) => {
            tracing::error!("amazon ingest: saving failed: {e}");
            reply(StatusCode::SERVICE_UNAVAILABLE, "try again later")
        }
    }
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

async fn read(reader: &EmailReader, email: &EmailToRead<'_>) -> Result<AmazonEmail, String> {
    match reader {
        EmailReader::Offline => Ok(read_offline(email)),
        EmailReader::Gemini { vault, models } => read_with_gemini(vault.as_ref(), models, email)
            .await
            .map_err(|e| e.to_string()),
    }
}

/// Plan the email's ledger change, save it, then record the email. Saving
/// the row first is safe: if the record fails, Mailgun retries, and the row's
/// unique key makes the second attempt a no-op.
async fn apply(
    state: &AmazonIngestState,
    month_view: &MonthViewState,
    msg: &MailgunMessage,
    message_id: &str,
    email: &AmazonEmail,
    now: DateTime<Utc>,
) -> Result<(), String> {
    let lookup = lookup_for(email, message_id);
    let existing = match &lookup {
        Some(l) => month_view
            .transactions
            .find_by_plaid_transaction_id(&l.key)
            .await
            .map_err(|e| e.to_string())?
            .filter(|t| t.user_id == state.user_id),
        None => None,
    };
    let month = match lookup.as_ref().map(|l| l.new_row_date) {
        Some(date) if existing.is_none() => {
            crate::services::assistant::resolve_open_month_for_write(
                state.user_id,
                date,
                state.tracking_start_date,
                month_view,
            )
            .await
            .map(|m| m.id)
            .map_err(|e| server_fn_message(&e))
        }
        _ => Err("no new row".to_owned()),
    };
    let planned = plan(
        email,
        &PlanInput {
            user_id: state.user_id,
            account_id: state.account_id,
            message_id,
            existing: existing.as_ref(),
            month,
            now,
        },
    );
    match &planned.change {
        LedgerChange::Create(row) => month_view
            .transactions
            .save(row.as_ref(), None)
            .await
            .map_err(|e| e.to_string())?,
        LedgerChange::None => {}
    }
    let record = InboundEmail {
        id: InboundEmailId::generate(),
        user_id: state.user_id,
        message_id: message_id.to_owned(),
        mailgun_token: msg.token.clone(),
        received_at: now,
        sender: msg.sender.chars().take(320).collect(),
        subject: msg.subject.chars().take(500).collect(),
        kind: planned.kind,
        outcome: planned.outcome,
        order_number: planned.order_number,
        transaction_id: planned.transaction_id,
        detail: planned.detail,
        reviewed_at: None,
    };
    state.inbound.save(&record).await.map_err(|e| e.to_string())
}

fn server_fn_message(e: &dioxus::prelude::ServerFnError) -> String {
    match e {
        dioxus::prelude::ServerFnError::ServerError { message, .. } => message.clone(),
        other => other.to_string(),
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

fn signed_hours_ago(msg: &MailgunMessage, now: DateTime<Utc>) -> i64 {
    msg.timestamp
        .trim()
        .parse::<i64>()
        .ok()
        .and_then(|s| DateTime::<Utc>::from_timestamp(s, 0))
        .map_or(0, |signed| (now - signed).num_hours())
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
        reader: Option<EmailReader>,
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
        }))
    }
}
