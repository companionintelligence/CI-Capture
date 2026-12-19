use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const APP_QUALIFIER: &str = "com.compint";
/// Drives the on-disk config/data directory via `directories::ProjectDirs`.
///
/// Renamed from `CI-Applet` in the Companion Capture rebrand. This is a
/// deliberate clean break: existing v0.1.x installs keep their old directory
/// (`…/com.compint.com.compint.CI-Applet`) untouched but unread, so the app
/// starts fresh — no credentials, no watched folders, no device id. The bundle
/// identifier changed in the same release, which independently resets macOS
/// TCC grants, so a partial migration would have left users half-configured
/// and harder to diagnose than a clean first run.
pub(crate) const APP_NAME: &str = "Companion Capture";

/// What a Linux desktop knows this app by: the installed desktop file, which
/// cargo-packager names after the binary. GNOME's window tracker and its
/// screenshot portal both go by it, so the setup window and the autostart entry
/// have to use it too. See `permissions::gnome`.
pub(crate) const DESKTOP_ID: &str = env!("CARGO_PKG_NAME");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MinioConfig {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
    pub use_ssl: bool,
}

impl Default for MinioConfig {
    fn default() -> Self {
        Self {
            endpoint: "http://localhost:9000".to_string(),
            bucket: "ci-screens".to_string(),
            region: "us-east-1".to_string(),
            access_key: "minio".to_string(),
            secret_key: "minio123".to_string(),
            use_ssl: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PostgresConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
    pub require_ssl: bool,
}

impl Default for PostgresConfig {
    fn default() -> Self {
        Self {
            host: "localhost".to_string(),
            port: 5432,
            user: "postgres".to_string(),
            password: "postgres".to_string(),
            database: "ci".to_string(),
            require_ssl: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalysisConfig {
    pub endpoint: String,
    pub api_key: String,
    pub model: String,
}

impl Default for AnalysisConfig {
    fn default() -> Self {
        Self {
            // Empty by default: a non-empty endpoint is the applet's signal
            // that it should analyse screenshots locally (and tell CI-Server
            // to skip its own Ollama description). Defaulting to a localhost
            // URL where nothing listens made fresh installs suppress the
            // server description AND fail locally → zero-metadata frames. When
            // empty, CI-Server describes captures itself.
            endpoint: String::new(),
            api_key: "lm-studio".to_string(),
            model: "lmstudio-community/vision-large".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct IdentityConfig {
    pub user_id: Option<Uuid>,
    pub device_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CaptureConfig {
    pub screenshot_interval_secs: u64,
    pub diff_threshold_percent: f32,
    pub storage_dir: PathBuf,
    /// Prune locally stored screenshots older than this many days, whether or
    /// not they were uploaded. 0 disables age pruning. Uploaded frames are
    /// deleted immediately on server ack — this cap bounds the *unsent*
    /// backlog (and the legacy no-server path) so full-resolution screen
    /// content never accumulates unbounded on disk.
    #[serde(default = "default_retention_max_age_days")]
    pub retention_max_age_days: u64,
    /// Cap the total size of locally stored screenshots, pruning oldest
    /// first. 0 disables the size cap.
    #[serde(default = "default_retention_max_total_mb")]
    pub retention_max_total_mb: u64,
}

fn default_retention_max_age_days() -> u64 {
    14
}

fn default_retention_max_total_mb() -> u64 {
    2048
}

impl Default for CaptureConfig {
    fn default() -> Self {
        let default_dir = default_storage_dir().unwrap_or_else(|_| std::env::temp_dir());
        Self {
            screenshot_interval_secs: 300,
            diff_threshold_percent: 10.0,
            storage_dir: default_dir,
            retention_max_age_days: default_retention_max_age_days(),
            retention_max_total_mb: default_retention_max_total_mb(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct VizierConfig {
    pub enabled: bool,
    pub watch_path: Option<PathBuf>,
    pub all_connections: bool,
}

impl Default for VizierConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            watch_path: None,
            all_connections: false,
        }
    }
}

/// File-activity tracking lane. Watches a user-selected set of folders,
/// fingerprints changed files, converts the ones it can to Markdown, and
/// streams the result to CI-Server so the user's AI can remember them.
///
/// Capture is **off until `watched_paths` is non-empty** — the applet never
/// watches anything the user didn't explicitly add.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FileTrackerConfig {
    pub enabled: bool,
    /// Folders to watch recursively. Empty = lane is a no-op.
    pub watched_paths: Vec<PathBuf>,
    /// Extra user-defined ignore globs, stacked on top of the built-in
    /// defaults + non-disableable sensitive list.
    pub ignore_globs: Vec<String>,
    /// Per-file size cap in bytes; larger files record an event but no hash.
    pub max_file_bytes: u64,
    /// When true, converted Markdown content is included in the synced
    /// payload. When false, only metadata (path/size/hash) is sent.
    pub send_content: bool,
    /// Max bytes of converted Markdown to embed per event (keeps ingest
    /// payloads bounded; the full blob upload is a separate concern).
    pub max_content_bytes: usize,
}

impl Default for FileTrackerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            watched_paths: Vec::new(),
            ignore_globs: Vec::new(),
            max_file_bytes: 100 * 1024 * 1024,
            send_content: true,
            max_content_bytes: 256 * 1024,
        }
    }
}

/// BlueBubbles lane — prototype (see `crate::bluebubbles`). Off by default
/// and, like `FileTrackerConfig`, effectively a no-op until a host and
/// password are actually entered; `bluebubbles::is_runnable` is the single
/// source of truth for "should this lane poll."
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct BlueBubblesConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub use_https: bool,
    /// BlueBubbles' own server password — a full-control credential for the
    /// configured Mac. Stored in plaintext on disk, consistent with this
    /// file's existing precedent for local service credentials (Postgres,
    /// MinIO, above).
    pub password: String,
    pub poll_interval_secs: u64,
}

impl Default for BlueBubblesConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: 1234,
            use_https: false,
            password: String::new(),
            poll_interval_secs: 30,
        }
    }
}

/// Local iMessage/SMS lane — prototype (see `crate::imessage`). Off by
/// default; unlike `BlueBubblesConfig` there is no host/port/password to
/// enter, since it reads this Mac's own `~/Library/Messages/chat.db`
/// directly, gated by Full Disk Access rather than a saved credential.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ImessageConfig {
    pub enabled: bool,
    pub poll_interval_secs: u64,
}

impl Default for ImessageConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            poll_interval_secs: 30,
        }
    }
}

