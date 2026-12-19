//! Asking the Portal for post-quantum (ML-DSA-65) sign-in tokens: decision 6
//! of Companion Hub's ADR 004, "Capture clients ask for ML-DSA-65 themselves".
//!
//! * Before a sign-in, and on the first refresh after the app starts, read
//!   `GET <memory>/api/health`. When its `portalTokenAlgs` lists `ML-DSA-65`,
//!   send `ci_token_alg=ML-DSA-65` on the code exchange and on every refresh.
//!   Anything else (no field, no answer, a slow answer) means Ed25519, as
//!   before, and never stops a sign-in.
//! * A Memory in a Hub is reached through the Hub's gateway, which an older Hub
//!   uses to refuse ML-DSA-65 tokens. So a 401 for an ML-DSA-65 token gets one
//!   refresh without `ci_token_alg` and one retry, and that Memory is
//!   remembered as Ed25519-only for 24 hours (`AppConfig::ed25519_only_memories`).

use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::{Client, redirect};

use crate::config::AppConfig;
use crate::server_common;

/// The one value the Portal takes for `ci_token_alg`, besides `EdDSA`.
pub const ML_DSA_65: &str = "ML-DSA-65";

/// How long the health read may take. It sits in front of a sign-in.
const HEALTH_TIMEOUT: Duration = Duration::from_secs(3);

/// How long a Memory that refused an ML-DSA-65 token is asked for Ed25519 only.
pub fn ed25519_only_for() -> chrono::Duration {
    chrono::Duration::hours(24)
}

/// A Memory refused the token with 401. Carries the message the request would
/// have failed with anyway, so logs read as before.
#[derive(Debug)]
pub struct Unauthorized(pub String);

impl std::fmt::Display for Unauthorized {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unauthorized {}

/// `message` as an error, marked [`Unauthorized`] when `status` is 401.
pub fn http_error(status: reqwest::StatusCode, message: String) -> anyhow::Error {
    if status == reqwest::StatusCode::UNAUTHORIZED {
        anyhow::Error::new(Unauthorized(message))
    } else {
        anyhow::anyhow!(message)
    }
}

/// The key a Memory is remembered under.
fn memory_key(memory_url: &str) -> Option<String> {
    let key = memory_url.trim().trim_end_matches('/');
    (!key.is_empty()).then(|| key.to_string())
}

/// The `alg` of a JWT's header. Unverified: only the Memory checks signatures.
pub fn jwt_alg(token: &str) -> Option<String> {
    use base64::Engine;
    let header = token.split('.').next()?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(header)
        .ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value.get("alg")?.as_str().map(str::to_string)
}

pub fn is_ml_dsa(token: &str) -> bool {
    jwt_alg(token).as_deref() == Some(ML_DSA_65)
}

/// Whether the Memory at `memory_url` is remembered as Ed25519-only at `now`.
pub fn ed25519_only(config: &AppConfig, memory_url: &str, now: DateTime<Utc>) -> bool {
    memory_key(memory_url)
        .and_then(|key| config.ed25519_only_memories.get(&key).copied())
        .is_some_and(|until| now < until)
}

/// Remember the Memory at `memory_url` as Ed25519-only for 24 hours. Drops
/// entries that have run out.
pub fn remember_ed25519_only(config: &mut AppConfig, memory_url: &str, now: DateTime<Utc>) {
    config.ed25519_only_memories.retain(|_, until| now < *until);
    if let Some(key) = memory_key(memory_url) {
        config
            .ed25519_only_memories
            .insert(key, now + ed25519_only_for());
    }
}

/// Whether the Memory at `memory_url` lists ML-DSA-65 in `portalTokenAlgs`.
/// False on any failure, after at most `timeout`.
pub async fn memory_lists_ml_dsa(memory_url: &str, timeout: Duration) -> bool {
    let Some(url) = server_common::api_endpoint_urls(memory_url, "/api/health")
        .ok()
        .and_then(|urls| urls.into_iter().next())
    else {
        return false;
    };
    let Ok(client) = Client::builder()
        .no_proxy()
        .use_rustls_tls()
        .redirect(redirect::Policy::none())
        .timeout(timeout)
        .build()
    else {
        return false;
    };
    let read = async {
        let response = client.get(url).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        response.json::<serde_json::Value>().await.ok()
    };
    let Ok(Some(health)) = tokio::time::timeout(timeout, read).await else {
        return false;
    };
    health
        .get("portalTokenAlgs")
        .and_then(|algs| algs.as_array())
        .is_some_and(|algs| algs.iter().any(|alg| alg.as_str() == Some(ML_DSA_65)))
}

/// The `ci_token_alg` for a sign-in whose tokens go to the Memory at
/// `memory_url`: read from its health answer now.
pub async fn for_sign_in(
    config: &AppConfig,
    memory_url: &str,
    now: DateTime<Utc>,
) -> Option<&'static str> {
    if memory_key(memory_url).is_none() || ed25519_only(config, memory_url, now) {
        return None;
    }
    memory_lists_ml_dsa(memory_url, HEALTH_TIMEOUT)
        .await
        .then_some(ML_DSA_65)
}

