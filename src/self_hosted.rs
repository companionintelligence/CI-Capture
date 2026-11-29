//! Connecting to a self-hosted Companion Memory: one the person added to their
//! Companion account themselves, which the Portal lists only when asked
//! (`include=self-hosted`, see [`crate::portal_apps`]).
//!
//! Three rules hold everywhere:
//!
//! * it is never picked for the person ([`crate::portal_apps::select_memory`]);
//! * a Portal sign-in used with it is addressed to it
//!   ([`crate::oidc::ResourceRequest`]);
//! * its credential goes to its address only ([`AppConfig::retarget`]).
//!
//! Uploads use a capture key the Memory mints from the addressed id_token: the
//! Portal's refresh grant never reissues an id_token, so a token alone would
//! stop working within the hour.

use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::{Client, StatusCode, redirect};
use rust_i18n::t;

use crate::config::{AppConfig, OidcSession, ServerUrlSource};
use crate::portal_apps::{self, MEMORY_APP_SLUG, PortalApp, SelfHosted};
use crate::server_common::{self, AuthCredential, friendly_error};

const TIMEOUT: Duration = Duration::from_secs(30);

/// The self-hosted Memory this install is connected to, if any.
pub fn bound(config: &AppConfig) -> Option<PortalApp> {
    let resource = config.server.self_hosted_resource.clone()?;
    (!config.server.portal_url.trim().is_empty()).then(|| PortalApp {
        slug: MEMORY_APP_SLUG.to_string(),
        url: config.server.portal_url.clone(),
        device_name: config.server.bound_device_name.clone(),
        device_slug: config.server.bound_device_slug.clone(),
        self_hosted: Some(SelfHosted { resource }),
    })
}

/// After a sign-in addressed to `target`: get uploads a capture key from it,
/// point this install at it and register this device there. `explicit` when the
/// person has just chosen it, rather than signed in again.
///
/// Returns a sentence for the user. Fails, leaving `config` as it was, only when
/// a Memory the person has just chosen does not accept the sign-in at all.
pub async fn connect(
    config: &mut AppConfig,
    session: OidcSession,
    target: &PortalApp,
    explicit: bool,
) -> Result<String> {
    let id_token = session
        .id_token
        .clone()
        .context("the portal returned no id_token")?;

    // Keep a key already minted for this account here: a capture key cannot
    // revoke itself, so a new one per sign-in would pile up.
    let held_key = config.server.applet_auth_token.clone().filter(|token| {
        config.server.portal_url == target.url
            && config.server.self_hosted_resource.as_deref() == target.resource()
            && same_account(config.oidc_session.as_ref(), &session)
            && is_api_key(token)
    });
    let kept = match held_key {
        Some(key) if key_accepted(&target.url, &key).await != Some(false) => Some(key),
        _ => None,
    };

    let mut note = t!("tray.self_hosted.connected", url = target.url).into_owned();
    let credential = match kept {
        Some(key) => key,
        None => {
            match mint_capture_key(&target.url, &id_token, &crate::applet_api_key_name()).await {
                Ok(key) => key,
                Err(MintError::Rejected) if explicit => {
                    bail!("{}", t!("tray.self_hosted.rejected", url = target.url))
                }
                Err(err) => {
                    log::warn!("no capture key from the self-hosted Memory: {err}");
                    note =
                        t!("tray.self_hosted.no_key", url = target.url, reason = err).into_owned();
                    id_token
                }
            }
        }
    };

    portal_apps::apply_discovered_memory(config, target);
    config.server.applet_auth_token = Some(credential.clone());
    config.oidc_session = Some(session);

    if config.identity.device_id.is_none() {
        match crate::register_device(config, &credential).await {
            Ok(device_id) => {
                config.identity.device_id = Some(device_id);
                log::info!("registered device {device_id} with the self-hosted Memory");
            }
            Err(err) => log::warn!("device registration deferred (will retry later): {err:?}"),
        }
    }
    Ok(note)
}

/// A sign-in the Portal would not address to the connected Memory: its
/// registration is gone, or this is another account. Uploads carry on only on a
/// capture key of the same account; otherwise the choice is cleared and the
/// person picks again.
pub fn refused(config: &mut AppConfig, session: OidcSession) -> String {
    let url = config.server.portal_url.clone();
    let keeps_key = same_account(config.oidc_session.as_ref(), &session)
        && config
            .server
            .applet_auth_token
            .as_deref()
            .is_some_and(is_api_key);
    let note = if keeps_key {
        t!("tray.self_hosted.refused_key_kept", url = url)
    } else {
        config.retarget(String::new(), None);
        config.server.url_source = ServerUrlSource::Manual;
        config.server.bound_device_slug = None;
        config.server.bound_device_name = None;
        // As after any sign-in: sent nowhere until a Memory is chosen.
        config.server.applet_auth_token = session.id_token.clone();
        t!("tray.self_hosted.refused", url = url)
    };
    config.oidc_session = Some(session);
    note.into_owned()
}

