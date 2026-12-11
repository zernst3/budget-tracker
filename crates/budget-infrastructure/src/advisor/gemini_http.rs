//! One `generateContent` POST path for every Gemini call: retry a busy model,
//! then fall back down the allow-list (backlog item 26).
//!
//! Google's guidance (checked 2026-12-11, `ORCH-TRAINING-CUTOFF-1`;
//! aistudio.google.com/docs/troubleshooting and /docs/api-errors): retry only
//! transient errors (429, 408, 5xx) with exponential backoff plus jitter (about
//! 1s, then doubling) and a capped retry count; never retry 400, 402 or 403; a
//! 429 `quota_exceeded` means the quota is used up (no retry); a 404
//! `model_not_found` means "switch to another model". Moving on to another model
//! after a busy one is this app's own design: Google documents no model
//! fallback for 503.
//!
//! The API key rides only in the `x-goog-api-key` header and is redacted from
//! every logged or returned string (`BUDGET-PLAID-TOKEN-VAULT-1`).

use std::time::{Duration, Instant};

use budget_domain::portfolio::AdvisorError;

use super::gemini::{GEMINI_API_BASE, redact, summarize_gemini_error};

/// The env var that points every Gemini call at another base URL. Honoured
/// ONLY when `AI_MODE=local` (a developer's own key from `.env`), so a fake
/// Gemini server can exercise the retry and fallback path end to end. In
/// production the key never leaves for anything but Google.
pub const GEMINI_API_BASE_URL_ENV: &str = "GEMINI_API_BASE_URL";

/// The `generateContent` base for this process: [`GEMINI_API_BASE`] unless
/// `AI_MODE=local` and [`GEMINI_API_BASE_URL_ENV`] is set.
#[must_use]
pub(crate) fn api_base() -> String {
    let local = std::env::var("AI_MODE").is_ok_and(|m| m.trim().eq_ignore_ascii_case("local"));
    if local
        && let Ok(base) = std::env::var(GEMINI_API_BASE_URL_ENV)
        && !base.trim().is_empty()
    {
        return base.trim().trim_end_matches('/').to_owned();
    }
    GEMINI_API_BASE.to_owned()
}

/// How long to wait between attempts on one model, and when to stop starting
/// new attempts at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryPolicy {
    /// The wait before each retry of the SAME model; its length is the retry
    /// count. Each wait gets up to +50% random jitter when `jitter` is on.
    pub delays: Vec<Duration>,
    /// Whether to add jitter (off in tests so they are deterministic).
    pub jitter: bool,
    /// No new attempt (on any model) starts after this much time has passed
    /// since the first one, so the button never hangs for minutes.
    pub deadline: Duration,
    /// The longest server-suggested `retryDelay` (429) worth waiting for on the
    /// same model; a longer one moves on to the next model instead.
    pub max_server_delay: Duration,
}

impl RetryPolicy {
    /// The default for interactive calls: retry a busy model after ~1s and ~2s
    /// (Google's documented start of the exponential backoff), then move on.
    /// New attempts stop 90s after the first.
    #[must_use]
    pub fn interactive() -> Self {
        Self {
            delays: vec![Duration::from_secs(1), Duration::from_secs(2)],
            jitter: true,
            deadline: Duration::from_secs(90),
            max_server_delay: Duration::from_secs(10),
        }
    }

    /// No waiting at all (tests).
    #[must_use]
    pub fn immediate(retries: usize) -> Self {
        Self {
            delays: vec![Duration::ZERO; retries],
            jitter: false,
            deadline: Duration::from_mins(10),
            max_server_delay: Duration::from_secs(10),
        }
    }
}

/// A successful answer and who gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeminiAnswer {
    /// The raw `generateContent` response body.
    pub body: String,
    /// The model that answered.
    pub model_id: String,
    /// The models tried before it that were busy or unavailable, in order.
    pub skipped: Vec<String>,
}

/// What to do after one failed attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Next {
    /// Try the same model again (after the policy's wait, or the server's).
    RetrySame(Option<Duration>),
    /// This model will not answer now: go to the next one.
    Fallback,
    /// The request itself is wrong (400/401/402/403...): no model will help.
    Stop,
}