/// Device-activity lane — reads this Mac's own Apple "Knowledge" store
/// (`~/Library/Application Support/Knowledge/knowledgeC.db`: app usage,
/// media, notifications, Bluetooth, and opt-in Safari domains / synced
/// intents) and ships each row as a memory event plus a daily digest. See
/// `crate::knowledge`. Off by default and gated by Full Disk Access, like
/// `imessage`.
///
/// Stream selection is expressed as *deltas* from a code-side default set
/// (`crate::knowledge::facts::DEFAULT_STREAMS`) rather than as the set
/// itself: `load_or_default` persists the whole default config on first run,
/// so a stored `streams: Vec<_>` would freeze today's defaults into every
/// install and a stream added to the defaults later would never reach them.
/// Same reasoning as `FileTrackerConfig::ignore_globs` over
/// `watcher::ignore::DEFAULT_IGNORES`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct KnowledgeConfig {
    pub enabled: bool,
    pub poll_interval_secs: u64,
    /// Default streams the user has switched off (exact `ZSTREAMNAME`s such
    /// as `/app/mediaUsage`).
    pub disabled_streams: Vec<String>,
    /// Non-default streams the user has switched on: `/app/webUsage`
    /// (Safari domains, never URLs), `/app/intents` (needs
    /// `include_synced_devices` — every row here is donated by an iPhone or
    /// iPad), `/display/isBacklit` (only "on" spans of ≥ 5 min are shipped).
    pub extra_streams: Vec<String>,
    /// Ship rows the Knowledge store synced *from other devices*
    /// (`ZSOURCE.ZDEVICEID` set). Off: this Mac's own activity only.
    pub include_synced_devices: bool,
    /// Foreground-app and web sessions shorter than this many seconds are
    /// not shipped as individual events (73% of `/app/usage` rows on a real
    /// Mac are sub-30 s Cmd-Tab blips). Daily digests still count them.
    /// `0` ships every non-zero session.
    pub min_session_secs: u64,
    /// Bundle ids the user never wants reported (exact, case-insensitive),
    /// stacked on the non-disableable password-manager list in
    /// `crate::knowledge::facts::SENSITIVE_BUNDLE_IDS`.
    pub excluded_bundle_ids: Vec<String>,
    /// Web domains (suffix match) never reported when `/app/webUsage` is on,
    /// stacked on `crate::knowledge::facts::SENSITIVE_WEB_DOMAINS`.
    pub excluded_domains: Vec<String>,
    /// How far back the first crawl reaches. The store itself only keeps a
    /// few weeks, so this is a valve, not the usual bound. `0` = everything
    /// the store holds.
    pub backfill_days: u32,
    /// Emit one per-app event plus one summary per completed local day.
    pub daily_digest: bool,
}