/// The refresh loop's choice: the Memory's health is read on the first refresh
/// after the app starts (and again if the Memory changes), then kept.
#[derive(Debug, Default)]
pub struct RefreshChoice {
    asked: Option<(String, bool)>,
    timeout: Option<Duration>,
}

impl RefreshChoice {
    /// The `ci_token_alg` for a refresh of `config`'s session.
    pub async fn for_refresh(
        &mut self,
        config: &AppConfig,
        now: DateTime<Utc>,
    ) -> Option<&'static str> {
        let memory_url = &config.server.portal_url;
        let key = memory_key(memory_url)?;
        if ed25519_only(config, memory_url, now) {
            return None;
        }
        let lists = match &self.asked {
            Some((asked, lists)) if *asked == key => *lists,
            _ => {
                let timeout = self.timeout.unwrap_or(HEALTH_TIMEOUT);
                let lists = memory_lists_ml_dsa(memory_url, timeout).await;
                self.asked = Some((key, lists));
                lists
            }
        };
        lists.then_some(ML_DSA_65)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http;

    fn memory(status: u16, health: serde_json::Value) -> mock_http::Server {
        mock_http::Server::start(move |_, request| match request.path.as_str() {
            "/api/health" => (status, health.to_string()),
            _ => (404, "{}".into()),
        })
    }

    fn lists_both() -> serde_json::Value {
        serde_json::json!({ "status": "ok", "portalTokenAlgs": ["EdDSA", "ML-DSA-65"] })
    }

    fn health_reads(server: &mock_http::Server) -> usize {
        server
            .requests()
            .iter()
            .filter(|r| r.path == "/api/health")
            .count()
    }

    #[tokio::test]
    async fn a_memory_that_lists_ml_dsa_gets_asked_for_it() {
        let server = memory(200, lists_both());
        let config = AppConfig::default();
        let alg = for_sign_in(&config, &format!("{}/", server.origin), Utc::now()).await;
        assert_eq!(alg, Some(ML_DSA_65));
        let request = &server.requests()[0];
        assert_eq!(
            (request.method.as_str(), request.path.as_str()),
            ("GET", "/api/health")
        );
        assert_eq!(
            request.header("authorization"),
            None,
            "health needs no token"
        );
    }