/// Classify a non-2xx response (`body` is the raw error body).
fn classify(status: u16, body: &str) -> Next {
    match status {
        429 => {
            let lower = body.to_ascii_lowercase();
            // A used-up quota does not come back by retrying (api-errors:
            // `quota_exceeded`, "wait for the reset"). The live body says
            // "You exceeded your current quota".
            if lower.contains("quota_exceeded") || lower.contains("exceeded your current quota") {
                Next::Fallback
            } else {
                Next::RetrySame(server_retry_delay(body))
            }
        }
        408 | 500 | 502 | 503 | 504 => Next::RetrySame(None),
        // A retired or unknown model id: "switch to another model".
        404 => Next::Fallback,
        _ => Next::Stop,
    }
}

/// The `retryDelay` a 429 body may carry (`error.details[].retryDelay`, e.g.
/// `"20s"` or `"1.5s"`). Optional: Google's docs do not promise it.
fn server_retry_delay(body: &str) -> Option<Duration> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    v.get("error")?
        .get("details")?
        .as_array()?
        .iter()
        .find_map(|d| d.get("retryDelay").and_then(serde_json::Value::as_str))
        .and_then(|s| s.trim().strip_suffix('s')?.parse::<f64>().ok())
        .filter(|secs| secs.is_finite() && *secs >= 0.0)
        .map(Duration::from_secs_f64)
}

/// Up to +50% of `base`, from the clock's nanoseconds (no `rand` dependency;
/// jitter only needs to spread retries, not be unpredictable).
fn jittered(base: Duration, jitter: bool) -> Duration {
    if !jitter || base.is_zero() {
        return base;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let frac = f64::from(nanos % 1000) / 2000.0; // 0.0..0.5
    base + base.mul_f64(frac)
}

/// One failed attempt, for the log and the final error.
fn short_status(status: u16) -> String {
    match status {
        429 => "429 rate limited".to_owned(),
        503 => "503 busy".to_owned(),
        404 => "404 not found".to_owned(),
        s => format!("http {s}"),
    }
}

/// POST `body` to `generateContent` on each of `models` in order: retry a busy
/// model per `policy`, then fall back to the next. Returns the first answer.
///
/// # Errors
/// - [`AdvisorError::Api`] at once for a request no model can fix (400, 401,
///   402, 403...).
/// - [`AdvisorError::RateLimited`] when every model was refused by quota or
///   rate limit; [`AdvisorError::Unavailable`] when every model was busy, timed
///   out or unreachable (or `models` is empty). Both name each model's last
///   failure.
pub(crate) async fn post_generate(
    http: &reqwest::Client,
    base: &str,
    api_key: &str,
    models: &[String],
    op_label: &str,
    body: &serde_json::Value,
    policy: &RetryPolicy,
) -> Result<GeminiAnswer, AdvisorError> {
    if !carries_no_fabrication_rule(body) {
        // Every Gemini request leads with the rule (owner, 2026-12-08); this is
        // the one path all of them take, so the check lives here.
        return Err(AdvisorError::Api(format!(
            "{op_label}: refusing a Gemini request without the no-fabrication rule"
        )));
    }
    let started = Instant::now();
    let mut failures: Vec<String> = Vec::new();
    let mut all_rate_limited = true;

    'models: for model_id in models {
        if started.elapsed() >= policy.deadline {
            break;
        }
        let url = format!("{base}/{model_id}:generateContent");
        let mut retry = 0usize;
        loop {
            let failed =
                match attempt(http, &url, api_key, model_id, op_label, body, retry + 1).await {
                    Ok(text) => {
                        let skipped = models
                            .iter()
                            .take_while(|m| *m != model_id)
                            .cloned()
                            .collect();
                        return Ok(GeminiAnswer {
                            body: text,
                            model_id: model_id.clone(),
                            skipped,
                        });
                    }
                    Err(failed) => failed,
                };
            all_rate_limited &= failed.rate_limited;

            match failed.next {
                Next::Stop => {
                    return Err(AdvisorError::Api(format!(
                        "gemini {} on {model_id}",
                        failed.what
                    )));
                }
                Next::Fallback => {
                    failures.push(format!("{model_id} ({})", failed.what));
                    continue 'models;
                }
                Next::RetrySame(server_delay) => {
                    let wait = match (server_delay, policy.delays.get(retry)) {
                        (_, None) => None,
                        (Some(s), Some(_)) if s > policy.max_server_delay => None,
                        (Some(s), Some(_)) => Some(s),
                        (None, Some(d)) => Some(jittered(*d, policy.jitter)),
                    };
                    match wait {
                        Some(w) if started.elapsed() + w < policy.deadline => {
                            retry += 1;
                            tokio::time::sleep(w).await;
                        }
                        _ => {
                            failures.push(format!("{model_id} ({})", failed.what));
                            continue 'models;
                        }
                    }
                }
            }
        }
    }

    if models.is_empty() {
        return Err(AdvisorError::Unavailable(
            "no Gemini models configured in GEMINI_MODEL_IDS".to_owned(),
        ));
    }
    let untried: Vec<&str> = models
        .iter()
        .skip(failures.len())
        .map(String::as_str)
        .collect();
    let mut summary = failures.join(", ");
    if !untried.is_empty() {
        let _ = std::fmt::Write::write_fmt(
            &mut summary,
            format_args!("; not tried before the time limit: {}", untried.join(", ")),
        );
    }
    Err(if all_rate_limited && !failures.is_empty() {
        AdvisorError::RateLimited(format!("gemini refused every model: {summary}"))
    } else {
        AdvisorError::Unavailable(format!("gemini busy on every model: {summary}"))
    })
}