impl Default for KnowledgeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            poll_interval_secs: 60,
            disabled_streams: Vec::new(),
            extra_streams: Vec::new(),
            include_synced_devices: false,
            min_session_secs: 30,
            excluded_bundle_ids: Vec::new(),
            excluded_domains: Vec::new(),
            backfill_days: 30,
            daily_digest: true,
        }
    }
}

/// "Open at login" — registers (or removes) an OS-level login item that
/// launches the applet automatically.
///
/// Off by default even though onboarding flips it on for new installs: a
/// `config.json` restored from backup, synced from another machine, or
/// hand-edited with this section simply absent must not silently gain a new
/// login item it never asked for. `#[serde(default)]` on `AppConfig` means an
/// absent `autostart` key deserializes to this `Default` impl, so "absent"
/// and "explicitly off" must be the same value.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AutostartConfig {
    pub enabled: bool,
}

/// The persisted applet configuration.
///
/// Every config struct in this module — this one and each section — carries a
/// struct-level `#[serde(default)]`. `load_or_default` propagates parse errors
/// and `main` treats them as fatal, so *any* missing key would otherwise stop
/// the tray from starting, leaving no UI to repair it from. Struct-level rather
/// than field-level is deliberate: a field-level default only rescues a wholly
/// absent section, while users are explicitly pointed at this file to hand-edit
/// and will delete individual keys. It also means a section can be retired in a
/// future release without bricking installs that still have it on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub capture: CaptureConfig,
    #[serde(default)]
    pub minio: MinioConfig,
    #[serde(default)]
    pub postgres: PostgresConfig,
    #[serde(default)]
    pub analysis: AnalysisConfig,
    #[serde(default)]
    pub identity: IdentityConfig,
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub vizier: VizierConfig,
    #[serde(default)]
    pub file_tracker: FileTrackerConfig,
    #[serde(default)]
    pub bluebubbles: BlueBubblesConfig,
    #[serde(default)]
    pub imessage: ImessageConfig,
    pub knowledge: KnowledgeConfig,
    #[serde(default)]
    pub autostart: AutostartConfig,
    #[serde(default)]
    pub oidc: OidcConfig,
    /// Tokens + claims captured from the last successful portal sign-in.
    #[serde(default)]
    pub oidc_session: Option<OidcSession>,
    /// Set once the first-run onboarding wizard has been completed (or skipped).
    /// Drives whether the wizard auto-opens on launch.
    #[serde(default)]
    pub onboarding_completed: bool,
    /// Language for the UI chrome. Defaults to [`Language::System`], which
    /// resolves against the host; an explicit choice is honoured from then on.
    /// See `crate::locale`.
    #[serde(default)]
    pub ui_language: crate::locale::Language,
    /// Send scrubbed panic reports to Sentry.
    ///
    /// Defaults to **`true`**: the fleet's posture is opt-out (owner decision,
    /// 2026-08-03), so reporting is on wherever a DSN was compiled in and the
    /// user turns it off. This is still the one path that sends anything to a
    /// machine the user does not own, which is why `crate::telemetry` scrubs
    /// every event and why a build with no DSN — every local build — sends
    /// nothing regardless of this flag.
    ///
    /// The field default is spelled out rather than derived because
    /// `bool::default()` is `false`; see the `Default` impl below, which exists
    /// for this field alone.
    #[serde(default = "crash_reporting_default")]
    pub crash_reporting: bool,
    /// Memories (by base URL) that refused an ML-DSA-65 sign-in token, and
    /// until when they are asked for Ed25519 only. See `crate::token_alg`.
    #[serde(default)]
    pub ed25519_only_memories: BTreeMap<String, chrono::DateTime<chrono::Utc>>,
}