fn same_account(previous: Option<&OidcSession>, now: &OidcSession) -> bool {
    now.subject.is_some() && previous.is_some_and(|p| p.subject == now.subject)
}

fn is_api_key(token: &str) -> bool {
    matches!(AuthCredential::from_token(token), AuthCredential::ApiKey(_))
}

/// Why a Memory gave no capture key.
#[derive(Debug)]
pub enum MintError {
    /// It does not accept this sign-in at all (401).
    Rejected,
    Other(String),
}

impl std::fmt::Display for MintError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected => f.write_str("HTTP 401"),
            Self::Other(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for MintError {}

/// The client for requests that carry a token or key to a self-hosted Memory.
fn client() -> reqwest::Result<Client> {
    Client::builder()
        .no_proxy()
        .use_rustls_tls()
        // The credential goes to this address only: a redirect (a login wall in
        // front of the Memory, say) is reported, never followed.
        .redirect(redirect::Policy::none())
        .timeout(TIMEOUT)
        .build()
}

/// Mint a key limited to the capture scope with an id_token addressed to the
/// Memory at `url`.
pub async fn mint_capture_key(url: &str, id_token: &str, name: &str) -> Result<String, MintError> {
    let other = |reason: String| MintError::Other(reason);
    let client = client().map_err(|e| other(e.to_string()))?;
    let body = serde_json::json!({ "name": name, "scopes": ["capture"], "capability": "write" });
    for keys_url in server_common::keys_urls(url).map_err(|e| other(e.to_string()))? {
        let response = client
            .post(keys_url)
            .bearer_auth(id_token)
            .json(&body)
            .send()
            .await
            .map_err(|e| other(friendly_error(&e)))?;
        return match response.status() {
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => continue,
            StatusCode::UNAUTHORIZED => Err(MintError::Rejected),
            status if !status.is_success() => Err(other(format!("HTTP {}", status.as_u16()))),
            _ => response
                .json::<serde_json::Value>()
                .await
                .ok()
                .and_then(|v| v.get("key").and_then(|k| k.as_str()).map(str::to_string))
                .ok_or_else(|| other("no key in the answer".into())),
        };
    }
    Err(other("no API key route".into()))
}

/// Whether the Memory at `url` still takes `key`; `None` when it could not be
/// asked.
async fn key_accepted(url: &str, key: &str) -> Option<bool> {
    let client = client().ok()?;
    let key = AuthCredential::from_token(key);
    for devices_url in server_common::devices_urls(url).ok()? {
        let response = key.apply(client.get(devices_url)).send().await.ok()?;
        return match response.status() {
            StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => continue,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Some(false),
            status => status.is_success().then_some(true),
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_http;
    use uuid::Uuid;

    const RESOURCE: &str = "urn:ci:device:sh-1";
    const DEVICE: &str = "5f0c6a4e-1d1b-4f4b-9a2e-9d1f7c2b8a10";

    fn new_key() -> String {
        "a".repeat(64)
    }
    fn held_key() -> String {
        "b".repeat(64)
    }

    /// A Memory answering key mints with `mint`, taking `held_key()` on its
    /// device list, and registering devices.
    fn memory(mint: u16) -> mock_http::Server {
        mock_http::Server::start(move |_, request| {
            match (request.method.as_str(), request.path.as_str()) {
                ("POST", "/api/keys") if mint == 201 => {
                    (201, serde_json::json!({ "key": new_key() }).to_string())
                }
                ("POST", "/api/keys") => (mint, "{}".into()),
                ("POST", "/api/devices") => {
                    (201, serde_json::json!({ "device_id": DEVICE }).to_string())
                }
                ("GET", "/api/devices") if request.header("x-api-key") == Some(&held_key()) => {
                    (200, "[]".into())
                }
                ("GET", "/api/devices") => (401, "{}".into()),
                _ => (404, "{}".into()),
            }
        })
    }

    fn target(server: &mock_http::Server) -> PortalApp {
        PortalApp {
            slug: MEMORY_APP_SLUG.into(),
            url: format!("{}/", server.origin),
            device_name: Some("Mine".into()),
            device_slug: Some("mine".into()),
            self_hosted: Some(SelfHosted {
                resource: RESOURCE.into(),
            }),
        }
    }

    fn session(subject: &str) -> OidcSession {
        OidcSession {
            id_token: Some(mock_http::jwt(
                serde_json::json!({ "sub": subject, "aud": ["ci-applet", RESOURCE] }),
            )),
            subject: Some(subject.into()),
            ..OidcSession::default()
        }
    }

    /// Connected to a Hub Memory, with its key.
    fn on_a_hub() -> AppConfig {
        let mut config = AppConfig::default();
        config.server.portal_url = "https://hub-memory.example.com/".into();
        config.server.applet_auth_token = Some("c".repeat(64));
        config.identity.device_id = Some(Uuid::new_v4());
        config.oidc_session = Some(OidcSession {
            subject: Some("me".into()),
            ..OidcSession::default()
        });
        config
    }

    fn connected_to(server: &mock_http::Server, credential: String) -> AppConfig {
        let mut config = on_a_hub();
        config.retarget(target(server).url, Some(RESOURCE.into()));
        config.server.applet_auth_token = Some(credential);
        config
    }

    #[tokio::test]
    async fn choosing_it_mints_a_capture_key_with_the_addressed_token() {
        let server = memory(201);
        let mut config = on_a_hub();
        let session = session("me");

        connect(&mut config, session.clone(), &target(&server), true)
            .await
            .unwrap();

        assert_eq!(config.server.portal_url, target(&server).url);
        assert_eq!(
            config.server.self_hosted_resource.as_deref(),
            Some(RESOURCE)
        );
        assert_eq!(config.server.url_source, ServerUrlSource::Discovered);
        assert_eq!(config.server.applet_auth_token, Some(new_key()));
        assert_eq!(config.identity.device_id, Uuid::parse_str(DEVICE).ok());
        assert_eq!(config.oidc_session, Some(session.clone()));

        let requests = server.requests();
        let mint = &requests[0];
        assert_eq!(
            (mint.method.as_str(), mint.path.as_str()),
            ("POST", "/api/keys")
        );
        let bearer = format!("Bearer {}", session.id_token.unwrap());
        assert_eq!(mint.header("authorization"), Some(bearer.as_str()));
        let body: serde_json::Value = serde_json::from_str(&mint.body).unwrap();
        assert_eq!(body["scopes"], serde_json::json!(["capture"]));
        assert_eq!(body["capability"], "write");
        // The new device record is made with the new key, and the Hub's key
        // never reaches this Memory.
        assert_eq!(requests[1].header("x-api-key"), Some(new_key().as_str()));
        assert!(
            requests
                .iter()
                .all(|r| r.header("x-api-key") != Some(&"c".repeat(64)))
        );
    }

    #[tokio::test]
    async fn a_memory_that_rejects_the_sign_in_is_not_chosen() {
        let server = memory(401);
        let mut config = on_a_hub();
        let before = serde_json::to_value(&config).unwrap();

        let result = connect(&mut config, session("me"), &target(&server), true).await;

        assert!(result.is_err());
        assert_eq!(serde_json::to_value(&config).unwrap(), before);
    }

    #[tokio::test]
    async fn without_a_key_uploads_use_the_addressed_token() {
        // A Memory too old to mint from a capture client's token.
        let server = memory(403);
        let mut config = on_a_hub();
        let session = session("me");

        let note = connect(&mut config, session.clone(), &target(&server), true)
            .await
            .unwrap();

        assert_eq!(config.server.applet_auth_token, session.id_token);
        assert!(note.contains("403"), "{note}");
    }

    #[tokio::test]
    async fn signing_in_again_keeps_a_key_the_memory_still_takes() {
        let server = memory(201);
        let mut config = connected_to(&server, held_key());

        connect(&mut config, session("me"), &target(&server), false)
            .await
            .unwrap();
        assert_eq!(config.server.applet_auth_token, Some(held_key()));
        assert!(server.requests().iter().all(|r| r.path != "/api/keys"));

        // A revoked key is replaced.
        let mut config = connected_to(&server, "d".repeat(64));
        connect(&mut config, session("me"), &target(&server), false)
            .await
            .unwrap();
        assert_eq!(config.server.applet_auth_token, Some(new_key()));

        // Another account gets its own key.
        let mut config = connected_to(&server, held_key());
        connect(
            &mut config,
            session("someone-else"),
            &target(&server),
            false,
        )
        .await
        .unwrap();
        assert_eq!(config.server.applet_auth_token, Some(new_key()));
    }

    #[test]
    fn a_refused_sign_in_keeps_only_this_accounts_key() {
        let server = memory(201);
        let mut config = connected_to(&server, held_key());
        refused(&mut config, session("me"));
        assert_eq!(config.server.applet_auth_token, Some(held_key()));
        assert_eq!(
            config.server.self_hosted_resource.as_deref(),
            Some(RESOURCE)
        );

        let mut config = connected_to(&server, held_key());
        let session = session("someone-else");
        refused(&mut config, session.clone());
        assert!(config.server.portal_url.is_empty());
        assert_eq!(config.server.self_hosted_resource, None);
        assert_eq!(config.server.applet_auth_token, session.id_token);
        assert_eq!(bound(&config), None);
    }
}
