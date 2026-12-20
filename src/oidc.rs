//! Portal sign-in via OpenID Connect **Authorization Code + PKCE** — the same
//! scheme CI-Import-Tools and CI-Server use. Everything is discovery-driven
//! (`<issuer>/.well-known/openid-configuration`), so only the issuer URL and
//! client id change between deployments.
//!
//! Desktop flow (RFC 8252 native app):
//! 1. generate a PKCE verifier + S256 challenge, a `state`, and a `nonce`
//! 2. bind a one-shot loopback HTTP server on the redirect port
//! 3. open the system browser at the authorization endpoint
//! 4. the portal redirects back to `http://127.0.0.1:<port>/callback?code=…`
//! 5. exchange the code (+ verifier) at the token endpoint for tokens
//! 6. decode the `id_token` claims for the signed-in user
//!
//! The returned `id_token` is the JWKS-signed JWT CI-Server validates; the
//! applet forwards it as `Authorization: Bearer …` on ingest.
//!
//! For a self-hosted Memory the code exchange also names it with `resource`
//! (RFC 8707), so the id_token is addressed to that Memory
//! ([`ResourceRequest`]).
//!
//! A few discovery fields (`jwks_uri`, `userinfo_endpoint`,
//! `end_session_endpoint`) and the `exp` claim are decoded for completeness but
//! not yet consumed.
#![allow(dead_code)]

use std::time::Duration;

use anyhow::{Context, Result, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use reqwest::{Client, Url};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

use crate::config::OidcConfig;

/// How long we wait for the user to complete the browser login.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Clone, Deserialize)]
pub struct Discovery {
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    #[serde(default)]
    pub userinfo_endpoint: Option<String>,
    #[serde(default)]
    pub end_session_endpoint: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TokenSet {
    pub access_token: String,
    #[serde(default)]
    pub id_token: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub expires_in: Option<i64>,
    #[serde(default)]
    pub scope: Option<String>,
}

/// Claims we read out of the `id_token` (no signature check needed — we got it
/// straight from the token endpoint over TLS; CI-Server verifies the signature).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct IdClaims {
    #[serde(default)]
    pub sub: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub exp: Option<i64>,
}

pub struct LoginOutcome {
    pub tokens: TokenSet,
    pub claims: IdClaims,
    /// The id_token is addressed to the requested `resource`.
    pub addressed: bool,
}

/// The appliance a sign-in's id_token is for, named at the code exchange: the
/// one place the Portal honours `resource`.
#[derive(Debug, Clone, Copy)]
pub struct ResourceRequest<'a> {
    pub resource: &'a str,
    /// When the Portal refuses it, finish the sign-in unaddressed instead of
    /// failing.
    pub optional: bool,
}

/// The Portal would not address this sign-in to the requested `resource`.
#[derive(Debug)]
pub struct ResourceRefused;

impl std::fmt::Display for ResourceRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the portal would not address this sign-in to that resource")
    }
}

impl std::error::Error for ResourceRefused {}

// ── PKCE / random ───────────────────────────────────────────────────────────

/// `n` bytes of CSPRNG randomness, base64url-encoded. Uses UUID v4 (getrandom)
/// as the entropy source so we don't add a crypto-rng dependency.
fn random_b64url(n: usize) -> String {
    let mut buf = Vec::with_capacity(n.div_ceil(16) * 16);
    while buf.len() < n {
        buf.extend_from_slice(Uuid::new_v4().as_bytes());
    }
    buf.truncate(n);
    URL_SAFE_NO_PAD.encode(buf)
}