/// `true` — see [`AppConfig::crash_reporting`].
fn crash_reporting_default() -> bool {
    true
}

impl Default for AppConfig {
    /// Hand-written, not derived, for one field: `crash_reporting` must default
    /// to `true` and `#[derive(Default)]` would quietly make it `false` — which
    /// would matter twice over, because `load_or_default` *persists* this value
    /// when there is no config file yet. Every other field is its own `Default`,
    /// and a field added later fails to compile here rather than defaulting by
    /// accident.
    fn default() -> Self {
        Self {
            capture: CaptureConfig::default(),
            minio: MinioConfig::default(),
            postgres: PostgresConfig::default(),
            analysis: AnalysisConfig::default(),
            identity: IdentityConfig::default(),
            server: ServerConfig::default(),
            vizier: VizierConfig::default(),
            file_tracker: FileTrackerConfig::default(),
            bluebubbles: BlueBubblesConfig::default(),
            imessage: ImessageConfig::default(),
            knowledge: KnowledgeConfig::default(),
            autostart: AutostartConfig::default(),
            oidc: OidcConfig::default(),
            oidc_session: None,
            onboarding_completed: false,
            ui_language: crate::locale::Language::default(),
            crash_reporting: crash_reporting_default(),
            ed25519_only_memories: BTreeMap::new(),
        }
    }
}

/// OpenID Connect client config for portal sign-in (Authorization Code +
/// PKCE). Discovery-driven, so only the issuer + client id usually change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct OidcConfig {
    /// Issuer base; the applet fetches `<issuer>/.well-known/openid-configuration`.
    pub issuer: String,
    /// Registered public client id for the applet.
    pub client_id: String,
    /// Space-delimited scopes (`offline_access` requests a refresh token).
    pub scopes: String,
    /// Loopback redirect the portal sends the code back to. Must be one of the
    /// client's registered redirect URIs and include a port.
    pub redirect_uri: String,
}

/// Production CI-Portal sign-in URL.
///
/// A real default rather than a blank field, so a fresh install — including a
/// headless `--login` with no config at all — signs in with zero typing.
/// `hub.ci.computer` is production; `hub.companionintelligence.com`, which
/// several repos still default to, is the dev worker per CI-Portal's
/// `wrangler.jsonc`. Self-hosters override `oidc.issuer`.
pub const DEFAULT_PORTAL_ISSUER: &str = "https://hub.ci.computer/api/auth";

impl Default for OidcConfig {
    fn default() -> Self {
        Self {
            issuer: DEFAULT_PORTAL_ISSUER.to_string(),
            client_id: "ci-applet".to_string(),
            scopes: "openid profile email offline_access".to_string(),
            redirect_uri: "http://127.0.0.1:0/callback".to_string(),
        }
    }
}

/// Tokens + identity from the last portal sign-in.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct OidcSession {
    pub id_token: Option<String>,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
    #[serde(default, deserialize_with = "optional_timestamp")]
    pub expires_at: Option<chrono::DateTime<chrono::Utc>>,
    pub subject: Option<String>,
    pub email: Option<String>,
    pub name: Option<String>,
}

