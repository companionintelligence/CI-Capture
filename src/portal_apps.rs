//! Post-sign-in Companion Memory discovery against CI-Portal.
//!
//! After the OIDC flow completes, the app asks the Portal *where the user's
//! Companion Memory runs* so the server address configures itself instead of
//! being typed. This is the difference between a fresh install that works and
//! one that asks for a hostname the user has to go look up.
//!
//! A direct port of CI-Browser-Extension's `src/services/portalApps.ts`, so the
//! two capture clients behave identically and a Portal-side change only has to
//! be reasoned about once.
//!
//! **The credential is the opaque `access_token`, not the `id_token.**` This is
//! the single easiest thing to get backwards here: `/api/users/me/apps` is a
//! *Portal* API guarded by `oauthBearerMiddleware`, which looks the opaque token
//! up in `oauth_access_token` and rejects anything whose `clientId` is not in
//! `PUBLIC_CLIENTS`. Every other authenticated call this app makes goes to
//! CI-Server and uses the `id_token`. Swapping them yields a 401 that looks
//! exactly like a sign-in problem.
//!
//! Discovery also asks for the Memories the person registered themselves
//! (`include=self-hosted`). Those are never picked for them; see
//! [`select_memory`] and [`crate::self_hosted`].

use std::time::Duration;

use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;

use crate::config::{AppConfig, ServerUrlSource};
use crate::server_common::{normalize_server_url, self_hosted_origin};

/// The marketplace slug for Companion Memory (CI-Server).
pub const MEMORY_APP_SLUG: &str = "ci-memory";

/// Discovery is a convenience, never a gate on sign-in — keep it short.
const TIMEOUT: Duration = Duration::from_secs(5);

/// What `resource` values look like: `urn:ci:device:<device id>`.
const RESOURCE_PREFIX: &str = "urn:ci:device:";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortalApp {
    pub slug: String,
    pub url: String,
    pub device_name: Option<String>,
    /// Stable Hub device key from Portal (`deviceSlug`). Prefer this over
    /// `device_name` when remembering which Memory this install chose.
    pub device_slug: Option<String>,
    /// Set for a Memory the person registered themselves.
    pub self_hosted: Option<SelfHosted>,
}

/// A self-hosted Memory's extra fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfHosted {
    /// `urn:ci:device:<id>`, named at the code exchange so the id_token is
    /// addressed to this Memory.
    pub resource: String,
}

impl PortalApp {
    pub fn is_self_hosted(&self) -> bool {
        self.self_hosted.is_some()
    }

    pub fn resource(&self) -> Option<&str> {
        self.self_hosted.as_ref().map(|s| s.resource.as_str())
    }

