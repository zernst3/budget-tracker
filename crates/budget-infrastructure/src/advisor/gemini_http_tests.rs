//! Retry and fallback against a scripted fake Gemini server (backlog item 26).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;

const OK_BODY: &str = r#"{"candidates":[{"content":{"parts":[{"text":"{}"}]}}]}"#;
const BUSY_BODY: &str =
    r#"{"error":{"code":503,"message":"This model is currently experiencing high demand."}}"#;
const QUOTA_BODY: &str = r#"{"error":{"code":429,"message":"You exceeded your current quota, please check your plan and billing details."}}"#;
const KEY: &str = "TEST-KEY-not-real";

/// A fake Gemini: each request pops the next scripted `(status, body)` and
/// records the requested path and whether the key header arrived.
pub(crate) struct FakeGemini {
    pub(crate) base: String,
    pub(crate) paths: Arc<Mutex<Vec<String>>>,
}

pub(crate) async fn fake_gemini(script: Vec<(u16, &'static str)>) -> FakeGemini {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let script = Arc::new(Mutex::new(VecDeque::from(script)));
    let paths = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&paths);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let script = Arc::clone(&script);
            let seen = Arc::clone(&seen);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read headers, then Content-Length bytes of body.
                let (head_end, content_len) = loop {
                    let n = sock.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_ascii_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .map_or(0, |v| v.trim().parse::<usize>().unwrap());
                        break (pos + 4, len);
                    }
                };
                while buf.len() < head_end + content_len {
                    let n = sock.read(&mut chunk).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let path = head.split_whitespace().nth(1).unwrap_or("").to_owned();
                let has_key = head
                    .to_ascii_lowercase()
                    .contains("x-goog-api-key: test-key-not-real");
                seen.lock().unwrap().push(format!("{path} key={has_key}"));
                let (status, body) = script.lock().unwrap().pop_front().unwrap_or((500, "{}"));
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
                sock.shutdown().await.ok();
            });
        }
    });
    FakeGemini {
        base: format!("http://{addr}/v1beta/models"),
        paths,
    }
}

fn body() -> serde_json::Value {
    serde_json::json!({
        "systemInstruction": { "parts": [{ "text": super::super::NO_FABRICATION_RULE }] },
        "contents": [],
    })
}

fn models() -> Vec<String> {
    vec!["big".to_owned(), "mid".to_owned(), "lite".to_owned()]
}

fn requested(fake: &FakeGemini) -> Vec<String> {
    fake.paths
        .lock()
        .unwrap()
        .iter()
        .map(|p| {
            assert!(
                p.ends_with("key=true"),
                "every request carries the key header: {p}"
            );
            p.trim_start_matches("/v1beta/models/")
                .split(':')
                .next()
                .unwrap()
                .to_owned()
        })
        .collect()
}

async fn run(
    fake: &FakeGemini,
    models: &[String],
    policy: &RetryPolicy,
) -> Result<GeminiAnswer, AdvisorError> {
    post_generate(
        &reqwest::Client::new(),
        &fake.base,
        KEY,
        models,
        "test",
        &body(),
        policy,
    )
    .await
}

#[tokio::test]
async fn a_busy_model_is_retried_and_then_answers() {
    let fake = fake_gemini(vec![(503, BUSY_BODY), (503, BUSY_BODY), (200, OK_BODY)]).await;
    let answer = run(&fake, &models(), &RetryPolicy::immediate(2))
        .await
        .unwrap();
    assert_eq!(answer.model_id, "big");
    assert!(answer.skipped.is_empty());
    assert_eq!(answer.body, OK_BODY);
    assert_eq!(requested(&fake), vec!["big", "big", "big"]);
}

#[tokio::test]
async fn a_model_still_busy_after_its_retries_falls_back_to_the_next() {
    let fake = fake_gemini(vec![
        (503, BUSY_BODY),
        (503, BUSY_BODY),
        (503, BUSY_BODY),
        (200, OK_BODY),
    ])
    .await;
    let answer = run(&fake, &models(), &RetryPolicy::immediate(2))
        .await
        .unwrap();
    assert_eq!(answer.model_id, "mid");
    assert_eq!(answer.skipped, vec!["big".to_owned()]);
    assert_eq!(requested(&fake), vec!["big", "big", "big", "mid"]);
}

#[tokio::test]
async fn every_model_busy_is_unavailable_and_names_each_model() {
    let fake = fake_gemini(vec![(503, BUSY_BODY); 9]).await;
    let err = run(&fake, &models(), &RetryPolicy::immediate(2))
        .await
        .unwrap_err();
    let AdvisorError::Unavailable(msg) = err else {
        panic!("expected Unavailable, got {err:?}");
    };
    assert!(
        msg.contains("big (503 busy)")
            && msg.contains("mid (503 busy)")
            && msg.contains("lite (503 busy)"),
        "{msg}"
    );
    assert!(!msg.contains(KEY));
    assert_eq!(requested(&fake).len(), 9);
}