/// A timestamp where `""` means none, as `null` does. Refusing it stopped the
/// app at startup ("parsing config: premature end of input") with no window
/// left to repair the file from.
fn optional_timestamp<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<chrono::DateTime<chrono::Utc>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    match Option::<String>::deserialize(deserializer)? {
        Some(raw) if !raw.trim().is_empty() => {
            raw.parse().map(Some).map_err(serde::de::Error::custom)
        }
        _ => Ok(None),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ServerConfig {
    pub portal_url: String,
    #[serde(default)]
    pub applet_auth_token: Option<String>,
    /// How `portal_url` came to hold its current value.
    ///
    /// Portal discovery may replace an address it set itself, but must never
    /// replace one the user typed — someone who deliberately pointed this
    /// machine at a specific server should not have it moved out from under them
    /// on the next sign-in.
    #[serde(default)]
    pub url_source: ServerUrlSource,
    /// Hub device slug for the Memory this Capture install chose (`deviceSlug`
    /// from Portal `/me/apps`). Many Capture installs may share the same slug.
    #[serde(default)]
    pub bound_device_slug: Option<String>,
    /// Display name for [`Self::bound_device_slug`] (tray / Settings).
    #[serde(default)]
    pub bound_device_name: Option<String>,
    /// Set when [`Self::portal_url`] is a self-hosted Memory the person chose:
    /// its `urn:ci:device:<id>`. Sign-in then asks for an id_token addressed to
    /// it, and `applet_auth_token` (a capture key it minted, or that id_token)
    /// goes to that address only. See [`AppConfig::retarget`].
    #[serde(default)]
    pub self_hosted_resource: Option<String>,
}

/// Provenance of [`ServerConfig::portal_url`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ServerUrlSource {
    /// Typed by the user, or inherited from a config written before this field
    /// existed — treated as manual so an upgrade cannot silently re-point an
    /// existing install.
    #[default]
    Manual,
    /// Resolved from CI-Portal's app discovery.
    Discovered,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            portal_url: String::new(),
            applet_auth_token: None,
            url_source: ServerUrlSource::Manual,
            bound_device_slug: None,
            bound_device_name: None,
            self_hosted_resource: None,
        }
    }
}

impl AppConfig {
    /// Point ingest at `url`, a self-hosted Memory when `self_hosted_resource`
    /// is set.
    ///
    /// A self-hosted Memory's credential must never go anywhere else, and one
    /// issued for another server must never go to it, so a move to or from one
    /// drops the credential and the device registration made with it. Moves
    /// between other servers keep both, as before.
    pub fn retarget(&mut self, url: String, self_hosted_resource: Option<String>) {
        let moved = url != self.server.portal_url
            || self_hosted_resource != self.server.self_hosted_resource;
        if moved && (self_hosted_resource.is_some() || self.server.self_hosted_resource.is_some()) {
            self.server.applet_auth_token = None;
            self.identity.device_id = None;
        }
        self.server.portal_url = url;
        self.server.self_hosted_resource = self_hosted_resource;
    }
}

pub struct ConfigManager {
    path: PathBuf,
}

impl ConfigManager {
    pub fn new() -> Result<Self> {
        let dir = ensure_config_dir()?;
        Ok(Self {
            path: dir.join("config.json"),
        })
    }

    /// A manager over a scratch file, so a test never reads or writes this
    /// machine's own `config.json`.
    #[cfg(test)]
    pub(crate) fn at(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load_or_default(&self) -> Result<AppConfig> {
        if self.path.exists() {
            let data = fs::read_to_string(&self.path)
                .with_context(|| format!("reading config at {}", self.path.display()))?;
            let config: AppConfig =
                serde_json::from_str(&data).with_context(|| "parsing config".to_string())?;
            Ok(config)
        } else {
            let config = AppConfig::default();
            self.save(&config)?;
            Ok(config)
        }
    }

    /// Atomic save: write to a sibling temp file, then rename over
    /// `config.json`. Three writers share this file (tray process, settings
    /// child process, token-refresh thread) — the rename guarantees a reader
    /// never sees torn JSON, whichever writer lands last.
    pub fn save(&self, config: &AppConfig) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating config dir {}", parent.display()))?;
        }
        let serialized = serde_json::to_string_pretty(config)?;
        let tmp = self
            .path
            .with_extension(format!("json.tmp.{}", std::process::id()));
        fs::write(&tmp, serialized)
            .with_context(|| format!("writing config temp file {}", tmp.display()))?;
        fs::rename(&tmp, &self.path).with_context(|| {
            let _ = fs::remove_file(&tmp);
            format!("committing config to {}", self.path.display())
        })?;
        Ok(())
    }
}

fn ensure_config_dir() -> Result<PathBuf> {
    let dirs = ProjectDirs::from(APP_QUALIFIER, APP_QUALIFIER, APP_NAME)
        .context("locating project directory")?;
    let dir = dirs.config_dir();
    fs::create_dir_all(dir)
        .with_context(|| format!("creating config directory {}", dir.display()))?;
    Ok(dir.to_path_buf())
}