/// A PKCE verifier and its S256 challenge.
pub fn pkce_pair() -> (String, String) {
    let verifier = random_b64url(32);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

// ── Discovery / endpoints ───────────────────────────────────────────────────

pub async fn discover(client: &Client, issuer: &str) -> Result<Discovery> {
    let url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let resp = client
        .get(&url)
        .header("accept", "application/json")
        .send()
        .await
        .with_context(|| format!("OIDC discovery request to {url}"))?;
    if !resp.status().is_success() {
        bail!("OIDC discovery failed: {url} → HTTP {}", resp.status());
    }
    resp.json().await.context("parsing OIDC discovery document")
}

pub fn authorize_url(
    disco: &Discovery,
    cfg: &OidcConfig,
    state: &str,
    nonce: &str,
    challenge: &str,
) -> Result<String> {
    let mut u =
        Url::parse(&disco.authorization_endpoint).context("parsing authorization endpoint")?;
    u.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &cfg.client_id)
        .append_pair("redirect_uri", &cfg.redirect_uri)
        .append_pair("scope", &cfg.scopes)
        .append_pair("state", state)
        .append_pair("nonce", nonce)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256");
    Ok(u.to_string())
}

pub async fn exchange_code(
    client: &Client,
    disco: &Discovery,
    cfg: &OidcConfig,
    code: &str,
    verifier: &str,
    resource: Option<&str>,
    token_alg: Option<&str>,
) -> Result<TokenSet> {
    let mut params = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", cfg.redirect_uri.as_str()),
        ("client_id", cfg.client_id.as_str()),
        ("code_verifier", verifier),
    ];
    if let Some(resource) = resource {
        params.push(("resource", resource));
    }
    if let Some(alg) = token_alg {
        params.push(("ci_token_alg", alg));
    }
    let resp = client
        .post(&disco.token_endpoint)
        .header("accept", "application/json")
        .form(&params)
        .send()
        .await
        .context("token exchange request")?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        if resource.is_some() && error_code(&body).as_deref() == Some("invalid_target") {
            return Err(ResourceRefused.into());
        }
        bail!("token exchange failed: HTTP {status}{}", trim_body(&body));
    }
    resp.json().await.context("parsing token response")
}

/// Exchange the code, naming `request`'s resource when there is one. Returns the
/// tokens and whether the id_token is addressed to it.
async fn exchange_addressed(
    client: &Client,
    disco: &Discovery,
    cfg: &OidcConfig,
    code: &str,
    verifier: &str,
    request: Option<ResourceRequest<'_>>,
    token_alg: Option<&str>,
) -> Result<(TokenSet, bool)> {
    let Some(request) = request else {
        let tokens = exchange_code(client, disco, cfg, code, verifier, None, token_alg).await?;
        return Ok((tokens, false));
    };
    let addressed = Some(request.resource);
    match exchange_code(client, disco, cfg, code, verifier, addressed, token_alg).await {
        Ok(tokens) => {
            // A Portal that ignores `resource` answers with an unaddressed token.
            let addressed = tokens
                .id_token
                .as_deref()
                .is_some_and(|jwt| addressed_to(jwt, request.resource));
            if !addressed && !request.optional {
                return Err(ResourceRefused.into());
            }
            Ok((tokens, addressed))
        }
        // The Portal refuses the resource before consuming the code, so the same
        // code can finish the sign-in without it.
        Err(err) if request.optional && err.is::<ResourceRefused>() => {
            let tokens = exchange_code(client, disco, cfg, code, verifier, None, token_alg).await?;
            Ok((tokens, false))
        }
        Err(err) => Err(err),
    }
}