    #[tokio::test]
    async fn anything_else_gets_ed25519() {
        let config = AppConfig::default();
        for (status, health) in [
            (200, serde_json::json!({ "status": "ok" })),
            (200, serde_json::json!({ "portalTokenAlgs": "ML-DSA-65" })),
            (200, serde_json::json!({ "portalTokenAlgs": ["EdDSA"] })),
            (500, lists_both()),
            (404, lists_both()),
        ] {
            let server = memory(status, health.clone());
            let alg = for_sign_in(&config, &server.origin, Utc::now()).await;
            assert_eq!(alg, None, "{status} {health}");
        }
        // Nothing listening there.
        let gone = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            format!("http://{}", listener.local_addr().unwrap())
        };
        assert_eq!(for_sign_in(&config, &gone, Utc::now()).await, None);
        // No Memory known yet.
        assert_eq!(for_sign_in(&config, "", Utc::now()).await, None);
    }

    #[tokio::test]
    async fn a_slow_memory_gets_ed25519_without_holding_up_the_sign_in() {
        let server = mock_http::Server::start(|_, _| {
            std::thread::sleep(Duration::from_secs(3));
            (200, lists_both().to_string())
        });
        let started = std::time::Instant::now();
        let lists = memory_lists_ml_dsa(&server.origin, Duration::from_millis(200)).await;
        assert!(!lists);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn an_ed25519_only_memory_is_asked_again_after_24_hours() {
        let server = memory(200, lists_both());
        let url = format!("{}/", server.origin);
        let now = Utc::now();
        let mut config = AppConfig::default();
        remember_ed25519_only(&mut config, &url, now);

        // The key is the base URL, with or without its trailing slash.
        assert!(ed25519_only(&config, &server.origin, now));
        assert_eq!(for_sign_in(&config, &url, now).await, None);
        assert_eq!(health_reads(&server), 0, "not even asked");
        let almost = now + ed25519_only_for() - chrono::Duration::minutes(1);
        assert_eq!(for_sign_in(&config, &url, almost).await, None);

        let later = now + ed25519_only_for();
        assert!(!ed25519_only(&config, &url, later));
        assert_eq!(for_sign_in(&config, &url, later).await, Some(ML_DSA_65));

        // Another Memory is not affected, and run-out entries are dropped.
        assert!(!ed25519_only(&config, "https://other.example.com/", now));
        remember_ed25519_only(&mut config, "https://other.example.com/", later);
        assert_eq!(config.ed25519_only_memories.len(), 1);
    }

    #[tokio::test]
    async fn the_refresh_loop_reads_health_once_per_run_and_memory() {
        let server = memory(200, lists_both());
        let mut config = AppConfig::default();
        config.server.portal_url = format!("{}/", server.origin);
        let mut choice = RefreshChoice::default();
        let now = Utc::now();

        assert_eq!(choice.for_refresh(&config, now).await, Some(ML_DSA_65));
        assert_eq!(choice.for_refresh(&config, now).await, Some(ML_DSA_65));
        assert_eq!(
            health_reads(&server),
            1,
            "every refresh asks, health is read once"
        );

        // Ed25519-only while remembered, asked for ML-DSA-65 again after.
        remember_ed25519_only(&mut config, &server.origin, now);
        assert_eq!(choice.for_refresh(&config, now).await, None);
        let later = now + ed25519_only_for();
        assert_eq!(choice.for_refresh(&config, later).await, Some(ML_DSA_65));

        // A Memory that does not list it: no parameter on any refresh.
        let old = memory(200, serde_json::json!({ "status": "ok" }));
        config.server.portal_url = old.origin.clone();
        assert_eq!(choice.for_refresh(&config, now).await, None);
        assert_eq!(choice.for_refresh(&config, now).await, None);
        assert_eq!(health_reads(&old), 1);

        // No Memory yet: nothing asked.
        config.server.portal_url.clear();
        assert_eq!(choice.for_refresh(&config, now).await, None);
    }

    #[tokio::test]
    async fn a_failed_health_read_on_refresh_is_ed25519() {
        let server = memory(503, lists_both());
        let mut config = AppConfig::default();
        config.server.portal_url = server.origin.clone();
        let mut choice = RefreshChoice {
            timeout: Some(Duration::from_millis(500)),
            ..RefreshChoice::default()
        };
        assert_eq!(choice.for_refresh(&config, Utc::now()).await, None);
    }

    #[test]
    fn reads_the_jwt_header_alg() {
        let ml_dsa = mock_http::jwt_with_alg(ML_DSA_65, serde_json::json!({}));
        assert!(is_ml_dsa(&ml_dsa));
        assert!(!is_ml_dsa(&mock_http::jwt(serde_json::json!({}))));
        assert_eq!(
            jwt_alg(&mock_http::jwt(serde_json::json!({}))).as_deref(),
            Some("EdDSA")
        );
        assert!(!is_ml_dsa("not-a-jwt"));
        assert!(!is_ml_dsa(&"a".repeat(64)));
    }

    #[test]
    fn only_a_401_is_marked_unauthorized() {
        let refused = http_error(
            reqwest::StatusCode::UNAUTHORIZED,
            "POST x → HTTP 401".into(),
        );
        assert!(refused.is::<Unauthorized>());
        assert_eq!(refused.to_string(), "POST x → HTTP 401");
        assert!(!http_error(reqwest::StatusCode::FORBIDDEN, "x".into()).is::<Unauthorized>());
    }
}