    /// A loopback address: reachable only on the computer it was added from.
    pub fn is_this_computer(&self) -> bool {
        Url::parse(&self.url)
            .is_ok_and(|url| matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")))
    }
}

#[derive(Debug, Deserialize)]
struct AppsResponse {
    #[serde(default)]
    apps: Vec<RawApp>,
}

#[derive(Debug, Deserialize)]
struct RawApp {
    #[serde(default)]
    slug: String,
    #[serde(default)]
    url: String,
    #[serde(default, rename = "deviceName")]
    device_name: Option<String>,
    #[serde(default, rename = "deviceSlug")]
    device_slug: Option<String>,
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    source: Option<String>,
}

/// Portal's rows as candidates. A self-hosted row is kept only when its sign-in
/// can be addressed (a `resource`) and its address passes Portal's own rules.
fn parse_apps(body: AppsResponse, portal_url: &str) -> Vec<PortalApp> {
    body.apps
        .into_iter()
        .filter_map(|a| {
            let (url, self_hosted) = if a.source.as_deref() == Some("self-hosted") {
                let resource = a.resource.filter(|r| {
                    r.strip_prefix(RESOURCE_PREFIX)
                        .is_some_and(|id| !id.is_empty() && !id.contains(char::is_whitespace))
                });
                let (Some(url), Some(resource)) =
                    (self_hosted_origin(&a.url, portal_url), resource)
                else {
                    log::warn!("ignoring a self-hosted Memory entry that breaks Portal's rules");
                    return None;
                };
                (url, Some(SelfHosted { resource }))
            } else {
                (a.url, None)
            };
            Some(PortalApp {
                slug: a.slug,
                url,
                device_name: a.device_name,
                device_slug: a.device_slug.filter(|s| !s.trim().is_empty()),
                self_hosted,
            })
        })
        .collect()
}

/// Outcome of a discovery attempt.
///
/// Deliberately a discriminated result rather than `Result<Vec<_>>`: the caller
/// has to treat "this Portal is too old to know" differently from "your token
/// was refused", and collapsing them into one error would make the app fall
/// back to manual entry while telling the user their sign-in failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Discovery {
    /// The Portal answered. May legitimately be empty (no server provisioned).
    Ok(Vec<PortalApp>),
    /// 404/405 — a Portal predating `/api/users/me/apps`. Fall back quietly.
    Unsupported,
    /// 401/403 — the token was refused. Usually means `ci-applet` is not
    /// registered in the Portal's `PUBLIC_CLIENTS`.
    Unauthorized,
    /// Network failure, timeout, or an unparseable body.
    Error(String),
}

/// How to apply discovery results to this Capture install's Memory choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemorySelection {
    /// Exactly one Hub Memory, or a prior choice still in the list.
    Chosen(PortalApp),
    /// Several Memories and no prior bind, or a self-hosted one the person has
    /// not chosen — UI must ask.
    NeedsChoice(Vec<PortalApp>),
    /// Portal returned no usable Memory apps.
    None,
}

/// Build the discovery URL for `slug`.
pub fn me_apps_url(portal_url: &str, slug: &str) -> Result<Url, String> {
    let base = portal_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("no portal URL configured".into());
    }
    let mut url = Url::parse(&format!("{base}/api/users/me/apps"))
        .map_err(|e| format!("invalid portal URL: {e}"))?;
    url.query_pairs_mut()
        .append_pair("slug", slug)
        .append_pair("include", "self-hosted");
    Ok(url)
}

/// Ask the Portal which Companion Memory instances this user can reach.
pub async fn fetch_portal_apps(portal_url: &str, access_token: &str, slug: &str) -> Discovery {
    let url = match me_apps_url(portal_url, slug) {
        Ok(url) => url,
        Err(e) => return Discovery::Error(e),
    };

    let client = match Client::builder()
        // Same reasoning as every other client in this crate: an ambient proxy
        // must not be able to see the user's access token.
        .no_proxy()
        .timeout(TIMEOUT)
        .build()
    {
        Ok(c) => c,
        Err(e) => return Discovery::Error(format!("building http client: {e}")),
    };

    let response = match client.get(url).bearer_auth(access_token).send().await {
        Ok(r) => r,
        Err(e) => return Discovery::Error(crate::server_common::friendly_error(&e)),
    };

    match response.status() {
        StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => return Discovery::Unsupported,
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => return Discovery::Unauthorized,
        s if !s.is_success() => return Discovery::Error(format!("HTTP {}", s.as_u16())),
        _ => {}
    }

    match response.json::<AppsResponse>().await {
        Ok(body) => Discovery::Ok(parse_apps(body, portal_url)),
        Err(e) => Discovery::Error(format!("unreadable response: {e}")),
    }
}

