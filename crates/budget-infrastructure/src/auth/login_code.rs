//! Emailed sign-in codes: the code generator and the mailers
//! (`budget_domain::login_code`, `BUDGET-AUTH-GATE-1`).
//!
//! - [`OsRngLoginCodeGenerator`]: 6 digits from the OS CSPRNG, uniform (no
//!   modulo bias).
//! - [`MailgunLoginCodeMailer`]: sends the code through Mailgun's HTTP API. The
//!   API key is read from the secret vault (`mailgun-api-key`) at send time;
//!   the sender is `budget@<domain>` (the app's own address on the shared
//!   Mailgun domain, as the itinerary app uses `trips@`), and the recipients
//!   are fixed by configuration (`LOGIN_CODE_EMAILS`).
//! - [`FileLoginCodeMailer`]: LOCAL ONLY. Writes the code to a file readable
//!   only by the owner, for exercising the flow without sending email. The
//!   server refuses it on a deployment.
//!
//! No code, API key or response body is ever logged or put in an error.

use std::path::PathBuf;
use std::sync::Arc;

use argon2::password_hash::rand_core::{OsRng, RngCore};
use async_trait::async_trait;

use budget_domain::auth::{AuthError, SecretVault};
use budget_domain::login_code::{LoginCodeGenerator, LoginCodeMailer};

/// The vault secret holding the Mailgun sending key.
pub const MAILGUN_API_KEY_SECRET: &str = "mailgun-api-key";

/// The local part of the sender address: `budget@<MAILGUN_DOMAIN>`.
pub const LOGIN_CODE_SENDER: &str = "budget";

/// Mailgun's US-region API (the region `mg.zachary-ernst.dev` is set up in).
pub const MAILGUN_DEFAULT_BASE_URL: &str = "https://api.mailgun.net/v3";

/// Six uniformly random digits from the OS CSPRNG.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsRngLoginCodeGenerator;

impl LoginCodeGenerator for OsRngLoginCodeGenerator {
    fn generate(&self) -> String {
        // Rejection sampling: 4_294_000_000 is the largest multiple of
        // 1_000_000 below 2^32, so `v % 1_000_000` is uniform for v under it.
        const LIMIT: u32 = 4_294_000_000;
        loop {
            let v = OsRng.next_u32();
            if v < LIMIT {
                return format!("{:06}", v % 1_000_000);
            }
        }
    }
}

/// Sends sign-in codes through Mailgun.
pub struct MailgunLoginCodeMailer {
    http: reqwest::Client,
    base_url: String,
    domain: String,
    to: Vec<String>,
    vault: Arc<dyn SecretVault>,
}

impl MailgunLoginCodeMailer {
    /// A mailer sending from `budget@<domain>` to every address in `to` (one
    /// message), reading the API key from `vault`.
    ///
    /// # Errors
    /// [`AuthError::LoginCodeDelivery`] if `to` holds no address or the HTTP
    /// client cannot be built.
    pub fn new(
        base_url: &str,
        domain: &str,
        to: &[String],
        vault: Arc<dyn SecretVault>,
    ) -> Result<Self, AuthError> {
        let to: Vec<String> = to
            .iter()
            .map(|a| a.trim().to_owned())
            .filter(|a| !a.is_empty())
            .collect();
        if to.is_empty() {
            return Err(AuthError::LoginCodeDelivery(
                "no recipient address".to_owned(),
            ));
        }
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()
            .map_err(|e| AuthError::LoginCodeDelivery(format!("http client: {e}")))?;
        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_owned(),
            domain: domain.trim().to_owned(),
            to,
            vault,
        })
    }

    /// The Mailgun request for one code (built, not sent; testable offline).
    fn request(&self, api_key: &str, code: &str, valid_minutes: i64) -> reqwest::RequestBuilder {
        let url = format!("{}/{}/messages", self.base_url, self.domain);
        let from = format!("Budget Tracker <{LOGIN_CODE_SENDER}@{}>", self.domain);
        let text = login_code_email_text(code, valid_minutes);
        let mut fields: Vec<(&str, &str)> = vec![("from", from.as_str())];
        fields.extend(self.to.iter().map(|addr| ("to", addr.as_str())));
        fields.push(("subject", "Your Budget Tracker sign-in code"));
        fields.push(("text", text.as_str()));
        self.http
            .post(url)
            .basic_auth("api", Some(api_key))
            .form(&fields)
    }
}

