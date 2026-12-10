//! Email received through Mailgun's inbound routes
//! (`docs/AMAZON_EMAIL_INGEST.md`): the posted message, its security checks,
//! and HTML bodies as text.

pub mod html;
pub mod mailgun;

pub use mailgun::{MailgunMessage, verify_signature};