/// Whether an id_token's `aud` names `resource`. Unverified, like
/// [`decode_id_claims`]: the Memory it goes to verifies the signature.
pub fn addressed_to(id_token: &str, resource: &str) -> bool {
    let Some(claims) = id_token
        .split('.')
        .nth(1)
        .and_then(|payload| URL_SAFE_NO_PAD.decode(payload).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
    else {
        return false;
    };
    match claims.get("aud") {
        Some(serde_json::Value::String(aud)) => aud == resource,
        Some(serde_json::Value::Array(all)) => all.iter().any(|a| a.as_str() == Some(resource)),
        _ => false,
    }
}

/// Refresh the session. `token_alg` is sent as `ci_token_alg` (see
/// [`crate::token_alg`]): the Portal keeps nothing with the grant, so it is sent
/// on every refresh that wants it.
pub async fn refresh(
    client: &Client,
    disco: &Discovery,
    cfg: &OidcConfig,
    refresh_token: &str,
    token_alg: Option<&str>,
) -> Result<TokenSet> {
    let mut params = vec![
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
        ("client_id", cfg.client_id.as_str()),
    ];
    if let Some(alg) = token_alg {
        params.push(("ci_token_alg", alg));
    }
    let resp = client
        .post(&disco.token_endpoint)
        .header("accept", "application/json")
        .form(&params)
        .send()
        .await
        .context("token refresh request")?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        bail!("token refresh failed: HTTP {status}{}", trim_body(&body));
    }
    resp.json()
        .await
        .context("parsing refreshed token response")
}

/// Decode the (unverified) claims from an `id_token` JWT payload segment.
pub fn decode_id_claims(id_token: &str) -> Result<IdClaims> {
    let payload = id_token
        .split('.')
        .nth(1)
        .context("id_token is not a JWT (missing payload segment)")?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload)
        .context("base64url-decoding id_token payload")?;
    serde_json::from_slice(&bytes).context("parsing id_token claims")
}

/// Whether a token with the given expiry should be refreshed now: true when it
/// expires within `skew` of `now`. Unknown expiry → false (don't churn).
pub fn token_expiring(
    expires_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    skew: chrono::Duration,
) -> bool {
    match expires_at {
        Some(exp) => exp <= now + skew,
        None => false,
    }
}

/// Summarise a failed token-endpoint response.
///
/// Only the OAuth 2.0 `error` code (RFC 6749 §5.2) is kept. It is a fixed
/// vocabulary — `invalid_grant`, `invalid_client`, … — and it is the whole
/// diagnosis. Everything else the provider sends is dropped: `error_description`
/// is free text that in practice carries the user's email, tenant and device
/// name, and this string ends up in an `anyhow` chain that a panic can hand to
/// crash reporting. Redacting it downstream is a race we do not need to run —
/// it is cheaper never to put it in the error at all.
///
/// Also note the previous version sliced `&b[..300]` on a byte index, which
/// panicked outright on a non-ASCII body (a Spanish `error_description` is
/// enough), and Rust's boundary panic quotes the offending string — turning the
/// whole response body into a panic payload.
fn trim_body(body: &str) -> String {
    match error_code(body) {
        Some(code) => format!(" — {code}"),
        None => String::new(),
    }
}