/// Reduce a raw app list to reachable Companion Memory candidates:
/// normalized URL, deduplicated.
///
/// The list is already scoped server-side: `fetch_portal_apps` requests
/// `?slug=ci-memory`, and the Portal matches instances by slug *or* by the
/// canonical application name — a user who typed a custom name at install time
/// gets an instance slug like `ci-memory2`. Re-filtering by exact slug here
/// discarded exactly those renamed instances ("No Companion Memory server is
/// registered" for an account that has one), so the server's filtering is
/// trusted.
///
/// One candidate means the server can be configured without asking. Several means
/// Memory is installed on more than one Hub device and the user has to choose —
/// picking for them would silently stream a laptop's captures to the wrong box.
/// Many Capture installs may still choose the *same* Memory.
pub fn memory_candidates(apps: &[PortalApp]) -> Vec<PortalApp> {
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for app in apps {
        let Ok(url) = normalize_server_url(&app.url) else {
            continue;
        };
        if seen.contains(&url) {
            continue;
        }
        seen.push(url.clone());
        out.push(PortalApp { url, ..app.clone() });
    }
    out
}

/// Apply a Portal-discovered Memory choice to config (URL + device bind).
///
/// A self-hosted choice is only applied after a sign-in addressed to it
/// ([`crate::self_hosted`]), which then sets its credential.
pub fn apply_discovered_memory(config: &mut AppConfig, core: &PortalApp) {
    config.retarget(core.url.clone(), core.resource().map(str::to_string));
    config.server.url_source = ServerUrlSource::Discovered;
    config.server.bound_device_slug = core.device_slug.clone();
    config.server.bound_device_name = core.device_name.clone();
}