/// Whether `body`'s system instruction carries [`super::NO_FABRICATION_RULE`]
/// (either JSON spelling: `systemInstruction` or `system_instruction`).
fn carries_no_fabrication_rule(body: &serde_json::Value) -> bool {
    ["systemInstruction", "system_instruction"]
        .iter()
        .filter_map(|k| body.get(*k)?.get("parts")?.as_array())
        .flatten()
        .filter_map(|p| p.get("text").and_then(serde_json::Value::as_str))
        .any(|t| t.contains(super::NO_FABRICATION_RULE))
}

/// One failed attempt: what happened (for the log and the final error), what
/// to do next, and whether it was a 429.
struct Failed {
    what: String,
    next: Next,
    rate_limited: bool,
}

/// One POST to one model. `Ok` carries the success body.
async fn attempt(
    http: &reqwest::Client,
    url: &str,
    api_key: &str,
    model_id: &str,
    op_label: &str,
    body: &serde_json::Value,
    attempt: usize,
) -> Result<String, Failed> {
    match http
        .post(url)
        .header("x-goog-api-key", api_key)
        .json(body)
        .send()
        .await
    {
        Ok(response) => {
            let status = response.status();
            if status.is_success() {
                return response.text().await.map_err(|e| Failed {
                    what: format!("unreadable answer: {}", redact(&e.to_string(), api_key)),
                    next: Next::RetrySame(None),
                    rate_limited: false,
                });
            }
            let err_body = response.text().await.unwrap_or_default();
            let detail = summarize_gemini_error(&err_body, api_key);
            tracing::warn!(
                %status, model = %model_id, op = %op_label, attempt, %detail,
                "gemini http error"
            );
            let code = status.as_u16();
            Err(Failed {
                what: short_status(code),
                next: classify(code, &err_body),
                rate_limited: code == 429,
            })
        }
        Err(e) => {
            let msg = redact(&e.to_string(), api_key);
            tracing::warn!(
                model = %model_id, op = %op_label, attempt, error = %msg,
                "gemini transport error"
            );
            Err(Failed {
                what: if e.is_timeout() {
                    "timed out"
                } else {
                    "unreachable"
                }
                .to_owned(),
                next: Next::RetrySame(None),
                rate_limited: false,
            })
        }
    }
}

/// The models to try for a call that chose `chosen`: it, then every model AFTER
/// it in the allow-list order (never a bigger model above it). A `chosen` not
/// in the list is tried alone.
#[must_use]
pub fn fallback_chain(chosen: &str, allowed: &[String]) -> Vec<String> {
    match allowed.iter().position(|m| m == chosen) {
        Some(i) => allowed[i..].to_vec(),
        None => vec![chosen.to_owned()],
    }
}

#[cfg(test)]
#[path = "gemini_http_tests.rs"]
pub(crate) mod tests;