/// Path to the durable file-event queue database (SQLite). Lives next to
/// the other applet data so it survives restarts and network outages.
pub fn queue_db_path() -> Result<PathBuf> {
    let dirs = ProjectDirs::from(APP_QUALIFIER, APP_QUALIFIER, APP_NAME)
        .context("locating data directory")?;
    let data_dir = dirs.data_dir();
    fs::create_dir_all(data_dir)
        .with_context(|| format!("creating data dir {}", data_dir.display()))?;
    Ok(data_dir.join("file-tracker-queue.db"))
}

/// Path to the BlueBubbles lane's sync cursor (plain JSON, not the SQLite
/// queue file_tracker uses — see `crate::bluebubbles` for why).
pub fn bluebubbles_cursor_path() -> Result<PathBuf> {
    let dirs = ProjectDirs::from(APP_QUALIFIER, APP_QUALIFIER, APP_NAME)
        .context("locating data directory")?;
    let data_dir = dirs.data_dir();
    fs::create_dir_all(data_dir)
        .with_context(|| format!("creating data dir {}", data_dir.display()))?;
    Ok(data_dir.join("bluebubbles-cursor.json"))
}

/// Path to the local iMessage lane's sync cursor.
pub fn imessage_cursor_path() -> Result<PathBuf> {
    let dirs = ProjectDirs::from(APP_QUALIFIER, APP_QUALIFIER, APP_NAME)
        .context("locating data directory")?;
    let data_dir = dirs.data_dir();
    fs::create_dir_all(data_dir)
        .with_context(|| format!("creating data dir {}", data_dir.display()))?;
    Ok(data_dir.join("imessage-cursor.json"))
}

/// Path to the Knowledge (device-activity) lane's sync cursor.
pub fn knowledge_cursor_path() -> Result<PathBuf> {
    let dirs = ProjectDirs::from(APP_QUALIFIER, APP_QUALIFIER, APP_NAME)
        .context("locating data directory")?;
    let data_dir = dirs.data_dir();
    fs::create_dir_all(data_dir)
        .with_context(|| format!("creating data dir {}", data_dir.display()))?;
    Ok(data_dir.join("knowledge-cursor.json"))
}

/// Path to the Knowledge lane's park file: one JSON line per event CI-Server
/// permanently rejected, kept so nothing is dropped and the operator can
/// replay it (`KNOWLEDGE_REPLAY_REJECTED=<path> --import-knowledge-once`).
pub fn knowledge_rejected_path() -> Result<PathBuf> {
    let dirs = ProjectDirs::from(APP_QUALIFIER, APP_QUALIFIER, APP_NAME)
        .context("locating data directory")?;
    let data_dir = dirs.data_dir();
    fs::create_dir_all(data_dir)
        .with_context(|| format!("creating data dir {}", data_dir.display()))?;
    Ok(data_dir.join("knowledge-rejected.jsonl"))
}

/// Path to the advisory single-instance lock file. Held (via `fd-lock`) for
/// the whole process lifetime so a second launch can detect a running
/// instance and hand off to it instead of starting a duplicate tray/event
/// loop. Lives in the data dir alongside the other per-install state files
/// above, not the config dir — it is runtime state, never something a user
/// would want to hand-edit or sync.
pub fn single_instance_lock_path() -> Result<PathBuf> {
    let dirs = ProjectDirs::from(APP_QUALIFIER, APP_QUALIFIER, APP_NAME)
        .context("locating data directory")?;
    let data_dir = dirs.data_dir();
    fs::create_dir_all(data_dir)
        .with_context(|| format!("creating data dir {}", data_dir.display()))?;
    Ok(data_dir.join("companion-capture.lock"))
}

pub fn default_storage_dir() -> Result<PathBuf> {
    let dirs = ProjectDirs::from(APP_QUALIFIER, APP_QUALIFIER, APP_NAME)
        .context("locating storage directory")?;
    let data_dir = dirs.data_dir();
    fs::create_dir_all(data_dir)
        .with_context(|| format!("creating data dir {}", data_dir.display()))?;
    let screenshot_dir = data_dir.join("screenshots");
    fs::create_dir_all(&screenshot_dir)
        .with_context(|| format!("creating screenshot dir {}", screenshot_dir.display()))?;
    Ok(screenshot_dir)
}