/// Pick a Memory for this install from discovery candidates.
///
/// `prior_device_slug` is this Capture install's remembered Hub device (not a
/// CI-Server device id); `bound_resource` the self-hosted Memory the person
/// chose before. When several Memories exist and there is no prior choice,
/// returns [`MemorySelection::NeedsChoice`].
///
/// A self-hosted Memory is never picked for the person, not even as the only
/// candidate. Once they chose one, it alone stands for that choice: when Portal
/// stops listing it they are asked again, not moved elsewhere.
pub fn select_memory(
    candidates: &[PortalApp],
    prior_device_slug: Option<&str>,
    bound_resource: Option<&str>,
) -> MemorySelection {
    if candidates.is_empty() {
        return MemorySelection::None;
    }
    let chosen = match (bound_resource, candidates) {
        (Some(resource), _) => candidates.iter().find(|c| c.resource() == Some(resource)),
        (None, [only]) if !only.is_self_hosted() => Some(only),
        (None, _) => prior_device_slug
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|slug| {
                candidates
                    .iter()
                    .find(|c| !c.is_self_hosted() && c.device_slug.as_deref() == Some(slug))
            }),
    };
    match chosen {
        Some(app) => MemorySelection::Chosen(app.clone()),
        None => MemorySelection::NeedsChoice(candidates.to_vec()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(slug: &str, url: &str, device: Option<&str>, device_slug: Option<&str>) -> PortalApp {
        PortalApp {
            slug: slug.into(),
            url: url.into(),
            device_name: device.map(Into::into),
            device_slug: device_slug.map(Into::into),
            self_hosted: None,
        }
    }

    fn self_hosted(url: &str, device_slug: &str, resource: &str) -> PortalApp {
        PortalApp {
            self_hosted: Some(SelfHosted {
                resource: resource.into(),
            }),
            ..app("ci-memory", url, Some("Mine"), Some(device_slug))
        }
    }

    #[test]
    fn builds_the_discovery_url_with_an_encoded_slug() {
        let url = me_apps_url("https://hub.ci.computer", MEMORY_APP_SLUG).unwrap();
        assert_eq!(
            url.as_str(),
            "https://hub.ci.computer/api/users/me/apps?slug=ci-memory&include=self-hosted"
        );
        // A trailing slash on the configured portal must not double up.
        let url = me_apps_url("https://hub.ci.computer/", MEMORY_APP_SLUG).unwrap();
        assert_eq!(
            url.as_str(),
            "https://hub.ci.computer/api/users/me/apps?slug=ci-memory&include=self-hosted"
        );
    }

    #[test]
    fn self_hosted_rows_are_checked_and_hub_rows_are_unchanged() {
        let entry = |url: &str, resource: &str| {
            serde_json::json!({
                "slug": "ci-memory", "url": url, "deviceName": "Mine", "deviceSlug": "mine",
                "resource": resource, "source": "self-hosted", "scope": "network"
            })
        };
        let body: AppsResponse = serde_json::from_value(serde_json::json!({ "apps": [
            // A Hub row carries a resource too; it stays a Hub row, address untouched.
            { "slug": "ci-memory", "url": "http://core-1:8642", "deviceSlug": "core",
              "resource": "urn:ci:device:core-1" },
            entry("https://mem.example.com", "urn:ci:device:sh-1"),
            entry("http://127.0.0.1:62345", "urn:ci:device:sh-2"),
            entry("http://mem.example.com", "urn:ci:device:sh-3"),
            entry("https://10.0.0.4", "urn:ci:device:sh-4"),
            entry("https://mem.example.com/feed", "urn:ci:device:sh-5"),
            entry("https://hub.ci.computer", "urn:ci:device:sh-6"),
            entry("https://ok.example.com", "sh-7"),
            entry("https://ok.example.com", "urn:ci:device:"),
        ]}))
        .unwrap();

        let apps = parse_apps(body, "https://hub.ci.computer");
        let urls: Vec<_> = apps.iter().map(|a| a.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "http://core-1:8642",
                "https://mem.example.com/",
                "http://127.0.0.1:62345/"
            ]
        );
        assert!(!apps[0].is_self_hosted());
        assert_eq!(apps[1].resource(), Some("urn:ci:device:sh-1"));
        assert!(!apps[1].is_this_computer());
        assert!(apps[2].is_this_computer());
        assert_eq!(memory_candidates(&apps).len(), 3);
    }

    #[test]
    fn a_self_hosted_memory_is_never_picked_for_the_person() {
        let mine = self_hosted("https://mem.example.com/", "core", "urn:ci:device:sh-1");
        let hub = app(
            "ci-memory",
            "https://ci-memory-a.example.com",
            Some("A"),
            Some("core"),
        );

        // Not even as the only candidate.
        assert!(matches!(
            select_memory(std::slice::from_ref(&mine), None, None),
            MemorySelection::NeedsChoice(_)
        ));
        // A Hub slug that happens to match a self-hosted one selects the Hub.
        assert!(matches!(
            select_memory(&[hub.clone(), mine.clone()], Some("core"), None),
            MemorySelection::Chosen(c) if !c.is_self_hosted()
        ));
        assert!(matches!(
            select_memory(std::slice::from_ref(&mine), Some("core"), None),
            MemorySelection::NeedsChoice(_)
        ));
        // With no prior choice, a Hub Memory beside a self-hosted one is asked about too.
        assert!(matches!(
            select_memory(&[hub, mine], None, None),
            MemorySelection::NeedsChoice(list) if list.len() == 2
        ));
    }

    #[test]
    fn the_chosen_self_hosted_memory_stays_chosen_while_portal_lists_it() {
        let mine = self_hosted("https://mem.example.com/", "mine", "urn:ci:device:sh-1");
        let hub = app(
            "ci-memory",
            "https://ci-memory-a.example.com",
            Some("A"),
            Some("a"),
        );
        assert!(matches!(
            select_memory(
                &[hub.clone(), mine.clone()],
                Some("a"),
                Some("urn:ci:device:sh-1")
            ),
            MemorySelection::Chosen(c) if c == mine
        ));
        // Gone from the list: ask, never move to the only other one.
        assert!(matches!(
            select_memory(&[hub], Some("a"), Some("urn:ci:device:sh-1")),
            MemorySelection::NeedsChoice(_)
        ));
        assert_eq!(
            select_memory(&[], None, Some("urn:ci:device:sh-1")),
            MemorySelection::None
        );
    }

    #[test]
    fn rejects_an_unset_portal() {
        assert!(me_apps_url("", MEMORY_APP_SLUG).is_err());
        assert!(me_apps_url("   ", MEMORY_APP_SLUG).is_err());
    }

    #[test]
    fn keeps_renamed_memory_instances() {
        // A user who typed a custom name at install time gets an instance slug
        // like `ci-memory2`; the Portal still returns it for `?slug=ci-memory`
        // (canonical-name match) and it must not be re-filtered away here.
        let apps = [
            app(
                "ci-memory",
                "http://core-1:8642",
                Some("Core"),
                Some("core-1"),
            ),
            app(
                "my-custom-memory",
                "https://my-custom-memory.example.com",
                Some("Laptop"),
                Some("laptop"),
            ),
        ];
        let out = memory_candidates(&apps);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].device_name.as_deref(), Some("Core"));
        assert_eq!(out[1].slug, "my-custom-memory");
    }

    #[test]
    fn deduplicates_by_normalized_url() {
        // The same server advertised twice with cosmetic differences must not
        // present as a choice between two machines.
        let apps = [
            app(
                "ci-memory",
                "http://core-1:8642",
                Some("Core"),
                Some("core"),
            ),
            app(
                "ci-memory",
                "http://core-1:8642/",
                Some("Core (dup)"),
                Some("core"),
            ),
        ];
        assert_eq!(memory_candidates(&apps).len(), 1);
    }

    #[test]
    fn keeps_genuinely_distinct_cores_so_the_user_can_choose() {
        let apps = [
            app(
                "ci-memory",
                "http://core-1:8642",
                Some("Desk"),
                Some("desk"),
            ),
            app(
                "ci-memory",
                "http://core-2.tail.ts.net:8642",
                Some("Shed"),
                Some("shed"),
            ),
        ];
        assert_eq!(memory_candidates(&apps).len(), 2);
    }

    #[test]
    fn drops_entries_with_an_unusable_url() {
        let apps = [
            app("ci-memory", "not a url", None, None),
            app("ci-memory", "", None, None),
            app("ci-memory", "http://ok:1", Some("Ok"), Some("ok")),
        ];
        assert_eq!(memory_candidates(&apps).len(), 1);
    }

    #[test]
    fn select_auto_picks_sole_candidate() {
        let c = [app(
            "ci-memory",
            "https://ci-memory-a.example.com",
            Some("A"),
            Some("a"),
        )];
        match select_memory(&c, None, None) {
            MemorySelection::Chosen(app) => assert_eq!(app.device_slug.as_deref(), Some("a")),
            other => panic!("expected Chosen, got {other:?}"),
        }
    }

    #[test]
    fn select_reuses_prior_device_slug_among_several() {
        let c = [
            app(
                "ci-memory",
                "https://ci-memory-a.example.com",
                Some("A"),
                Some("a"),
            ),
            app(
                "ci-memory",
                "https://ci-memory-b.example.com",
                Some("B"),
                Some("b"),
            ),
        ];
        match select_memory(&c, Some("b"), None) {
            MemorySelection::Chosen(app) => {
                assert_eq!(app.device_slug.as_deref(), Some("b"));
                assert!(app.url.contains("memory-b"));
            }
            other => panic!("expected Chosen, got {other:?}"),
        }
    }

    #[test]
    fn select_needs_choice_when_several_and_no_prior() {
        let c = [
            app(
                "ci-memory",
                "https://ci-memory-a.example.com",
                Some("A"),
                Some("a"),
            ),
            app(
                "ci-memory",
                "https://ci-memory-b.example.com",
                Some("B"),
                Some("b"),
            ),
        ];
        match select_memory(&c, None, None) {
            MemorySelection::NeedsChoice(list) => assert_eq!(list.len(), 2),
            other => panic!("expected NeedsChoice, got {other:?}"),
        }
    }
}