#[tokio::test]
async fn a_used_up_quota_is_not_retried_on_the_same_model() {
    let fake = fake_gemini(vec![(429, QUOTA_BODY), (200, OK_BODY)]).await;
    let answer = run(&fake, &models(), &RetryPolicy::immediate(2))
        .await
        .unwrap();
    assert_eq!(answer.model_id, "mid");
    assert_eq!(requested(&fake), vec!["big", "mid"]);
}

#[tokio::test]
async fn every_model_out_of_quota_is_rate_limited() {
    let fake = fake_gemini(vec![(429, QUOTA_BODY); 3]).await;
    let err = run(&fake, &models(), &RetryPolicy::immediate(2))
        .await
        .unwrap_err();
    assert!(matches!(err, AdvisorError::RateLimited(_)), "{err:?}");
    assert_eq!(requested(&fake), vec!["big", "mid", "lite"]);
}

#[tokio::test]
async fn a_bad_request_stops_at_once_without_trying_other_models() {
    for status in [400u16, 401, 403] {
        let fake = fake_gemini(vec![(status, "{}"), (200, OK_BODY)]).await;
        let err = run(&fake, &models(), &RetryPolicy::immediate(2))
            .await
            .unwrap_err();
        assert!(matches!(err, AdvisorError::Api(_)), "{status}: {err:?}");
        assert_eq!(requested(&fake), vec!["big"], "{status}");
    }
}

#[tokio::test]
async fn a_retired_model_404_moves_on_without_retrying() {
    let fake = fake_gemini(vec![(404, "{}"), (200, OK_BODY)]).await;
    let answer = run(&fake, &models(), &RetryPolicy::immediate(2))
        .await
        .unwrap();
    assert_eq!(answer.model_id, "mid");
    assert_eq!(requested(&fake), vec!["big", "mid"]);
}

#[tokio::test]
async fn no_new_attempt_starts_after_the_deadline() {
    let fake = fake_gemini(vec![(503, BUSY_BODY); 9]).await;
    let policy = RetryPolicy {
        delays: vec![Duration::from_millis(300); 2],
        jitter: false,
        deadline: Duration::from_millis(200),
        max_server_delay: Duration::from_secs(10),
    };
    let err = run(&fake, &models(), &policy).await.unwrap_err();
    // The 300ms wait would cross the 200ms deadline, so "big" is not retried;
    // "mid" and "lite" each get one try (no wait before a model's first try).
    assert_eq!(requested(&fake), vec!["big", "mid", "lite"]);
    assert!(matches!(err, AdvisorError::Unavailable(_)));
}

#[tokio::test]
async fn an_unreachable_server_is_unavailable_not_a_hang() {
    // Bind then drop: nothing listens on this port.
    let addr = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let err = post_generate(
        &reqwest::Client::new(),
        &format!("http://{addr}/v1beta/models"),
        KEY,
        &models(),
        "test",
        &body(),
        &RetryPolicy::immediate(1),
    )
    .await
    .unwrap_err();
    let AdvisorError::Unavailable(msg) = err else {
        panic!("{err:?}");
    };
    assert!(msg.contains("big (unreachable)"), "{msg}");
}

#[tokio::test]
async fn a_request_without_the_no_fabrication_rule_is_never_sent() {
    let fake = fake_gemini(vec![(200, OK_BODY)]).await;
    for bare in [
        serde_json::json!({"contents": []}),
        serde_json::json!({"systemInstruction": {"parts": [{"text": "be nice"}]}}),
    ] {
        let err = post_generate(
            &reqwest::Client::new(),
            &fake.base,
            KEY,
            &models(),
            "test",
            &bare,
            &RetryPolicy::immediate(0),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AdvisorError::Api(_)), "{err:?}");
    }
    assert!(requested(&fake).is_empty(), "nothing reached the server");
    let snake = serde_json::json!({
        "system_instruction": { "parts": [{ "text": super::super::with_no_fabrication_rule("x") }] },
    });
    assert!(carries_no_fabrication_rule(&snake));
}

#[test]
fn server_retry_delay_reads_the_429_detail() {
    let body = r#"{"error":{"code":429,"details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"1.5s"}]}}"#;
    assert_eq!(server_retry_delay(body), Some(Duration::from_millis(1500)));
    assert_eq!(server_retry_delay("{}"), None);
    assert_eq!(server_retry_delay("not json"), None);
    assert_eq!(
        classify(429, body),
        Next::RetrySame(Some(Duration::from_millis(1500)))
    );
}

#[test]
fn the_fallback_chain_only_goes_down_the_list() {
    let allowed = models();
    assert_eq!(fallback_chain("big", &allowed), allowed);
    assert_eq!(fallback_chain("mid", &allowed), vec!["mid", "lite"]);
    assert_eq!(fallback_chain("lite", &allowed), vec!["lite"]);
    assert_eq!(fallback_chain("other", &allowed), vec!["other"]);
}

#[test]
fn jitter_adds_at_most_half() {
    let base = Duration::from_secs(2);
    for _ in 0..50 {
        let j = jittered(base, true);
        assert!(j >= base && j <= base + Duration::from_secs(1));
    }
    assert_eq!(jittered(base, false), base);
}