#[cfg(test)]
mod analysis_default_tests {
    use super::AnalysisConfig;

    #[test]
    fn default_endpoint_is_empty_so_server_analyses() {
        // A non-empty default made fresh installs suppress the server
        // description then fail locally → zero-metadata frames.
        assert!(
            AnalysisConfig::default().endpoint.is_empty(),
            "default analysis endpoint must be empty (server-side analysis)"
        );
    }
}

#[cfg(test)]
mod rebrand_tests {
    use super::*;

    /// The single-instance lock must sit beside the other per-install runtime
    /// state, in the data dir — never in the config dir, which is the tree a
    /// user syncs or hand-edits. A lock file synced between machines is
    /// meaningless at best; a lock file a user opens in an editor is worse.
    /// `main` acquires this before spawning the capture worker, so a wrong
    /// path here is what would let two workers race the same queue DB.
    #[test]
    fn the_single_instance_lock_lives_beside_the_other_runtime_state() {
        let lock = single_instance_lock_path().expect("resolving the lock path");
        let queue = queue_db_path().expect("resolving the queue db path");
        assert_eq!(
            lock.parent(),
            queue.parent(),
            "the lock belongs in the data dir next to the queue DB, not the config dir"
        );
    }

    /// Every launch must contend for the *same* file, so the path has to be
    /// derived, not generated — a per-call temp name would hand every
    /// duplicate launch its own uncontended lock and silently defeat the
    /// guard while still looking like it worked.
    #[test]
    fn the_single_instance_lock_path_is_stable_across_calls() {
        let first = single_instance_lock_path().expect("resolving the lock path");
        let second = single_instance_lock_path().expect("resolving the lock path again");
        assert_eq!(first, second);
    }

    /// A config.json missing whole sections must still load. `load_or_default`
    /// propagates parse errors and `main` treats them as fatal, so without
    /// `#[serde(default)]` on every section a hand-edited or forward-migrated
    /// file would stop the tray from starting with no UI left to repair it from.
    #[test]
    fn config_loads_with_every_section_absent() {
        let cfg: AppConfig = serde_json::from_str("{}").expect("empty object must load");
        assert_eq!(cfg.capture.screenshot_interval_secs, 300);
        assert_eq!(cfg.postgres.port, 5432);
        assert!(cfg.server.portal_url.is_empty());
        assert!(!cfg.onboarding_completed);
        // The knowledge lane is off until switched on, and its stream
        // deltas start empty so the code-side defaults apply.
        assert!(!cfg.knowledge.enabled);
        assert!(cfg.knowledge.extra_streams.is_empty());
        assert_eq!(cfg.knowledge.min_session_secs, 30);
        assert_eq!(cfg.knowledge.backfill_days, 30);
        assert!(cfg.knowledge.daily_digest);
        // A restored config.json without this field must not silently gain
        // a new login item — see `AutostartConfig`'s doc comment.
        assert!(!cfg.autostart.enabled);
    }