/// The email body. Says what the code is for and what to do if it was not
/// expected.
#[must_use]
pub fn login_code_email_text(code: &str, valid_minutes: i64) -> String {
    format!(
        "Your Budget Tracker sign-in code is {code}\n\n\
         It works once and expires in {valid_minutes} minutes.\n\n\
         If you did not just sign in, someone has your password or one of \
         your devices. Do not share this code, and change your password."
    )
}

#[async_trait]
impl LoginCodeMailer for MailgunLoginCodeMailer {
    async fn send_login_code(&self, code: &str, valid_minutes: i64) -> Result<(), AuthError> {
        let api_key = self
            .vault
            .get_secret(MAILGUN_API_KEY_SECRET)
            .await
            .map_err(|_| AuthError::LoginCodeDelivery("mail key unavailable".to_owned()))?;
        let response = self
            .request(&api_key, code, valid_minutes)
            .send()
            .await
            .map_err(|e| AuthError::LoginCodeDelivery(format!("mail send: {}", e.without_url())))?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(AuthError::LoginCodeDelivery(format!(
                "mail provider answered {}",
                response.status()
            )))
        }
    }
}

/// LOCAL ONLY: writes each code to `path` (mode 0600) instead of emailing it.
pub struct FileLoginCodeMailer {
    path: PathBuf,
}

impl FileLoginCodeMailer {
    /// A mailer writing to `path`.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

#[async_trait]
impl LoginCodeMailer for FileLoginCodeMailer {
    async fn send_login_code(&self, code: &str, _valid_minutes: i64) -> Result<(), AuthError> {
        let path = self.path.clone();
        let line = format!("{code}\n");
        tokio::task::spawn_blocking(move || write_owner_only(&path, line.as_bytes()))
            .await
            .map_err(|_| AuthError::LoginCodeDelivery("code file task failed".to_owned()))?
            .map_err(|e| AuthError::LoginCodeDelivery(format!("code file: {}", e.kind())))
    }
}

fn write_owner_only(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::auth::EnvSecretVault;

    #[test]
    fn codes_are_six_digits() {
        let g = OsRngLoginCodeGenerator;
        for _ in 0..200 {
            let c = g.generate();
            assert_eq!(c.len(), 6, "{c}");
            assert!(c.chars().all(|ch| ch.is_ascii_digit()), "{c}");
        }
    }

    #[test]
    fn the_mailgun_request_posts_the_code_to_the_configured_address() {
        let vault = Arc::new(EnvSecretVault::from_env());
        let mailer = MailgunLoginCodeMailer::new(
            "https://api.mailgun.net/v3/",
            "mg.example.dev",
            &[
                "me@example.com".to_owned(),
                " other@example.org ".to_owned(),
            ],
            vault,
        )
        .unwrap();
        let req = mailer.request("key-123", "042917", 10).build().unwrap();
        assert_eq!(req.method(), reqwest::Method::POST);
        assert_eq!(
            req.url().as_str(),
            "https://api.mailgun.net/v3/mg.example.dev/messages"
        );
        let auth = req.headers().get(reqwest::header::AUTHORIZATION).unwrap();
        assert!(auth.to_str().unwrap().starts_with("Basic "));
        let body = String::from_utf8(req.body().unwrap().as_bytes().unwrap().to_vec()).unwrap();
        assert!(body.contains("to=me%40example.com"), "{body}");
        assert!(body.contains("to=other%40example.org"), "{body}");
        assert!(body.contains("042917"), "{body}");
        assert!(body.contains("budget%40mg.example.dev"), "{body}");
        assert!(
            !body.contains("key-123"),
            "the API key must not be in the body"
        );
    }

    #[test]
    fn a_mailer_needs_a_recipient() {
        let vault = Arc::new(EnvSecretVault::from_env());
        let mailer = MailgunLoginCodeMailer::new(
            MAILGUN_DEFAULT_BASE_URL,
            "mg.x.dev",
            &[" ".to_owned()],
            vault,
        );
        assert!(mailer.is_err());
    }

    #[tokio::test]
    async fn the_file_mailer_writes_an_owner_only_file() {
        let dir = std::env::temp_dir().join(format!("login-code-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("code");
        FileLoginCodeMailer::new(path.clone())
            .send_login_code("123456", 10)
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "123456\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