/// The OAuth `error` code of a token-endpoint failure, if it has a well-formed one.
fn error_code(body: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .as_ref()
        .and_then(|v| v.get("error"))
        .and_then(|e| e.as_str())
        .map(str::trim)
        .filter(|e| !e.is_empty() && e.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .map(str::to_owned)
}

// ── Loopback callback server ────────────────────────────────────────────────

/// Bind the loopback listener for the redirect. Done *before* opening the
/// browser so the redirect can never race the bind.
/// Bind the loopback callback listener, returning it alongside the redirect URI
/// that actually applies.
///
/// Port 0 means "let the OS pick", which is the default: a fixed port fails
/// outright if anything else already holds it, and a capture app that cannot
/// sign in because some unrelated process owns 49473 is a bad failure. The
/// Portal validates the redirect per request and accepts any 127.0.0.0/8 port,
/// so the URI legitimately differs on every sign-in — which is exactly why the
/// resolved value has to be threaded through the authorize call *and* the token
/// exchange rather than read from config twice.
async fn bind_loopback(redirect_uri: &str) -> Result<(TcpListener, String)> {
    let mut url = Url::parse(redirect_uri).context("parsing oidc.redirect_uri")?;
    let requested = url
        .port()
        .context("oidc.redirect_uri must include a port, e.g. http://127.0.0.1:0/callback")?;
    let addr = format!("127.0.0.1:{requested}");
    let listener = TcpListener::bind(&addr)
        .await
        .with_context(|| format!("binding loopback {addr} for the OIDC callback"))?;

    if requested == 0 {
        let port = listener
            .local_addr()
            .context("reading the bound loopback port")?
            .port();
        url.set_port(Some(port))
            .map_err(|_| anyhow::anyhow!("could not apply the bound port to the redirect URI"))?;
    }

    Ok((listener, url.to_string()))
}

/// Branded success/error page for the loopback OIDC callback (Capture dark tokens).
fn oidc_callback_page(ok: bool) -> String {
    // Chroma mark as a data-URI — the callback is a one-shot loopback response,
    // so we cannot serve a second /logo.png fetch after the page loads.
    const LOGO_PNG: &[u8] = include_bytes!("../assets/ci-logo-chroma.png");
    let logo_src = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(LOGO_PNG)
    );

    let (title, lead, detail, accent) = if ok {
        (
            "Signed in",
            "You're connected to Companion Capture.",
            "You can close this tab and return to the app.",
            "#58ebbf",
        )
    } else {
        (
            "Sign-in failed",
            "Companion Capture could not finish signing in.",
            "Close this tab and try again from the app.",
            "#ef7070",
        )
    };

    format!(
        r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8"/>
<meta name="viewport" content="width=device-width, initial-scale=1"/>
<title>Companion Capture — {title}</title>
<style>
  :root {{
    --bg: #041620;
    --card: #0a222e;
    --text: #f5f8fa;
    --muted: #8f98a3;
    --primary: #abd4d8;
    --accent: {accent};
    --radius: 0.625rem;
    --font: "Montserrat", system-ui, -apple-system, sans-serif;
  }}
  * {{ box-sizing: border-box; }}
  body {{
    margin: 0; min-height: 100vh; display: grid; place-items: center;
    background: var(--bg); color: var(--text); font-family: var(--font);
    background-image: radial-gradient(ellipse at 50% 0%, #0a222e 0%, #041620 55%);
  }}
  main {{
    width: min(22rem, calc(100% - 2rem));
    background: var(--card); border: 1px solid #2c676d; border-radius: var(--radius);
    padding: 2rem 1.5rem 1.75rem; text-align: center;
    box-shadow: 0 12px 40px rgba(0,0,0,0.35);
  }}
  .mark {{ margin: 0 auto 1.25rem; width: 56px; height: 56px; }}
  .mark img {{ display: block; width: 56px; height: 56px; border-radius: 50%; }}
  h1 {{ margin: 0 0 0.5rem; font-size: 1.35rem; font-weight: 600; color: var(--primary); }}
  .lead {{ margin: 0 0 0.35rem; color: var(--text); font-size: 0.95rem; }}
  .detail {{ margin: 0; color: var(--muted); font-size: 0.85rem; line-height: 1.45; }}
  .bar {{ height: 3px; width: 3rem; margin: 1.25rem auto 0; border-radius: 999px; background: var(--accent); }}
</style>
</head>
<body>
<main>
  <div class="mark" aria-hidden="true"><img src="{logo_src}" alt=""/></div>
  <h1>{title}</h1>
  <p class="lead">{lead}</p>
  <p class="detail">{detail}</p>
  <div class="bar" aria-hidden="true"></div>
</main>
</body>
</html>
"##
    )
}

/// Accept one request on the loopback listener and pull `code` / `state` from
/// the query string, replying with a small "you can close this" page.
async fn accept_code(listener: TcpListener) -> Result<(String, Option<String>)> {
    let (mut sock, _) = listener.accept().await.context("accepting OIDC callback")?;

    let mut buf = vec![0u8; 16 * 1024];
    let n = sock
        .read(&mut buf)
        .await
        .context("reading OIDC callback request")?;
    let req = String::from_utf8_lossy(&buf[..n]);
    let request_target = req
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("");
    let query = request_target.split_once('?').map(|(_, q)| q).unwrap_or("");

    let mut code = None;
    let mut state = None;
    let mut err = None;
    // Reuse Url's parser for robust percent-decoding.
    if let Ok(parsed) = Url::parse(&format!("http://localhost/?{query}")) {
        for (k, v) in parsed.query_pairs() {
            match k.as_ref() {
                "code" => code = Some(v.into_owned()),
                "state" => state = Some(v.into_owned()),
                "error" => err = Some(v.into_owned()),
                _ => {}
            }
        }
    }

    let ok = code.is_some() && err.is_none();
    let body = oidc_callback_page(ok);
    let resp = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = sock.write_all(resp.as_bytes()).await;
    let _ = sock.flush().await;

    if let Some(e) = err {
        bail!("portal returned an authorization error: {e}");
    }
    let code = code.context("authorization callback did not include a code")?;
    Ok((code, state))
}

// ── Orchestration ───────────────────────────────────────────────────────────

/// Run the full interactive login. `open_browser` is invoked with the
/// authorization URL (the caller opens it in the system browser). With
/// `resource`, the id_token is asked to be addressed to that appliance. With
/// `token_alg`, the code exchange sends it as `ci_token_alg`.
pub async fn login(
    cfg: &OidcConfig,
    resource: Option<ResourceRequest<'_>>,
    token_alg: Option<&str>,
    open_browser: impl Fn(&str),
) -> Result<LoginOutcome> {
    let client = Client::builder()
        .no_proxy()
        .use_rustls_tls()
        .timeout(Duration::from_secs(30))
        .build()
        .context("building OIDC HTTP client")?;

    let disco = discover(&client, &cfg.issuer).await?;
    let (verifier, challenge) = pkce_pair();
    let state = random_b64url(16);
    let nonce = random_b64url(16);

    // Bind first: with an ephemeral port the real redirect URI isn't known until
    // the listener exists, and the authorize call must carry the same value the
    // token exchange will send or the Portal rejects the exchange.
    let (listener, redirect_uri) = bind_loopback(&cfg.redirect_uri).await?;
    let bound = OidcConfig {
        redirect_uri: redirect_uri.clone(),
        ..cfg.clone()
    };
    let url = authorize_url(&disco, &bound, &state, &nonce, &challenge)?;
    open_browser(&url);

    let (code, returned_state) = tokio::time::timeout(LOGIN_TIMEOUT, accept_code(listener))
        .await
        .map_err(|_| anyhow::anyhow!("timed out waiting for the browser sign-in to complete"))??;

    if returned_state.as_deref() != Some(state.as_str()) {
        bail!("OIDC state mismatch (possible CSRF) — aborting sign-in");
    }

    let (tokens, addressed) = exchange_addressed(
        &client, &disco, &bound, &code, &verifier, resource, token_alg,
    )
    .await?;
    let claims = match tokens.id_token.as_deref() {
        Some(jwt) => decode_id_claims(jwt).unwrap_or_default(),
        None => IdClaims::default(),
    };
    Ok(LoginOutcome {
        tokens,
        claims,
        addressed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http;

    fn cfg() -> OidcConfig {
        OidcConfig {
            issuer: "https://hub.companionintelligence.com/api/auth".into(),
            client_id: "ci-applet".into(),
            scopes: "openid profile email offline_access".into(),
            redirect_uri: "http://127.0.0.1:49473/callback".into(),
        }
    }

    #[test]
    fn a_failed_token_response_contributes_only_its_error_code() {
        // The exact body an identity provider sends when the account is not a
        // member of the tenant: an email, an org name, a device id.
        let body = r#"{"error":"invalid_grant","error_description":"user liam.broza@gmail.com is not a member of tenant liams-org"}"#;
        let out = trim_body(body);
        assert_eq!(out, " — invalid_grant");
        for secret in ["liam", "broza", "gmail", "liams-org", "member"] {
            assert!(!out.contains(secret), "leaked {secret:?}: {out}");
        }
    }

    #[test]
    fn a_non_ascii_body_does_not_panic_on_a_byte_boundary() {
        // The old `&b[..b.len().min(300)]` sliced by byte index, so a body whose
        // 300th byte landed inside a multi-byte character panicked — and Rust's
        // boundary panic quotes the string, handing the whole response to the
        // crash reporter.
        let long = "ñ".repeat(400);
        let body = format!(r#"{{"error":"invalid_grant","error_description":"{long}"}}"#);
        assert_eq!(trim_body(&body), " — invalid_grant");
        assert_eq!(trim_body(&long), "");
        assert_eq!(trim_body(&"a".repeat(5000)), "");
    }

    #[test]
    fn a_body_without_a_usable_error_code_contributes_nothing() {
        for body in [
            "",
            "   ",
            "<html>gateway timeout for liam.broza@gmail.com</html>",
            r#"{"error_description":"liam.broza@gmail.com is unknown"}"#,
            r#"{"error":""}"#,
            // A provider that puts prose in `error` gets nothing through: the
            // code is a fixed vocabulary, so anything else is not one.
            r#"{"error":"user liam.broza@gmail.com is not a member"}"#,
            r#"{"error":{"nested":"liam"}}"#,
        ] {
            assert_eq!(trim_body(body), "", "body: {body}");
        }
    }

    #[tokio::test]
    async fn ephemeral_port_is_resolved_into_the_redirect_uri() {
        let (listener, uri) = bind_loopback("http://127.0.0.1:0/callback").await.unwrap();
        let bound = listener.local_addr().unwrap().port();

        assert_ne!(bound, 0, "the OS must have assigned a real port");
        // The URI handed back is what goes to the Portal in BOTH the authorize
        // call and the token exchange; a mismatch there is rejected.
        assert_eq!(uri, format!("http://127.0.0.1:{bound}/callback"));
    }

    #[tokio::test]
    async fn an_explicit_port_is_preserved() {
        // Self-hosters may pin a port to match a stricter allowlist.
        let (listener, uri) = bind_loopback("http://127.0.0.1:0/callback").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let explicit = format!("http://127.0.0.1:{port}/callback");
        let (_l, resolved) = bind_loopback(&explicit).await.unwrap();
        assert_eq!(resolved, explicit);
        assert_eq!(uri, explicit);
    }

    #[test]
    fn pkce_challenge_is_s256_of_verifier() {
        let (verifier, challenge) = pkce_pair();
        // Verifier is 32 random bytes → 43 base64url chars.
        assert_eq!(verifier.len(), 43);
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);
        // No padding, url-safe alphabet.
        assert!(!challenge.contains('=') && !challenge.contains('+') && !challenge.contains('/'));
    }

    #[test]
    fn random_tokens_are_unique() {
        assert_ne!(random_b64url(16), random_b64url(16));
    }

    #[test]
    fn authorize_url_has_all_pkce_params() {
        let disco = Discovery {
            authorization_endpoint:
                "https://hub.companionintelligence.com/api/auth/oauth2/authorize".into(),
            token_endpoint: "https://x/token".into(),
            jwks_uri: "https://x/jwks".into(),
            userinfo_endpoint: None,
            end_session_endpoint: None,
        };
        let url = authorize_url(&disco, &cfg(), "st4te", "n0nce", "ch4llenge").unwrap();
        let parsed = Url::parse(&url).unwrap();
        let q: std::collections::HashMap<_, _> = parsed.query_pairs().into_owned().collect();
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["client_id"], "ci-applet");
        assert_eq!(q["redirect_uri"], "http://127.0.0.1:49473/callback");
        assert_eq!(q["scope"], "openid profile email offline_access");
        assert_eq!(q["state"], "st4te");
        assert_eq!(q["code_challenge"], "ch4llenge");
        assert_eq!(q["code_challenge_method"], "S256");
    }

    #[test]
    fn decodes_id_token_claims() {
        // header.payload.signature — payload base64url, no signature check.
        let payload = serde_json::json!({
            "sub": "user_123",
            "email": "a@b.com",
            "name": "Ada",
            "exp": 1999999999i64
        });
        let seg = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
        let jwt = format!("eyJhbGciOiJFZERTQSJ9.{seg}.sig");
        let claims = decode_id_claims(&jwt).unwrap();
        assert_eq!(claims.sub.as_deref(), Some("user_123"));
        assert_eq!(claims.email.as_deref(), Some("a@b.com"));
        assert_eq!(claims.name.as_deref(), Some("Ada"));
        assert_eq!(claims.exp, Some(1999999999));
    }

    #[test]
    fn token_response_parses_minimal() {
        let t: TokenSet =
            serde_json::from_str(r#"{"access_token":"a","token_type":"Bearer"}"#).unwrap();
        assert_eq!(t.access_token, "a");
        assert!(t.id_token.is_none() && t.refresh_token.is_none());
    }

    #[test]
    fn token_expiring_window() {
        let now = DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let skew = chrono::Duration::minutes(2);
        // Plenty of time left → not expiring.
        assert!(!token_expiring(
            Some(now + chrono::Duration::minutes(10)),
            now,
            skew
        ));
        // Inside the skew window → expiring.
        assert!(token_expiring(
            Some(now + chrono::Duration::minutes(1)),
            now,
            skew
        ));
        // Already past → expiring.
        assert!(token_expiring(
            Some(now - chrono::Duration::minutes(5)),
            now,
            skew
        ));
        // Unknown expiry → don't churn.
        assert!(!token_expiring(None, now, skew));
    }

    #[tokio::test]
    async fn loopback_captures_code_and_state() {
        use tokio::net::TcpStream;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(accept_code(listener));

        // Simulate the browser hitting the redirect URI.
        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(b"GET /callback?code=abc123&state=xyz789&iss=portal HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let mut resp = Vec::new();
        let _ = client.read_to_end(&mut resp).await;

        let (code, state) = server.await.unwrap().unwrap();
        assert_eq!(code, "abc123");
        assert_eq!(state.as_deref(), Some("xyz789"));
        let body = String::from_utf8_lossy(&resp);
        assert!(body.contains("Signed in"));
        assert!(
            body.contains("data:image/png;base64,"),
            "callback page should embed chroma logo as a PNG data URI"
        );
    }

    const RESOURCE: &str = "urn:ci:device:sh-1";

    /// A Portal that addresses `resource` when `honour` is set, ignores it when
    /// not, and refuses it with `invalid_target` when `refuse` is set.
    fn portal(honour: bool, refuse: bool) -> mock_http::Server {
        mock_http::Server::start(move |origin, request| {
            if request.path.ends_with("openid-configuration") {
                return (200, mock_http::discovery_document(origin));
            }
            let asked = request.body.contains("resource=");
            if asked && refuse {
                return (400, r#"{"error":"invalid_target"}"#.into());
            }
            let aud = if asked && honour {
                serde_json::json!(["ci-applet", RESOURCE])
            } else {
                serde_json::json!("ci-applet")
            };
            let id_token = mock_http::jwt(serde_json::json!({ "sub": "u", "aud": aud }));
            (
                200,
                serde_json::json!({ "access_token": "a", "id_token": id_token }).to_string(),
            )
        })
    }

    fn token_requests(server: &mock_http::Server) -> Vec<String> {
        server
            .requests()
            .into_iter()
            .filter(|r| r.method == "POST")
            .map(|r| r.body)
            .collect()
    }

    async fn sign_in_to(server: &mock_http::Server, optional: bool) -> Result<LoginOutcome> {
        let cfg = OidcConfig {
            issuer: format!("{}/api/auth", server.origin),
            redirect_uri: "http://127.0.0.1:0/callback".into(),
            ..OidcConfig::default()
        };
        let request = ResourceRequest {
            resource: RESOURCE,
            optional,
        };
        login(&cfg, Some(request), None, mock_http::fake_browser).await
    }

    #[tokio::test]
    async fn ci_token_alg_is_sent_on_the_exchange_and_the_refresh_only_when_asked() {
        let server = portal(true, false);
        let cfg = OidcConfig {
            issuer: format!("{}/api/auth", server.origin),
            redirect_uri: "http://127.0.0.1:0/callback".into(),
            ..OidcConfig::default()
        };
        let ml_dsa = Some(crate::token_alg::ML_DSA_65);
        login(&cfg, None, ml_dsa, mock_http::fake_browser)
            .await
            .unwrap();
        // A self-hosted Memory's addressed sign-in asks by the same rule.
        let request = ResourceRequest {
            resource: RESOURCE,
            optional: false,
        };
        login(&cfg, Some(request), ml_dsa, mock_http::fake_browser)
            .await
            .unwrap();
        login(&cfg, None, None, mock_http::fake_browser)
            .await
            .unwrap();

        let client = Client::new();
        let disco = discover(&client, &cfg.issuer).await.unwrap();
        refresh(&client, &disco, &cfg, "r1", ml_dsa).await.unwrap();
        refresh(&client, &disco, &cfg, "r2", None).await.unwrap();

        let asked: Vec<bool> = token_requests(&server)
            .iter()
            .map(|body| body.contains("ci_token_alg=ML-DSA-65"))
            .collect();
        assert_eq!(asked, [true, true, false, true, false]);
        let requests = token_requests(&server);
        assert!(requests[1].contains("resource="), "{}", requests[1]);
        assert!(requests[3].contains("grant_type=refresh_token"));
        assert!(
            requests
                .iter()
                .all(|body| body.matches("ci_token_alg").count() <= 1)
        );
    }

    #[tokio::test]
    async fn the_resource_is_named_at_the_code_exchange() {
        let server = portal(true, false);
        let outcome = sign_in_to(&server, false).await.unwrap();

        assert!(outcome.addressed);
        let requests = token_requests(&server);
        assert_eq!(requests.len(), 1);
        assert!(
            requests[0].contains("resource=urn%3Aci%3Adevice%3Ash-1"),
            "{}",
            requests[0]
        );
        // The authorize call itself is untouched.
        assert!(requests[0].contains("grant_type=authorization_code"));
    }

    #[tokio::test]
    async fn a_refused_resource_fails_an_explicit_sign_in() {
        for server in [portal(false, true), portal(false, false)] {
            let err = sign_in_to(&server, false).await.map(|_| ()).unwrap_err();
            assert!(err.is::<ResourceRefused>(), "{err:#}");
        }
    }

    #[tokio::test]
    async fn a_refused_resource_can_still_finish_the_sign_in_unaddressed() {
        let server = portal(false, true);
        let outcome = sign_in_to(&server, true).await.unwrap();

        assert!(!outcome.addressed);
        let requests = token_requests(&server);
        assert_eq!(requests.len(), 2, "retried with the same code");
        assert!(!requests[1].contains("resource="));
        assert!(requests[1].contains("code=the-code"));

        // A Portal that silently ignores it reads the same way.
        let outcome = sign_in_to(&portal(false, false), true).await.unwrap();
        assert!(!outcome.addressed);
    }

    #[test]
    fn addressed_to_reads_aud() {
        let list = mock_http::jwt(serde_json::json!({ "aud": ["ci-applet", RESOURCE] }));
        assert!(addressed_to(&list, RESOURCE));
        assert!(!addressed_to(&list, "urn:ci:device:sh-2"));
        let single = mock_http::jwt(serde_json::json!({ "aud": "ci-applet" }));
        assert!(!addressed_to(&single, RESOURCE));
        assert!(!addressed_to("not-a-jwt", RESOURCE));
    }

    #[tokio::test]
    async fn loopback_surfaces_provider_error() {
        use tokio::net::TcpStream;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(accept_code(listener));

        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(b"GET /callback?error=access_denied HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        let mut resp = Vec::new();
        let _ = client.read_to_end(&mut resp).await;

        let err = server.await.unwrap().unwrap_err().to_string();
        assert!(err.contains("access_denied"), "got: {err}");
    }
}