    /// Seen on a real install: `"expires_at": ""` stopped startup with
    /// "parsing config: premature end of input".
    #[test]
    fn an_empty_expires_at_loads_as_none() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.json");
        std::fs::write(&path, r#"{ "oidc_session": { "expires_at": "" } }"#).unwrap();

        let cfg = ConfigManager::at(path)
            .load_or_default()
            .expect("an empty timestamp must not stop startup");
        assert_eq!(cfg.oidc_session.expect("session kept").expires_at, None);

        // `null` and a real timestamp read as they always did.
        let session: OidcSession = serde_json::from_str(r#"{ "expires_at": null }"#).unwrap();
        assert_eq!(session.expires_at, None);
        let session: OidcSession =
            serde_json::from_str(r#"{ "expires_at": "2026-11-29T12:00:00Z" }"#).unwrap();
        assert_eq!(
            session.expires_at.map(|t| t.timestamp()),
            Some(1_795_953_600)
        );
        assert!(serde_json::from_str::<OidcSession>(r#"{ "expires_at": "soon" }"#).is_err());
    }

    #[test]
    fn a_self_hosted_credential_never_follows_the_address_elsewhere() {
        let bound = || {
            let mut cfg = AppConfig::default();
            cfg.server.portal_url = "https://mem.example.com/".into();
            cfg.server.self_hosted_resource = Some("urn:ci:device:sh-1".into());
            cfg.server.applet_auth_token = Some("self-hosted-key".into());
            cfg.identity.device_id = Some(Uuid::new_v4());
            cfg
        };

        // Staying put keeps everything.
        let mut cfg = bound();
        cfg.retarget(
            "https://mem.example.com/".into(),
            Some("urn:ci:device:sh-1".into()),
        );
        assert_eq!(
            cfg.server.applet_auth_token.as_deref(),
            Some("self-hosted-key")
        );
        assert!(cfg.identity.device_id.is_some());

        // Leaving it, in any direction, drops its credential.
        for (url, resource) in [
            ("https://hub.example.com/", None),
            ("", None),
            ("https://other.example.com/", Some("urn:ci:device:sh-2")),
            ("https://mem.example.com/", None),
        ] {
            let mut cfg = bound();
            cfg.retarget(url.into(), resource.map(str::to_string));
            assert_eq!(cfg.server.applet_auth_token, None, "{url} {resource:?}");
            assert_eq!(cfg.identity.device_id, None, "{url} {resource:?}");
            assert_eq!(cfg.server.portal_url, url);
        }

        // Nothing issued elsewhere reaches a self-hosted Memory either.
        let mut cfg = AppConfig::default();
        cfg.server.portal_url = "https://hub.example.com/".into();
        cfg.server.applet_auth_token = Some("hub-key".into());
        cfg.retarget(
            "https://mem.example.com/".into(),
            Some("urn:ci:device:sh-1".into()),
        );
        assert_eq!(cfg.server.applet_auth_token, None);

        // Between other servers, as before.
        let mut cfg = AppConfig::default();
        cfg.server.portal_url = "https://a.example.com/".into();
        cfg.server.applet_auth_token = Some("hub-key".into());
        cfg.retarget("https://b.example.com/".into(), None);
        assert_eq!(cfg.server.applet_auth_token.as_deref(), Some("hub-key"));
    }

    /// Retiring the minio/postgres sections must not brick existing installs.
    #[test]
    fn config_loads_with_infra_sections_removed() {
        let json = r#"{
            "server": { "portal_url": "http://core-1:8642" },
            "file_tracker": { "enabled": true, "watched_paths": [] }
        }"#;
        let cfg: AppConfig = serde_json::from_str(json).expect("must load");
        assert_eq!(cfg.server.portal_url, "http://core-1:8642");
        assert_eq!(cfg.minio.bucket, "ci-screens");
    }

    /// The posture is opt-out, so both paths that produce a config without an
    /// explicit choice must produce `true`.
    ///
    /// Two paths, not one, and they are easy to get out of step: `#[serde(default)]`
    /// at the *field* level would use `bool::default()` (false) and quietly
    /// override the container default, while `#[derive(Default)]` would make
    /// `load_or_default` **persist** `false` into a fresh install's config.json.
    #[test]
    fn crash_reporting_defaults_to_on() {
        assert!(AppConfig::default().crash_reporting);
        let cfg: AppConfig = serde_json::from_str("{}").expect("empty object must load");
        assert!(
            cfg.crash_reporting,
            "a config with no key must default to on"
        );
    }

    /// …and an explicit `false` is honoured, which is the whole point of a
    /// toggle. A user who turned it off must stay off across upgrades.
    #[test]
    fn an_explicit_crash_reporting_choice_wins() {
        let off: AppConfig = serde_json::from_str(r#"{ "crash_reporting": false }"#).unwrap();
        assert!(!off.crash_reporting);
        let on: AppConfig = serde_json::from_str(r#"{ "crash_reporting": true }"#).unwrap();
        assert!(on.crash_reporting);
    }

    /// Unknown keys are ignored rather than rejected, so a config written by a
    /// newer build still loads in an older one.
    #[test]
    fn config_ignores_unknown_keys() {
        let json = r#"{ "server": { "portal_url": "http://x:1" }, "future_section": { "a": 1 } }"#;
        let cfg: AppConfig = serde_json::from_str(json).expect("must ignore unknown keys");
        assert_eq!(cfg.server.portal_url, "http://x:1");
    }
}
