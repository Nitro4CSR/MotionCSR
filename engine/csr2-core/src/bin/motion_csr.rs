#![cfg_attr(windows, windows_subsystem = "windows")]
//! Motion CSR (2026-10-01az): launcher, local web server and HTTP API for the CSR2 optimizer.
//!
//! On Windows the launcher is a window (2026-10-08, `gui.rs`) with the app icon in the taskbar;
//! `--console` keeps the console launcher below, `--headless` runs without any window.
//!
//!     motion-csr [--port 4444] [--scope local|network] [--no-update] [--update-assets [--force]] [--threads N] [--no-browser] [--stopped]
//!                [--headless] [--optimizer PATH] [--workdir DIR] [--out DIR] [--meta DIR] [--cache-dir DIR]
//!                [--state-dir DIR]
//!
//! The launcher window (a console) controls the server:
//!     S start / stop   L local scope   N network scope (LAN)   U update game data   O open browser
//!     C change port   T threads   Q quit
//! Local scope listens on 127.0.0.1 (this computer only); network scope listens on all interfaces so
//! other devices on the network can connect.  Browsers on this computer get the same controls in
//! the page header.  Open pages redirect themselves when the scope or port changes.
//!
//! Settings persist in `motion_csr.json`, colours in `motion_csr_theme.json`.  Everything the
//! application downloads or generates (game data, result cache, history, settings) lives in its
//! data folder, `%APPDATA%\.motion_csr` on Windows and `~/.motion_csr` elsewhere
//! (`project_paths`; development builds use their checkout, `--workdir` chooses another).  Every optimization runs as a child
//! `csr2-optimize --progress-json [--report] -` process (request on stdin): jobs are isolated, can be
//! cancelled, share the CLI result cache, and run one at a time (later jobs queue).
//!
//! Documentation: GET /docs (web/docs, API.md).
//! HTTP API (JSON, CORS enabled) — see API.md / GET /api/docs (page) or /api/docs.md (Markdown):
//!   GET  /api/status                server state, scope, canonical URL for this client
//!   GET  /api/cars                  car list + goals
//!   POST /api/car-info              {car, ec_level, acquisition, restoration} -> form metadata
//!   POST /api/optimize              request (or {request, threads, no_cache, report}) -> result (blocking)
//!   POST /api/jobs                  {request, threads?, no_cache?, report?} -> {id} (non-blocking)
//!   GET  /api/jobs                  job summaries
//!   GET  /api/jobs/ID?since=N       state, progress events from N, best-so-far, result / error
//!   POST /api/jobs/ID/cancel
//!   POST /api/jobs/ID/finish        stop a running job with its best complete result so far
//!   GET  /api/theme                 theme file
//!   POST /api/server                {scope?, port?, stop?}   (only from this computer)

use std::collections::{BTreeMap, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

// Windows: a windowed program (no console window); the console modes attach one on demand.
#[cfg(windows)]
#[path = "motion_csr/gui.rs"]
mod gui;
// Linux (2026-10-08): the same window with GTK 3 (loaded at run time; console mode without it).
#[cfg(target_os = "linux")]
#[path = "motion_csr/gui_gtk.rs"]
mod gui;
#[path = "motion_csr/self_update.rs"]
mod self_update;
#[path = "motion_csr/updates.rs"]
mod updates;

const APP_NAME: &str = "Motion CSR";
/// The version a release build carries (`MOTION_CSR_VERSION`, set by the release workflows:
/// `1.2.0`, `1.2.1-nightly.7`); "dev" for other builds.
const VERSION: &str = match option_env!("MOTION_CSR_VERSION") {
    Some(v) => v,
    None => "dev",
};
const INDEX_HTML: &str = include_str!("../../web/index.html");
const API_MD: &str = include_str!("../../web/API.md");
/// The documentation pages (2026-12-23), as `/docs/<name>.md`: plain-language guides for players
/// (web/docs) and the API guide.
const DOC_PAGES: [(&str, &str); 5] = [
    ("guide", include_str!("../../web/docs/guide.md")),
    ("results", include_str!("../../web/docs/results.md")),
    ("performance", include_str!("../../web/docs/performance.md")),
    ("help", include_str!("../../web/docs/help.md")),
    ("api", API_MD),
];
/// The page that shows them (`/docs`, `/docs/<name>`, `/api/docs`), in the web view's theme.
const DOCS_HTML: &str = include_str!("../../web/docs.html");
const DEFAULT_THEME: &str = include_str!("../../web/theme.default.json");
const FAVICON: &str = include_str!("../../web/favicon.svg");
// Images of the web UI: rarity star textures (CSR2 6.8.0 art, 4x reconstructed;
// web/stars/SOURCE.md) and the fusion slot sprites (web/fusion/SOURCE.md).
const WEB_IMAGES: [(&str, &[u8]); 7] = [
    (
        "/stars/gold.png",
        include_bytes!("../../web/stars/gold.png"),
    ),
    (
        "/stars/purple.png",
        include_bytes!("../../web/stars/purple.png"),
    ),
    (
        "/stars/empty.png",
        include_bytes!("../../web/stars/empty.png"),
    ),
    (
        "/stars/glint.png",
        include_bytes!("../../web/stars/glint.png"),
    ),
    (
        "/stars/outline-motion.png",
        include_bytes!("../../web/stars/outline-motion.png"),
    ),
    (
        "/fusion/slots.png",
        include_bytes!("../../web/fusion/slots.png"),
    ),
    (
        "/fusion/glow.png",
        include_bytes!("../../web/fusion/glow.png"),
    ),
];
const MAX_EVENTS: usize = 5000;
const MAX_JOBS: usize = 50;
const GRACE: Duration = Duration::from_secs(4);
const DEFAULT_PORT: u16 = 4444;
/// The shared online result cache (`relay/`), used unless `online_cache.url` names another one.
const ONLINE_CACHE_URL: &str = "https://motion-csr-cache.nitro4csr.workers.dev";
/// Ports the launcher accepts (settings file, --port, window, console, API).
const PORTS: std::ops::RangeInclusive<u64> = 1024..=65535;
static FIREWALL_SETUP: Mutex<()> = Mutex::new(());
static FIREWALL_ERROR: Mutex<Option<String>> = Mutex::new(None);

// ------------------------------------------------------------------------------------------------
// Settings and paths

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scope {
    Local,
    Private,
}

impl Scope {
    fn name(self) -> &'static str {
        match self {
            Scope::Local => "local",
            Scope::Private => "network",
        }
    }
    fn parse(s: &str) -> Option<Scope> {
        match s.to_ascii_lowercase().as_str() {
            "local" => Some(Scope::Local),
            "private" | "lan" | "network" => Some(Scope::Private),
            _ => None,
        }
    }
    fn ip(self) -> IpAddr {
        match self {
            Scope::Local => IpAddr::V4(Ipv4Addr::LOCALHOST),
            Scope::Private => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        }
    }
}

#[derive(Clone)]
struct Settings {
    port: u16,
    scope: Scope,
    threads: Option<usize>,
    open_browser: bool,
    autostart: bool,
    firewall_rule_added: bool,
    assets: csr2_core::game_assets::AssetConfig,
    /// launcher window colours: 0 = as Windows, 1 = light, 2 = dark
    launcher_theme: u8,
    online: OnlineCacheSettings,
    /// the release channel the update check follows
    update_channel: updates::Channel,
}

/// `online_cache` of the settings: the shared result cache (`csr2_core::online_cache`).
#[derive(Clone, Debug, PartialEq)]
struct OnlineCacheSettings {
    enabled: bool,
    /// relay URL; empty = the built-in one (`ONLINE_CACHE_URL`)
    url: String,
    /// send the build searches computed here
    upload: bool,
    /// the relay's administrator token (the developer's computer only: uploads are served at once)
    admin_token: String,
}

impl OnlineCacheSettings {
    fn from_json(v: Option<&Value>) -> Self {
        let get = |k: &str| v.and_then(|v| v.get(k));
        let text = |k: &str| {
            get(k)
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string()
        };
        Self {
            enabled: get("enabled").and_then(Value::as_bool).unwrap_or(true),
            url: text("url"),
            upload: get("upload").and_then(Value::as_bool).unwrap_or(true),
            admin_token: text("admin_token"),
        }
    }
    fn to_json(&self) -> Value {
        json!({"enabled": self.enabled, "url": self.url, "upload": self.upload, "admin_token": self.admin_token})
    }
    /// The relay in use, if any.
    fn relay(&self) -> Option<&str> {
        let url = if self.url.is_empty() {
            ONLINE_CACHE_URL
        } else {
            &self.url
        };
        (self.enabled && !url.is_empty()).then_some(url)
    }
}

/// What the online cache is, beside its switch (launcher window, console).
fn online_note(on: bool) -> &'static str {
    if on {
        "Shares your searches and their results anonymously and gives you everyone's."
    } else {
        "Nothing is shared or downloaded; every search runs on this computer."
    }
}

fn online_on() -> bool {
    app().settings.lock().unwrap().online.enabled
}

fn update_channel() -> updates::Channel {
    app().settings.lock().unwrap().update_channel
}

/// Follows another release channel and checks it at once.
fn set_update_channel(ch: updates::Channel, source: &str) {
    {
        let mut s = app().settings.lock().unwrap();
        if s.update_channel == ch {
            return;
        }
        s.update_channel = ch;
    }
    save_settings();
    say(&format!("update channel: {} ({source})", ch.label()));
    check_updates();
}

/// Checks the release channel in the background; a newer version is announced in the log.
fn check_updates() {
    {
        let mut u = app().update.lock().unwrap();
        if u.checking {
            return;
        }
        u.checking = true;
    }
    std::thread::spawn(|| {
        let ch = update_channel();
        let r = updates::check(ch, VERSION);
        let mut u = app().update.lock().unwrap();
        u.checking = false;
        u.checked = true;
        match r {
            Ok(latest) => {
                u.error = None;
                let mut fetch = None;
                if let Some(l) = latest.as_ref().filter(|l| updates::is_newer(l, VERSION)) {
                    let fresh = u.latest.as_ref() != Some(l);
                    if fresh {
                        say(&format!(
                            "update available: {APP_NAME} {} ({}): {}",
                            l.version,
                            ch.label(),
                            l.download
                        ));
                    }
                    if u.ready.as_deref() != Some(l.version.as_str()) && !u.downloading {
                        u.downloading = true;
                        u.stage_error = None;
                        fetch = Some(l.clone());
                    }
                }
                u.latest = latest;
                drop(u);
                if let Some(l) = fetch {
                    download_update_files(l);
                }
            }
            Err(e) => u.error = Some(e),
        }
    });
}

/// The folder updates are downloaded to (`self_update`).
fn update_dir() -> PathBuf {
    app().paths.state_root().join("update")
}

/// Downloads and checks `release` in this thread (check_updates' thread).
fn download_update_files(release: updates::Release) {
    let r = self_update::download(&update_dir(), &release, &format!("Motion-CSR/{VERSION}"));
    let mut u = app().update.lock().unwrap();
    u.downloading = false;
    match r {
        Ok(v) => {
            say(&format!(
                "update downloaded: {APP_NAME} {v}; {}",
                if cfg!(target_os = "android") {
                    "tap Update to install it, or it is offered at the next start"
                } else {
                    "it is installed with the Update button or at the next start"
                }
            ));
            u.ready = Some(v);
        }
        Err(e) => {
            say(&format!(
                "update {}: automatic download failed ({e}); download it by hand: {}",
                release.version, release.download
            ));
            u.stage_error = Some(e);
        }
    }
}

/// Installs the downloaded update once no optimization runs or waits, and restarts with it
/// (the Update button).  On Android the app installs it (`Updater.java`).
fn install_update(source: &str) -> Result<(), String> {
    if cfg!(target_os = "android") {
        return Err("the app installs the update itself".into());
    }
    let version = {
        let mut u = app().update.lock().unwrap();
        let Some(v) = u.ready.clone() else {
            return Err("no update has been downloaded".into());
        };
        if u.installing {
            return Ok(());
        }
        u.installing = true;
        v
    };
    say(&format!("installing {APP_NAME} {version} ({source})…"));
    std::thread::spawn(move || {
        let mut waited = false;
        loop {
            let busy = {
                let j = app().jobs.lock().unwrap();
                j.running.is_some() || !j.queue.is_empty()
            } || app().refresh.lock().unwrap().running;
            if !busy {
                break;
            }
            if !waited {
                say("the update is installed when the running optimization ends");
                waited = true;
            }
            std::thread::sleep(Duration::from_secs(2));
        }
        let r = std::env::current_exe()
            .map_err(|e| e.to_string())
            .and_then(|exe| {
                installable(&exe)?;
                self_update::install(&update_dir(), &version, &exe, &app().paths.optimizer)?;
                Ok(exe)
            });
        match r {
            Ok(exe) => {
                say(&format!("{APP_NAME} {version} installed; restarting…"));
                stop_server();
                let e = self_update::restart(&exe, VERSION);
                say(&format!("{e}; start {APP_NAME} again"));
            }
            Err(e) => {
                say(&format!("update {version} not installed: {e}"));
                let mut u = app().update.lock().unwrap();
                u.installing = false;
                u.stage_error = Some(e);
            }
        }
    });
    Ok(())
}

/// Updates replace the launcher and the optimizer beside it, as a release has them; a build run
/// from the source (or with --optimizer elsewhere) is not updated.
fn installable(exe: &Path) -> Result<(), String> {
    if updates::Version::parse(VERSION).is_none() {
        return Err("a development build does not update itself".into());
    }
    if app().paths.optimizer.parent() != exe.parent() {
        return Err("the optimizer is not beside the launcher; update by hand".into());
    }
    Ok(())
}

/// The update check now and every six hours.
fn start_update_checks() {
    std::thread::spawn(|| {
        loop {
            check_updates();
            std::thread::sleep(Duration::from_secs(6 * 3600));
        }
    });
}

/// What the update check found, in words, the download page when a newer version could not be
/// downloaded by itself, and whether a downloaded one waits to be installed.
fn update_text() -> UpdateView {
    update_text_for(update_channel())
}

/// [`update_text`] for the channel `ch` (callers that hold the settings).
fn update_text_for(ch: updates::Channel) -> UpdateView {
    let u = app().update.lock().unwrap();
    let view = |text: String| UpdateView {
        text,
        download: None,
        ready: false,
    };
    if let Some(v) = &u.ready {
        return UpdateView {
            text: if u.installing {
                format!("Installing {APP_NAME} {v}…")
            } else if cfg!(target_os = "android") {
                format!("{APP_NAME} {v} is ready: tap Update to install it.")
            } else {
                format!("{APP_NAME} {v} is ready: Update installs it now, or the next start does.")
            },
            download: None,
            ready: !u.installing,
        };
    }
    if u.checking {
        return view("Checking for updates…".into());
    }
    if let Some(e) = &u.error {
        return view(format!("Could not check for updates: {e}"));
    }
    if !u.checked {
        return view(String::new());
    }
    match &u.latest {
        None => view(format!("No {} release yet.", ch.label())),
        Some(l) if updates::is_newer(l, VERSION) => {
            if u.downloading {
                view(format!("Downloading {APP_NAME} {}…", l.version))
            } else {
                UpdateView {
                    text: format!(
                        "{APP_NAME} {} is available (you have {VERSION}){}",
                        l.version,
                        match &u.stage_error {
                            Some(e) => format!(
                                "; it could not be installed by itself ({e}): Update opens the download."
                            ),
                            None => ".".into(),
                        }
                    ),
                    download: Some(l.download.clone()),
                    ready: false,
                }
            }
        }
        Some(l) if updates::Version::parse(VERSION).is_none() => view(format!(
            "Development build; the newest {} release is {}.",
            ch.label(),
            l.version
        )),
        Some(_) => view(format!("Up to date ({VERSION}).")),
    }
}

/// Switches the online cache on or off (from the next optimization on).
fn set_online(on: bool, source: &str) {
    {
        let mut s = app().settings.lock().unwrap();
        if s.online.enabled == on {
            return;
        }
        s.online.enabled = on;
    }
    save_settings();
    say(&format!(
        "online cache turned {} ({source})",
        if on { "on" } else { "off" }
    ));
}

const LAUNCHER_THEMES: [&str; 3] = ["system", "light", "dark"];

impl Settings {
    fn to_json(&self) -> Value {
        json!({
            "_help": "Motion CSR launcher settings. scope: local (this computer only) or network (devices on your network). threads: null = all. assets.auto_update: download the latest game data before the server starts. online_cache: the shared result cache of full build searches (enabled; url: empty = the built-in relay; upload: send the searches computed here; admin_token: the developer's only). updates.channel: stable or nightly, the releases the update check looks for.",
            "port": self.port, "scope": self.scope.name(), "threads": self.threads,
            "open_browser": self.open_browser, "autostart": self.autostart, "assets": self.assets.to_json(),
            "firewall_rule_added": self.firewall_rule_added,
            "launcher_theme": LAUNCHER_THEMES[self.launcher_theme.min(2) as usize],
            "online_cache": self.online.to_json(),
            "updates": {"channel": self.update_channel.name()},
        })
    }
    fn from_json(v: &Value) -> Settings {
        let d = Settings {
            port: DEFAULT_PORT,
            scope: Scope::Local,
            threads: None,
            open_browser: true,
            autostart: true,
            firewall_rule_added: false,
            assets: Default::default(),
            launcher_theme: 0,
            online: OnlineCacheSettings::from_json(None),
            update_channel: updates::Channel::Stable,
        };
        Settings {
            port: v
                .get("port")
                .and_then(Value::as_u64)
                .filter(|&p| PORTS.contains(&p))
                .map_or(d.port, |p| p as u16),
            scope: v
                .get("scope")
                .and_then(Value::as_str)
                .and_then(Scope::parse)
                .unwrap_or(d.scope),
            threads: v
                .get("threads")
                .and_then(Value::as_u64)
                .filter(|&t| t > 0)
                .map(|t| t as usize),
            open_browser: v
                .get("open_browser")
                .and_then(Value::as_bool)
                .unwrap_or(d.open_browser),
            autostart: v
                .get("autostart")
                .and_then(Value::as_bool)
                .unwrap_or(d.autostart),
            firewall_rule_added: v
                .get("firewall_rule_added")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            assets: csr2_core::game_assets::AssetConfig::from_json(v.get("assets")),
            launcher_theme: v
                .get("launcher_theme")
                .and_then(Value::as_str)
                .and_then(|t| LAUNCHER_THEMES.iter().position(|x| *x == t))
                .map_or(d.launcher_theme, |i| i as u8),
            online: OnlineCacheSettings::from_json(v.get("online_cache")),
            update_channel: v["updates"]["channel"]
                .as_str()
                .and_then(updates::Channel::parse)
                .unwrap_or(d.update_channel),
        }
    }
}

struct Paths {
    root: PathBuf,
    workdir: PathBuf,
    /// `--state-dir`: settings, theme, web UI settings, history and the result cache, apart from
    /// the game data (the Android app keeps them where an app update leaves them alone)
    state: Option<PathBuf>,
    optimizer: PathBuf,
    passthrough: Vec<String>,
}

impl Paths {
    fn state_root(&self) -> &Path {
        self.state.as_deref().unwrap_or(&self.root)
    }
    fn settings(&self) -> PathBuf {
        self.state_root().join("motion_csr.json")
    }
    fn theme(&self) -> PathBuf {
        self.state_root().join("motion_csr_theme.json")
    }
    /// The web UI's settings on this device (`/api/ui-settings`).
    fn ui_settings(&self) -> PathBuf {
        self.state_root().join("motion_csr_ui.json")
    }
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// The data folder (`project_paths::discover`, or `--workdir`) and the optimizer beside this binary.
fn discover(
    workdir: Option<PathBuf>,
    optimizer: Option<PathBuf>,
) -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_dir = exe.parent().map(Path::to_path_buf).unwrap_or_default();
    let workdir = match workdir {
        Some(w) => w,
        None => csr2_core::project_paths::discover()?,
    };
    let workdir = if workdir.is_absolute() {
        workdir
    } else {
        std::env::current_dir()
            .map_err(|e| e.to_string())?
            .join(workdir)
    };
    let root = workdir.clone();
    let optimizer = optimizer.unwrap_or_else(|| {
        // macOS (2026-12-01): the release names its files `MotionCSR-macos` / `optimize-macos`
        // (universal: Intel and Apple Silicon), so they can sit beside the Linux ones
        if cfg!(target_os = "macos") {
            let mac = exe_dir.join("optimize-macos");
            if mac.exists() {
                return mac;
            }
        }
        let published = exe_dir.join(exe_name("optimize"));
        if published.exists() {
            return published;
        }
        let side = exe_dir.join(exe_name("csr2-optimize"));
        if side.exists() {
            side
        } else {
            workdir
                .join("engine")
                .join("target")
                .join("release")
                .join(exe_name("csr2-optimize"))
        }
    });
    if !optimizer.exists() {
        return Err(format!(
            "optimizer not found at {} (build it or use --optimizer)",
            optimizer.display()
        ));
    }
    make_executable(&optimizer);
    std::fs::create_dir_all(&root)
        .map_err(|e| format!("cannot create the data folder {}: {e}", root.display()))?;
    Ok((root, workdir, optimizer))
}

/// Linux/macOS: a binary copied from Windows or unpacked from a zip has no execute bit, and the
/// launcher could not start it ("Permission denied").  Give the optimizer the execute bit
/// wherever it has the read bit (as `chmod +x`); if that is not allowed, the start error says what
/// to run.
#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path) {
        let mode = meta.permissions().mode();
        if mode & 0o111 == 0 {
            let _ = std::fs::set_permissions(
                path,
                std::fs::Permissions::from_mode(mode | ((mode & 0o444) >> 2)),
            );
        }
    }
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) {}

/// "cannot start optimizer" message, with the fix for a missing execute bit.
fn start_error(e: &std::io::Error) -> String {
    let path = app().paths.optimizer.display().to_string();
    if e.kind() == std::io::ErrorKind::PermissionDenied && cfg!(unix) {
        format!(
            "cannot start optimizer {path}: {e} (it is not executable: run chmod +x \"{path}\")"
        )
    } else {
        format!("cannot start optimizer {path}: {e}")
    }
}

// ------------------------------------------------------------------------------------------------
// Jobs

#[derive(Clone, Copy, PartialEq)]
enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

impl JobState {
    fn name(self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Running => "running",
            JobState::Done => "done",
            JobState::Failed => "error",
            JobState::Cancelled => "cancelled",
        }
    }
    fn active(self) -> bool {
        matches!(self, JobState::Queued | JobState::Running)
    }
}

struct Job {
    id: u64,
    request: Value,
    threads: Option<usize>,
    no_cache: bool,
    report: bool,
    source: String,
    state: JobState,
    events: Vec<Value>,
    dropped: usize,
    best: Option<Value>,
    result: Option<Value>,
    error: Option<String>,
    created_unix: u64,
    started: Option<Instant>,
    wall: Option<f64>,
    child: Option<Child>,
    /// created by `finish`: asks the optimizer for its best result so far
    finish_file: Option<PathBuf>,
    stdout: Arc<Mutex<String>>,
    stderr_tail: Vec<String>,
}

#[derive(Default)]
struct Jobs {
    next: u64,
    map: BTreeMap<u64, Job>,
    queue: VecDeque<u64>,
    running: Option<u64>,
}

// ------------------------------------------------------------------------------------------------
// Network state

struct Listener {
    alive: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

struct Net {
    running: bool,
    scope: Scope,
    port: u16,
    /// Scope/port being moved to during a grace period (pages are told to go there).
    pending: Option<(Scope, u16)>,
    listeners: Vec<Listener>,
    /// Listeners of earlier ports kept open for the grace period after a port change, by port.
    /// Moving back to one of these ports closes them at once instead of failing to bind.
    retiring: Vec<(u16, Arc<Mutex<Vec<Listener>>>)>,
    lan_ip: Option<IpAddr>,
}

struct App {
    paths: Paths,
    settings: Mutex<Settings>,
    net: Mutex<Net>,
    /// Incremented on every scope / port / run-state change; pages redirect when it changes.
    epoch: AtomicU64,
    jobs: Mutex<Jobs>,
    cars: Mutex<Option<Value>>,
    console: bool,
    /// Game-data refresh: running flag, progress lines, last report; jobs wait while it runs.
    refresh: Mutex<Refresh>,
    data_epoch: AtomicU64,
    /// Incremented when history entries are dropped; pages reload the history list.
    history_epoch: AtomicU64,
    /// The update check (`updates`).
    update: Mutex<UpdateState>,
}

#[derive(Default)]
struct UpdateState {
    checking: bool,
    checked: bool,
    latest: Option<updates::Release>,
    error: Option<String>,
    /// self_update: downloading, the version downloaded and ready to install, why the download
    /// failed (the download link is offered instead), installing (waits for running jobs)
    downloading: bool,
    ready: Option<String>,
    stage_error: Option<String>,
    installing: bool,
}

/// What the launcher says about updates (launcher window, web UI).
struct UpdateView {
    text: String,
    /// the download page of a newer version that could not be downloaded by itself
    download: Option<String>,
    /// a downloaded version waits to be installed
    ready: bool,
}

/// Log lines of the start before the log exists (an update installed or not).
static STARTUP_NOTES: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[derive(Default)]
struct Refresh {
    running: bool,
    progress: Vec<String>,
    last: Option<Value>,
    started: Option<u64>,
}

static APP: OnceLock<App> = OnceLock::new();

fn app() -> &'static App {
    APP.get().expect("app initialised")
}

/// Launcher log (2026-10-08): every `say` line, for the window.
static LOG: Mutex<(u64, VecDeque<String>)> = Mutex::new((0, VecDeque::new()));
/// The launcher runs as a window (Windows, or Linux with GTK 3 and a display; not `--console` /
/// `--headless`).
static GUI: AtomicBool = AtomicBool::new(false);
/// The first-time setup is waiting for a Player ID (2026-12-18): entering one lets it go on, so
/// `set_player_id` does not start a second update beside it.
static AWAITING_PLAYER_ID: AtomicBool = AtomicBool::new(false);
/// A Player ID check is running (the window's Apply starts at most one).
static CHECKING_PLAYER_ID: AtomicBool = AtomicBool::new(false);

/// Set the CSR2 Player ID (ZID) from the launcher window, the console or the command line
/// (2026-12-18).  A new ID is kept only after the game metadata has been downloaded with it once
/// (`verify_player_id`; this blocks for that download).  `Ok(true)`: it changed and was saved; a
/// new ID also starts a game-data update, unless the first-time setup is waiting for it.  The ID
/// itself is never written to the log, and neither the web UI nor the API shows it (screen
/// recordings).
fn set_player_id(text: &str, source: &str) -> Result<bool, String> {
    let id = csr2_core::game_assets::normalize_player_id(text)?;
    let (unchanged, cfg) = {
        let s = app().settings.lock().unwrap();
        (s.assets.player_id == id, s.assets.clone())
    };
    if unchanged {
        return Ok(false);
    }
    if !id.is_empty() {
        say("checking the Player ID: downloading the game metadata once…");
        let release = csr2_core::game_assets::verify_player_id(&data_dirs(), &cfg, &id)
            .map_err(|e| format!("not saved: {e}"))?;
        say(&format!(
            "Player ID checked (game metadata {release} downloaded)"
        ));
    }
    app().settings.lock().unwrap().assets.player_id = id.clone();
    save_settings();
    if id.is_empty() {
        say(&format!(
            "Player ID removed ({source}): game data updates skip the metadata"
        ));
    } else {
        say(&format!("Player ID saved ({source})"));
        if !AWAITING_PLAYER_ID.load(Ordering::Relaxed) {
            start_refresh(false, source);
        }
    }
    Ok(true)
}

fn player_id_set() -> bool {
    !app().settings.lock().unwrap().assets.player_id.is_empty()
}

/// First-time setup without a Player ID: the window waits for one, the console asks for it, a
/// headless start cannot go on (`--player-id`).
fn wait_for_player_id() -> Result<(), String> {
    const WHY: &str = "The first-time setup downloads the game metadata, and the game's metadata service needs your CSR2 Player ID (ZID, in the game's settings). Motion CSR downloads the metadata once to check it and keeps it in motion_csr.json on this computer.";
    if gui_mode() {
        say(&format!(
            "{WHY} Enter it under Player ID (ZID) in this window and press Apply."
        ));
        AWAITING_PLAYER_ID.store(true, Ordering::Relaxed);
        while !player_id_set() {
            std::thread::sleep(Duration::from_millis(300));
        }
        AWAITING_PLAYER_ID.store(false, Ordering::Relaxed);
        return Ok(());
    }
    if app().console {
        println!("{WHY}");
        loop {
            print!("CSR2 Player ID (ZID), or Enter to quit: ");
            let _ = std::io::stdout().flush();
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                return Err(
                    "No Player ID entered: the game data cannot be set up without it.".into(),
                );
            }
            AWAITING_PLAYER_ID.store(true, Ordering::Relaxed);
            let r = set_player_id(&line, "console");
            AWAITING_PLAYER_ID.store(false, Ordering::Relaxed);
            match r {
                Ok(_) if player_id_set() => return Ok(()),
                Ok(_) => {}
                Err(e) => println!("Player ID {e}"),
            }
        }
    }
    Err(format!(
        "{WHY} Start Motion CSR once with --player-id YOUR_ID."
    ))
}

fn gui_mode() -> bool {
    GUI.load(Ordering::Relaxed)
}

fn say(msg: &str) {
    let line = format!("[{}] {msg}", clock());
    {
        let mut log = LOG.lock().unwrap();
        log.0 += 1;
        log.1.push_back(line.clone());
        while log.1.len() > 2000 {
            log.1.pop_front();
        }
    }
    if gui_mode() {
        // (Linux: started from a terminal, the log also goes there)
        if cfg!(target_os = "linux") && std::io::IsTerminal::is_terminal(&std::io::stdout()) {
            println!("{line}");
        }
        return;
    }
    if app_ready() && app().console {
        print!("{line}\r\n");
    } else {
        println!("{line}");
    }
    let _ = std::io::stdout().flush();
}

/// Log lines after sequence number `since`, and the newest number.
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
fn log_since(since: u64) -> (Vec<String>, u64) {
    let log = LOG.lock().unwrap();
    let first = log.0 - log.1.len() as u64; // sequence number before the oldest kept line
    let skip = since.saturating_sub(first) as usize;
    (log.1.iter().skip(skip).cloned().collect(), log.0)
}

/// A fatal error: in the window mode as a message box, else on stderr.
fn fatal(msg: &str) {
    #[cfg(any(windows, target_os = "linux"))]
    if gui_mode() {
        gui::error_box(msg);
        return;
    }
    eprintln!("error: {msg}");
}

fn app_ready() -> bool {
    APP.get().is_some()
}

/// Local wall-clock time HH:MM:SS for the launcher log.
fn clock() -> String {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct SystemTime16 {
            year: u16,
            month: u16,
            dow: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            ms: u16,
        }
        unsafe extern "system" {
            fn GetLocalTime(t: *mut SystemTime16);
        }
        let mut t = SystemTime16::default();
        // SAFETY: kernel32 call with a valid out pointer.
        unsafe { GetLocalTime(&mut t) };
        format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second)
    }
    #[cfg(unix)]
    {
        #[repr(C)]
        struct Tm {
            sec: i32,
            min: i32,
            hour: i32,
            mday: i32,
            mon: i32,
            year: i32,
            wday: i32,
            yday: i32,
            isdst: i32,
            gmtoff: i64,
            zone: *const u8,
        }
        unsafe extern "C" {
            fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
        }
        let now = now_unix() as i64;
        // SAFETY: libc call with valid pointers; Tm matches the glibc / macOS 64-bit layout.
        let mut tm: Tm = unsafe { std::mem::zeroed() };
        if unsafe { localtime_r(&now, &mut tm) }.is_null() {
            return String::new();
        }
        format!("{:02}:{:02}:{:02}", tm.hour, tm.min, tm.sec)
    }
    #[cfg(not(any(windows, unix)))]
    {
        String::new()
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn detect_lan_ip() -> Option<IpAddr> {
    // No packet is sent: connecting a UDP socket only selects the outgoing interface.
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9")
        .or_else(|_| s.connect("8.8.8.8:80"))
        .ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

fn url_for(scope: Scope, port: u16, lan: Option<IpAddr>) -> String {
    match scope {
        Scope::Local => format!("http://127.0.0.1:{port}/"),
        Scope::Private => match lan {
            Some(ip) => format!("http://{ip}:{port}/"),
            None => format!("http://localhost:{port}/"),
        },
    }
}

fn save_settings() {
    let a = app();
    let s = a.settings.lock().unwrap();
    if let Err(e) = write_settings(&s) {
        say(&format!("could not save settings: {e}"));
    }
}

fn write_settings(s: &Settings) -> Result<(), String> {
    let path = app().paths.settings();
    let temp = path.with_extension("json.tmp");
    std::fs::write(
        &temp,
        serde_json::to_string_pretty(&s.to_json()).map_err(|e| e.to_string())? + "\n",
    )
    .and_then(|_| std::fs::rename(&temp, &path))
    .map_err(|e| e.to_string())
}

fn ensure_network_firewall(scope: Scope, port: u16) {
    if scope != Scope::Private || !csr2_core::firewall::needed() {
        return;
    }
    // Do not hold settings/net locks during the user-controlled privilege prompt.
    // Serialize attempts so repeated browser clicks cannot create multiple rules.
    let _guard = FIREWALL_SETUP.lock().unwrap();
    let mut added = app().settings.lock().unwrap().firewall_rule_added;
    let result = csr2_core::firewall::setup_once(
        true,
        &mut added,
        port,
        csr2_core::firewall::exists,
        |port| {
            say(&format!(
                "requesting one-time LAN firewall access for TCP port {port}…"
            ));
            csr2_core::firewall::create(port)
        },
    );
    use csr2_core::firewall::Setup;
    match result {
        Ok(done @ (Setup::Found | Setup::Created)) => {
            let mut settings = app().settings.lock().unwrap();
            settings.firewall_rule_added = true;
            let saved = write_settings(&settings);
            drop(settings);
            match saved {
                Ok(()) => {
                    *FIREWALL_ERROR.lock().unwrap() = None;
                    say(csr2_core::firewall::describe(done));
                }
                Err(e) => {
                    let error = format!(
                        "Firewall rule in place, but its success flag could not be saved: {e}"
                    );
                    say(&error);
                    *FIREWALL_ERROR.lock().unwrap() = Some(error);
                }
            }
        }
        Ok(Setup::Skipped) => {}
        Err(error) => {
            say(&format!("firewall: {error}"));
            *FIREWALL_ERROR.lock().unwrap() = Some(error);
        }
    }
}

fn bind(scope: Scope, port: u16) -> Result<TcpListener, String> {
    let addr = SocketAddr::new(scope.ip(), port);
    let mut last = String::new();
    // the previous listener on this port may still be closing
    for _ in 0..40 {
        match TcpListener::bind(addr) {
            Ok(l) => return Ok(l),
            Err(e) => last = e.to_string(),
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(format!("cannot listen on {addr}: {last}"))
}

fn spawn_listener(l: TcpListener) -> Listener {
    let alive = Arc::new(AtomicBool::new(true));
    let flag = alive.clone();
    let handle = std::thread::spawn(move || {
        let _ = l.set_nonblocking(true);
        while flag.load(Ordering::Relaxed) {
            match l.accept() {
                Ok((s, _)) => {
                    let _ = s.set_nonblocking(false);
                    std::thread::spawn(move || handle(s));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    });
    Listener {
        alive,
        handle: Some(handle),
    }
}

fn close_listeners(list: Vec<Listener>) {
    for l in &list {
        l.alive.store(false, Ordering::Relaxed);
    }
    for mut l in list {
        if let Some(h) = l.handle.take() {
            let _ = h.join();
        }
    }
}

fn start_server() -> Result<String, String> {
    let a = app();
    let mut net = a.net.lock().unwrap();
    if net.running {
        return Ok(url_for(net.scope, net.port, net.lan_ip));
    }
    let (scope, port) = {
        let s = a.settings.lock().unwrap();
        (s.scope, s.port)
    };
    net.lan_ip = detect_lan_ip();
    let l = bind(scope, port)?;
    net.listeners.push(spawn_listener(l));
    net.running = true;
    net.scope = scope;
    net.port = port;
    net.pending = None;
    a.epoch.fetch_add(1, Ordering::Relaxed);
    let url = url_for(scope, port, net.lan_ip);
    drop(net);
    ensure_network_firewall(scope, port);
    say(&format!("server running · {} · {url}", scope_text(scope)));
    Ok(url)
}

fn stop_server() {
    let a = app();
    let list = {
        let mut net = a.net.lock().unwrap();
        if !net.running {
            return;
        }
        net.running = false;
        net.pending = None;
        a.epoch.fetch_add(1, Ordering::Relaxed);
        let mut list = std::mem::take(&mut net.listeners);
        for (_, b) in std::mem::take(&mut net.retiring) {
            list.append(&mut b.lock().unwrap());
        }
        list
    };
    close_listeners(list);
    say("server stopped");
}

fn scope_text(s: Scope) -> &'static str {
    match s {
        Scope::Local => "LOCAL (this computer only)",
        Scope::Private => "NETWORK (devices on your network)",
    }
}

/// Move the server to a new scope and/or port.  Pages are told the new URL first; listeners that
/// cannot coexist with the new one are closed after a grace period so pages can follow.
///
/// The new scope/port is saved at once (the launcher shows it while the move runs).  When the move
/// fails (the port is taken by another program, say) the settings go back to where the server
/// still runs, so the window, the settings file and the server agree (2026-11-05: a failed move
/// used to leave the new port in the settings while the server kept the old one).
fn change_server(scope: Scope, port: u16) -> Result<(), String> {
    let r = move_server(scope, port);
    let Err(e) = r else {
        return Ok(());
    };
    let a = app();
    let actual = {
        let n = a.net.lock().unwrap();
        n.running.then(|| n.pending.unwrap_or((n.scope, n.port)))
    };
    let Some((sc, p)) = actual else {
        return Err(e);
    };
    {
        let mut s = a.settings.lock().unwrap();
        s.scope = sc;
        s.port = p;
    }
    save_settings();
    Err(format!(
        "{e}; the server stays {} on port {p}",
        scope_text(sc)
    ))
}

fn move_server(scope: Scope, port: u16) -> Result<(), String> {
    let a = app();
    ensure_network_firewall(scope, port);
    {
        let mut s = a.settings.lock().unwrap();
        s.scope = scope;
        s.port = port;
    }
    save_settings();
    let mut net = a.net.lock().unwrap();
    if !net.running {
        drop(net);
        say(&format!(
            "settings: {} · port {port} (server stopped)",
            scope_text(scope)
        ));
        return Ok(());
    }
    if net.scope == scope && net.port == port && net.pending.is_none() {
        return Ok(());
    }
    net.lan_ip = detect_lan_ip();
    if port != net.port {
        // back to a port that is still in its grace period: close it now, then bind
        let mut back = Vec::new();
        net.retiring.retain(|(p, b)| {
            if *p == port {
                back.push(b.clone());
                false
            } else {
                true
            }
        });
        for b in back {
            close_listeners(std::mem::take(&mut *b.lock().unwrap()));
        }
        // a new port can listen right away; the old one stays for the grace period
        let l = bind(scope, port)?;
        let old = Arc::new(Mutex::new(std::mem::take(&mut net.listeners)));
        let old_port = net.port;
        net.retiring.push((old_port, old.clone()));
        net.listeners.push(spawn_listener(l));
        net.scope = scope;
        net.port = port;
        net.pending = None;
        a.epoch.fetch_add(1, Ordering::Relaxed);
        let url = url_for(scope, port, net.lan_ip);
        drop(net);
        say(&format!("moved to {} · {url}", scope_text(scope)));
        std::thread::spawn(move || {
            std::thread::sleep(GRACE);
            close_listeners(std::mem::take(&mut *old.lock().unwrap()));
            app()
                .net
                .lock()
                .unwrap()
                .retiring
                .retain(|(_, b)| !Arc::ptr_eq(b, &old));
        });
        return Ok(());
    }
    if scope == Scope::Private {
        // local -> private on the same port: rebind at once (127.0.0.1 keeps working)
        let old = std::mem::take(&mut net.listeners);
        drop(net);
        close_listeners(old);
        let l = bind(scope, port);
        let mut net = a.net.lock().unwrap();
        match l {
            Ok(l) => {
                net.listeners.push(spawn_listener(l));
                net.scope = scope;
                net.pending = None;
                a.epoch.fetch_add(1, Ordering::Relaxed);
                let url = url_for(scope, port, net.lan_ip);
                drop(net);
                say(&format!("now {} · {url}", scope_text(scope)));
                Ok(())
            }
            Err(e) => {
                // fall back to the old scope
                match bind(net.scope, port) {
                    Ok(l) => net.listeners.push(spawn_listener(l)),
                    Err(_) => {
                        net.running = false;
                        net.pending = None;
                        a.epoch.fetch_add(1, Ordering::Relaxed);
                    }
                }
                Err(e)
            }
        }
    } else {
        // private -> local on the same port: announce, wait, then rebind on 127.0.0.1
        net.pending = Some((scope, port));
        a.epoch.fetch_add(1, Ordering::Relaxed);
        drop(net);
        say("switching to LOCAL in a few seconds (network clients are being disconnected)");
        std::thread::spawn(move || {
            std::thread::sleep(GRACE);
            let a = app();
            let old = {
                let mut net = a.net.lock().unwrap();
                if net.pending != Some((scope, port)) || !net.running {
                    return;
                }
                std::mem::take(&mut net.listeners)
            };
            close_listeners(old);
            let l = bind(scope, port);
            let mut net = a.net.lock().unwrap();
            net.pending = None;
            match l {
                Ok(l) => {
                    net.listeners.push(spawn_listener(l));
                    net.scope = scope;
                    a.epoch.fetch_add(1, Ordering::Relaxed);
                    let url = url_for(scope, port, net.lan_ip);
                    drop(net);
                    say(&format!("now {} · {url}", scope_text(scope)));
                }
                Err(e) => {
                    net.running = false;
                    drop(net);
                    say(&format!("error: {e}; server stopped"));
                }
            }
        });
        Ok(())
    }
}

fn current_url() -> Option<String> {
    let net = app().net.lock().unwrap();
    net.running
        .then(|| url_for(net.scope, net.port, net.lan_ip))
}

// ------------------------------------------------------------------------------------------------
// Optimizer child processes

fn optimizer_cmd() -> Command {
    let p = &app().paths;
    let mut cmd = Command::new(&p.optimizer);
    let dirs = data_dirs();
    cmd.arg("--out")
        .arg(&dirs.out)
        .arg("--meta")
        .arg(&dirs.meta);
    cmd.args(&p.passthrough).current_dir(&p.workdir);
    // the shared online cache (environment: the token stays out of the command line)
    let online = app().settings.lock().unwrap().online.clone();
    for k in [
        "CSR2_ONLINE_CACHE",
        "CSR2_ONLINE_UPLOAD",
        "CSR2_ONLINE_TOKEN",
    ] {
        cmd.env_remove(k);
    }
    if let Some(url) = online.relay() {
        cmd.env("CSR2_ONLINE_CACHE", url);
        cmd.env("CSR2_ONLINE_UPLOAD", if online.upload { "1" } else { "0" });
        if !online.admin_token.is_empty() {
            cmd.env("CSR2_ONLINE_TOKEN", &online.admin_token);
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

#[cfg(windows)]
mod winjob {
    //! Kill-on-close job object: optimizer children die with the launcher (window closed, crash).
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;

    #[repr(C)]
    struct BasicLimit {
        per_process_user_time: i64,
        per_job_user_time: i64,
        limit_flags: u32,
        min_ws: usize,
        max_ws: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }
    #[repr(C)]
    struct ExtLimit {
        basic: BasicLimit,
        io: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }
    unsafe extern "system" {
        fn CreateJobObjectW(attr: *mut c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(
            job: *mut c_void,
            class: i32,
            info: *mut c_void,
            len: u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: *mut c_void, process: *mut c_void) -> i32;
    }
    static JOB: OnceLock<usize> = OnceLock::new();

    pub fn assign(child: &std::process::Child) {
        let job = *JOB.get_or_init(|| {
            // SAFETY: plain kernel32 calls; the struct is the documented x64/x86 layout, zero-initialised.
            unsafe {
                let h = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
                if h.is_null() {
                    return 0;
                }
                let mut info: ExtLimit = std::mem::zeroed();
                info.basic.limit_flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                SetInformationJobObject(
                    h,
                    9,
                    &mut info as *mut ExtLimit as *mut c_void,
                    std::mem::size_of::<ExtLimit>() as u32,
                );
                h as usize
            }
        });
        if job != 0 {
            // SAFETY: valid job and process handles.
            unsafe {
                AssignProcessToJobObject(job as *mut c_void, child.as_raw_handle() as *mut c_void);
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Game data (assets) refresh

fn data_dirs() -> csr2_core::game_assets::DataDirs {
    let p = &app().paths;
    let mut d = csr2_core::game_assets::DataDirs::resolve(&p.workdir);
    let mut it = p.passthrough.iter();
    while let Some(k) = it.next() {
        match (k.as_str(), it.next()) {
            ("--out", Some(v)) => d.out = p.workdir.join(v),
            ("--meta", Some(v)) => d.meta = p.workdir.join(v),
            _ => {}
        }
    }
    d
}

/// Run one update now (blocking).  Progress goes to the launcher log and the refresh state.
fn run_update(force: bool) -> Value {
    let a = app();
    let cfg = a.settings.lock().unwrap().assets.clone();
    let dirs = data_dirs();
    let rep = csr2_core::game_assets::update(&dirs, &cfg, force, &|line| {
        say(&format!("game data: {line}"));
        if let Some(a) = APP.get() {
            a.refresh.lock().unwrap().progress.push(line.to_string());
        }
    });
    for e in &rep.errors {
        say(&format!("game data: warning: {e}"));
    }
    let summary = if rep.data_changed {
        format!(
            "game data updated ({} metadata files, {} new / {} changed / {} removed cars)",
            rep.metadata_updated.len(),
            rep.cars_added.len(),
            rep.cars_changed,
            rep.cars_removed.len()
        )
    } else if rep.errors.is_empty() {
        "game data is up to date".to_string()
    } else {
        "game data not updated (see warnings)".to_string()
    };
    say(&summary);
    let mut v = rep.to_json();
    v["summary"] = json!(summary);
    // new data: drop the cached car list; pages reload it when data_epoch changes
    // (2026-12-24) only when something a page shows changed: the check at start-up runs while the
    // page is already open
    if rep.data_changed || rep.list_changed || !rep.bundles_updated.is_empty() {
        *a.cars.lock().unwrap() = None;
        a.data_epoch.fetch_add(1, Ordering::Relaxed);
    }
    v
}

/// Start a refresh in the background: waits for the running job to finish, holds the queue.
fn start_refresh(force: bool, source: &str) {
    let a = app();
    {
        let mut r = a.refresh.lock().unwrap();
        if r.running {
            say("game data refresh already running");
            return;
        }
        r.running = true;
        r.progress = vec![format!("requested from {source}")];
        r.started = Some(now_unix());
    }
    std::thread::spawn(move || {
        let a = app();
        loop {
            if a.jobs.lock().unwrap().running.is_none() {
                break;
            }
            {
                let mut r = a.refresh.lock().unwrap();
                if r.progress.last().map(String::as_str)
                    != Some("waiting for the running job to finish")
                {
                    r.progress
                        .push("waiting for the running job to finish".into());
                }
            }
            std::thread::sleep(Duration::from_millis(300));
        }
        let rep = run_update(force);
        history_validate();
        {
            let mut r = a.refresh.lock().unwrap();
            r.running = false;
            r.last = Some(rep);
        }
        schedule();
    });
}

fn assets_json() -> Value {
    let a = app();
    let r = a.refresh.lock().unwrap();
    json!({
        "running": r.running, "progress": r.progress, "last": r.last, "started": r.started,
        "data_epoch": a.data_epoch.load(Ordering::Relaxed),
        "state": csr2_core::game_assets::status(&data_dirs()),
    })
}

fn run_query(args: &[&str]) -> Result<Value, String> {
    let out = optimizer_cmd()
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| start_error(&e))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err
            .lines()
            .last()
            .unwrap_or("optimizer failed")
            .trim_start_matches("error: ")
            .to_string());
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("bad optimizer output: {e}"))
}

fn schedule() {
    let a = app();
    if a.refresh.lock().unwrap().running {
        return; // jobs wait while the game data is being replaced
    }
    let mut jobs = a.jobs.lock().unwrap();
    if jobs.running.is_some() {
        return;
    }
    while let Some(id) = jobs.queue.pop_front() {
        let Some(job) = jobs.map.get_mut(&id) else {
            continue;
        };
        if job.state != JobState::Queued {
            continue;
        }
        let mut cmd = optimizer_cmd();
        cmd.arg("--progress-json");
        if job.report {
            cmd.arg("--report");
        }
        let threads = job.threads.or(a.settings.lock().unwrap().threads);
        if let Some(t) = threads {
            cmd.arg("--threads").arg(t.to_string());
        }
        if job.no_cache {
            cmd.arg("--no-cache");
        }
        let finish_file = std::env::temp_dir().join(format!(
            "motion_csr_finish_{}_{}",
            std::process::id(),
            job.id
        ));
        let _ = std::fs::remove_file(&finish_file);
        cmd.arg("--finish-file").arg(&finish_file);
        job.finish_file = Some(finish_file);
        cmd.arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        match cmd.spawn() {
            Err(e) => {
                job.state = JobState::Failed;
                job.error = Some(start_error(&e));
                continue;
            }
            Ok(mut child) => {
                #[cfg(windows)]
                winjob::assign(&child);
                let text = job.request.to_string();
                if let Some(mut stdin) = child.stdin.take() {
                    std::thread::spawn(move || {
                        let _ = stdin.write_all(text.as_bytes());
                    });
                }
                let stdout = child.stdout.take().unwrap();
                let stderr = child.stderr.take().unwrap();
                let buf = job.stdout.clone();
                std::thread::spawn(move || {
                    let mut s = String::new();
                    let _ = BufReader::new(stdout).read_to_string(&mut s);
                    *buf.lock().unwrap() = s;
                });
                std::thread::spawn(move || {
                    for line in BufReader::new(stderr).lines() {
                        let Ok(line) = line else { break };
                        let mut jobs = app().jobs.lock().unwrap();
                        let Some(job) = jobs.map.get_mut(&id) else {
                            break;
                        };
                        match serde_json::from_str::<Value>(&line) {
                            Ok(ev) if ev.get("event").is_some() => {
                                if ev["event"] == "update" {
                                    job.best = Some(ev.clone());
                                }
                                job.events.push(ev);
                                if job.events.len() > MAX_EVENTS {
                                    job.events.remove(0);
                                    job.dropped += 1;
                                }
                            }
                            _ => {
                                job.stderr_tail.push(line);
                                if job.stderr_tail.len() > 20 {
                                    job.stderr_tail.remove(0);
                                }
                            }
                        }
                    }
                });
                let car = job
                    .request
                    .get("car")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string();
                let goal = job
                    .request
                    .get("goal")
                    .and_then(Value::as_str)
                    .unwrap_or("?")
                    .to_string();
                let src = job.source.clone();
                job.child = Some(child);
                job.state = JobState::Running;
                job.started = Some(Instant::now());
                jobs.running = Some(id);
                drop(jobs);
                say(&format!("job {id} started: {car} · {goal} ({src})"));
                std::thread::spawn(move || wait_job(id));
                return;
            }
        }
    }
}

fn wait_job(id: u64) {
    let a = app();
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let mut jobs = a.jobs.lock().unwrap();
        let Some(job) = jobs.map.get_mut(&id) else {
            break;
        };
        let status = match job.child.as_mut().map(|c| c.try_wait()) {
            Some(Ok(Some(st))) => st,
            Some(Ok(None)) => continue,
            _ => break,
        };
        job.child = None;
        if let Some(f) = job.finish_file.take() {
            let _ = std::fs::remove_file(f);
        }
        job.wall = job.started.map(|t| t.elapsed().as_secs_f64());
        drop(jobs);
        std::thread::sleep(Duration::from_millis(200)); // let the reader threads drain
        let mut jobs = a.jobs.lock().unwrap();
        let Some(job) = jobs.map.get_mut(&id) else {
            break;
        };
        if job.state != JobState::Cancelled {
            if status.success() {
                let text = job.stdout.lock().unwrap().clone();
                match serde_json::from_str::<Value>(&text) {
                    Ok(v) => {
                        job.result = Some(v);
                        job.state = JobState::Done;
                    }
                    Err(e) => {
                        job.state = JobState::Failed;
                        job.error = Some(format!("bad optimizer output: {e}"));
                    }
                }
            } else {
                job.state = JobState::Failed;
                let msg = job
                    .stderr_tail
                    .iter()
                    .rev()
                    .find(|l| l.starts_with("error:"))
                    .cloned()
                    .or_else(|| job.stderr_tail.last().cloned())
                    .unwrap_or_else(|| format!("optimizer exited with {status}"));
                job.error = Some(msg.trim_start_matches("error: ").to_string());
            }
        }
        let line = match job.state {
            JobState::Done => format!(
                "job {id} done: {} in {:.1} s",
                job.result
                    .as_ref()
                    .and_then(|r| r.get("display"))
                    .map(|v| v.to_string())
                    .unwrap_or_default(),
                job.wall.unwrap_or(0.0)
            ),
            JobState::Cancelled => format!("job {id} cancelled"),
            _ => format!("job {id} failed: {}", job.error.clone().unwrap_or_default()),
        };
        let cache_backed = !job.no_cache
            && job
                .result
                .as_ref()
                .and_then(|r| r.get("finished_early"))
                .and_then(Value::as_bool)
                != Some(true);
        let record = (job.state == JobState::Done && cache_backed).then(|| history_record(job));
        drop(jobs);
        if let Some(r) = record {
            history_save(id, &r);
        }
        say(&line);
        break;
    }
    {
        let mut jobs = a.jobs.lock().unwrap();
        if jobs.running == Some(id) {
            jobs.running = None;
        }
        while jobs.map.len() > MAX_JOBS {
            let old = jobs
                .map
                .iter()
                .find(|(_, j)| !j.state.active())
                .map(|(k, _)| *k);
            match old {
                Some(k) => {
                    jobs.map.remove(&k);
                    history_remove(k);
                }
                None => break,
            }
        }
    }
    schedule();
}

fn submit(
    request: Value,
    threads: Option<usize>,
    no_cache: bool,
    report: bool,
    source: &str,
) -> u64 {
    let id = {
        let mut jobs = app().jobs.lock().unwrap();
        jobs.next += 1;
        let id = jobs.next;
        jobs.map.insert(
            id,
            Job {
                id,
                request,
                threads,
                no_cache,
                report,
                source: source.to_string(),
                state: JobState::Queued,
                events: Vec::new(),
                dropped: 0,
                best: None,
                result: None,
                error: None,
                created_unix: now_unix(),
                started: None,
                wall: None,
                child: None,
                finish_file: None,
                stdout: Arc::new(Mutex::new(String::new())),
                stderr_tail: Vec::new(),
            },
        );
        jobs.queue.push_back(id);
        id
    };
    schedule();
    id
}

fn cancel(id: u64) -> bool {
    let mut jobs = app().jobs.lock().unwrap();
    let Some(job) = jobs.map.get_mut(&id) else {
        return false;
    };
    if job.state.active() {
        job.state = JobState::Cancelled;
        job.wall = job.started.map(|t| t.elapsed().as_secs_f64());
        if let Some(c) = job.child.as_mut() {
            let _ = c.kill();
        }
    }
    true
}

/// Ask a running job for its best complete result so far (it then ends as a normal `done`).
fn finish_now(id: u64) -> bool {
    let jobs = app().jobs.lock().unwrap();
    let Some(job) = jobs.map.get(&id) else {
        return false;
    };
    if job.state == JobState::Running
        && let Some(f) = &job.finish_file
    {
        let _ = std::fs::write(f, b"finish");
    }
    true
}

fn kill_all() {
    let mut jobs = app().jobs.lock().unwrap();
    for job in jobs.map.values_mut() {
        if let Some(c) = job.child.as_mut() {
            let _ = c.kill();
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Persistent history: completed (`done`) jobs whose result went into the result cache are written
// to `<workdir>/history/<id>.json` and reloaded at start-up.  Failed, cancelled, `Finish now` and
// no-cache runs live in memory only.  An entry is kept only while the optimizer can still answer
// its request from the result cache for the current game data, data selection and engine
// (`history_validate`); everything else is dropped.

fn history_dir() -> PathBuf {
    let p = &app().paths;
    p.state.as_deref().unwrap_or(&p.workdir).join("history")
}

fn history_record(j: &Job) -> Value {
    json!({
        "id": j.id, "request": j.request, "threads": j.threads, "no_cache": j.no_cache,
        "report": j.report, "source": j.source, "created": j.created_unix, "elapsed": j.wall,
        "result": j.result,
    })
}

fn history_save(id: u64, record: &Value) {
    let dir = history_dir();
    let tmp = dir.join(format!("{id}.json.tmp"));
    let res = std::fs::create_dir_all(&dir)
        .and_then(|_| std::fs::write(&tmp, serde_json::to_vec(record).unwrap_or_default()))
        .and_then(|_| std::fs::rename(&tmp, dir.join(format!("{id}.json"))));
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        say(&format!("warning: job {id} not saved to the history: {e}"));
    }
}

fn history_remove(id: u64) {
    let _ = std::fs::remove_file(history_dir().join(format!("{id}.json")));
}

/// A saved history record back as a finished job (None when the file is not a valid record).
fn history_job(v: Value) -> Option<Job> {
    let id = v.get("id")?.as_u64().filter(|&id| id > 0)?;
    let mut result = v.get("result").filter(|r| r.is_object())?.clone();
    let mut request = v.get("request").filter(|r| r.is_object())?.clone();
    // records from before the 30 FPS default (2026-10-30) were optimized at 60 FPS
    for r in [&mut request, &mut result] {
        if let Some(o) = r.as_object_mut() {
            o.entry("fps").or_insert(json!(60));
        }
    }
    Some(Job {
        id,
        request,
        threads: v.get("threads").and_then(Value::as_u64).map(|t| t as usize),
        no_cache: v.get("no_cache").and_then(Value::as_bool).unwrap_or(false),
        report: v.get("report").and_then(Value::as_bool).unwrap_or(true),
        source: v
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        state: JobState::Done,
        events: Vec::new(),
        dropped: 0,
        best: None,
        result: Some(result),
        error: None,
        created_unix: v.get("created").and_then(Value::as_u64).unwrap_or(0),
        started: None,
        wall: v.get("elapsed").and_then(Value::as_f64),
        child: None,
        finish_file: None,
        stdout: Arc::new(Mutex::new(String::new())),
        stderr_tail: Vec::new(),
    })
}

/// Reload the saved history (newest `MAX_JOBS`; older or unreadable records are removed).
fn history_load() {
    let dir = history_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut loaded = BTreeMap::new();
    for e in rd.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().into_owned();
        let job = name
            .strip_suffix(".json")
            .and_then(|stem| stem.parse::<u64>().ok())
            .and_then(|id| {
                let v = serde_json::from_slice::<Value>(&std::fs::read(&path).ok()?).ok()?;
                history_job(v).filter(|j| j.id == id)
            });
        match job {
            Some(j) => {
                loaded.insert(j.id, j);
            }
            None if name.ends_with(".json") || name.ends_with(".json.tmp") => {
                let _ = std::fs::remove_file(&path);
            }
            None => {}
        }
    }
    while loaded.len() > MAX_JOBS {
        if let Some((k, _)) = loaded.pop_first() {
            history_remove(k);
        }
    }
    let n = loaded.len();
    let mut jobs = app().jobs.lock().unwrap();
    jobs.next = jobs
        .next
        .max(loaded.keys().next_back().copied().unwrap_or(0));
    jobs.map.extend(loaded);
    drop(jobs);
    if n > 0 {
        say(&format!("optimizer history: {n} completed run(s) loaded"));
    }
}

/// Drop every finished entry the optimizer can no longer answer from the result cache: the cache
/// key holds the engine, the global game data and the car's own data, so a metadata or asset update
/// that changed the car (or the car's removal, or a cleared cache) makes its entry a miss.  The
/// lookup is `csr2-optimize --cache-only --batch` (exact replay of every hit, nothing computed).
/// A failed check or game data changing meanwhile removes nothing.
fn history_validate() {
    let a = app();
    let epoch = a.data_epoch.load(Ordering::Relaxed);
    let entries: Vec<(u64, String)> = {
        let jobs = a.jobs.lock().unwrap();
        jobs.map
            .values()
            .filter(|j| j.state == JobState::Done)
            .map(|j| (j.id, j.request.to_string()))
            .collect()
    };
    if entries.is_empty() {
        return;
    }
    let mut cmd = optimizer_cmd();
    cmd.args(["--cache-only", "--quiet", "--batch", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            say(&format!("warning: optimizer history not checked: {e}"));
            return;
        }
    };
    #[cfg(windows)]
    winjob::assign(&child);
    let input: String = entries.iter().map(|(_, r)| format!("{r}\n")).collect();
    if let Some(mut stdin) = child.stdin.take() {
        std::thread::spawn(move || {
            let _ = stdin.write_all(input.as_bytes());
        });
    }
    let out = match child.wait_with_output() {
        Ok(o) => o,
        Err(e) => {
            say(&format!("warning: optimizer history not checked: {e}"));
            return;
        }
    };
    let rows: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    // exit code 1 only says that some rows missed; anything else is a failed check
    if rows.len() != entries.len() || !matches!(out.status.code(), Some(0 | 1)) {
        say("warning: optimizer history not checked (the optimizer failed)");
        return;
    }
    if a.data_epoch.load(Ordering::Relaxed) != epoch {
        return; // the data changed during the check; the next check decides
    }
    let stale: Vec<u64> = entries
        .iter()
        .zip(&rows)
        .filter(|(_, row)| row.get("ok").and_then(Value::as_bool) != Some(true))
        .map(|((id, _), _)| *id)
        .collect();
    if stale.is_empty() {
        return;
    }
    {
        let mut jobs = a.jobs.lock().unwrap();
        for id in &stale {
            if jobs.map.get(id).is_some_and(|j| j.state == JobState::Done) {
                jobs.map.remove(id);
            }
            history_remove(*id);
        }
    }
    a.history_epoch.fetch_add(1, Ordering::Relaxed);
    say(&format!(
        "optimizer history: {} entr{} removed (no longer cached for the current game data)",
        stale.len(),
        if stale.len() == 1 { "y" } else { "ies" }
    ));
}

/// A waiting job's place in the queue (0 = next), counting only jobs still waiting (a cancelled
/// job stays in `queue` until the scheduler passes it).  None when the job is not waiting.
fn queue_position(jobs: &Jobs, j: &Job) -> Option<usize> {
    if j.state != JobState::Queued {
        return None;
    }
    let mut ahead = 0;
    for q in &jobs.queue {
        if *q == j.id {
            return Some(ahead);
        }
        if jobs.map.get(q).is_some_and(|o| o.state == JobState::Queued) {
            ahead += 1;
        }
    }
    None
}

/// One row of `GET /api/jobs`; `queue_pos`: the job's place among the jobs still waiting
/// (0 = next), None when it is not waiting.
fn job_summary(j: &Job, queue_pos: Option<usize>) -> Value {
    json!({
        "id": j.id, "state": j.state.name(), "car": j.request.get("car"), "goal": j.request.get("goal"),
        "queue_position": queue_pos,
        "created": j.created_unix, "source": j.source,
        "elapsed": j.wall.or_else(|| j.started.map(|t| t.elapsed().as_secs_f64())),
        "display": j.result.as_ref().and_then(|r| r.get("display")).cloned(),
        "error": j.error,
    })
}

fn job_detail(j: &Job, since: usize, queue_pos: Option<usize>) -> Value {
    let base = j.dropped;
    let start = since.saturating_sub(base).min(j.events.len());
    json!({
        "id": j.id, "state": j.state.name(), "request": j.request,
        "events": &j.events[start..], "next": base + j.events.len(),
        "best": j.best, "result": j.result, "error": j.error,
        "elapsed": j.wall.or_else(|| j.started.map(|t| t.elapsed().as_secs_f64())),
        "queue_position": queue_pos,
    })
}

// ------------------------------------------------------------------------------------------------
// HTTP

struct Req {
    method: String,
    path: String,
    query: String,
    body: Vec<u8>,
    local_client: bool,
}

fn read_req(stream: &mut TcpStream) -> Option<Req> {
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    let peer = stream.peer_addr().ok()?;
    let me = stream.local_addr().ok()?;
    let local_client = peer.ip().is_loopback() || peer.ip() == me.ip();
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next()?.to_string();
    let mut len = 0usize;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).ok()? == 0 {
            break;
        }
        let h = h.trim_end();
        if h.is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            len = v.trim().parse().ok()?;
        }
    }
    if len > 4 << 20 {
        return None;
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).ok()?;
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };
    Some(Req {
        method,
        path,
        query,
        body,
        local_client,
    })
}

fn respond(stream: &mut TcpStream, code: u16, ctype: &str, body: &[u8]) {
    let reason = match code {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn json_resp(stream: &mut TcpStream, code: u16, v: &Value) {
    respond(
        stream,
        code,
        "application/json; charset=utf-8",
        v.to_string().as_bytes(),
    );
}

fn err_resp(stream: &mut TcpStream, code: u16, msg: &str) {
    json_resp(stream, code, &json!({"error": msg}));
}

fn query_param(q: &str, key: &str) -> Option<String> {
    q.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        (k == key).then(|| v.to_string())
    })
}

fn status_json(local_client: bool) -> Value {
    let a = app();
    let net = a.net.lock().unwrap();
    let (scope, port) = net.pending.unwrap_or((net.scope, net.port));
    let lan = net.lan_ip;
    let canonical = match scope {
        Scope::Local if !local_client => None,
        _ => Some(url_for(scope, port, lan)),
    };
    let notice = if net.pending.is_some() && scope == Scope::Local && !local_client {
        Some("Motion CSR switched to local access: it can only be used on the host computer now.")
    } else if net.pending.is_some() {
        Some("Motion CSR is moving to a new address…")
    } else {
        None
    };
    let s = a.settings.lock().unwrap();
    json!({
        "app": APP_NAME, "version": VERSION, "running": net.running, "scope": scope.name(), "port": port,
        "epoch": a.epoch.load(Ordering::Relaxed), "url": canonical, "notice": notice,
        "local_client": local_client, "lan_url": lan.map(|ip| format!("http://{ip}:{port}/")),
        "local_url": format!("http://127.0.0.1:{port}/"),
        "threads": s.threads,
        "firewall_rule_added": s.firewall_rule_added,
        "firewall_error": FIREWALL_ERROR.lock().unwrap().clone(),
        "data_epoch": a.data_epoch.load(Ordering::Relaxed),
        "history_epoch": a.history_epoch.load(Ordering::Relaxed),
        "data_mode": csr2_core::metadata::data_mode(&data_dirs().meta).name(),
        "data_stages": csr2_core::metadata::data_mode(&data_dirs().meta).stages().collect::<Vec<_>>(),
        // the installed stages and the release each stands for (the selection's checkboxes)
        "data_available": csr2_core::metadata::installed_stages(&data_dirs().meta)
            .into_iter()
            .map(|(s, r)| (s.to_string(), json!(r)))
            .collect::<serde_json::Map<String, Value>>(),
        // the same as players name them: an OTA is "6.9.0 OTA1", not 6.9.81
        "data_labels": csr2_core::new_cars::stage_labels(&data_dirs().meta)
            .into_iter()
            .map(|(s, l)| (s.to_string(), json!(l)))
            .collect::<serde_json::Map<String, Value>>(),
        "refreshing": a.refresh.lock().unwrap().running,
        "update": local_client.then(|| {
            let v = update_text_for(s.update_channel);
            json!({"channel": s.update_channel.name(), "current": VERSION, "text": v.text,
                   "download": v.download, "ready": v.ready,
                   "android": cfg!(target_os = "android")})
        }),
        // the online cache switch (host only: the Android app has no launcher window)
        "online": local_client.then(|| {
            json!({"enabled": s.online.enabled, "note": online_note(s.online.enabled)})
        }),
    })
}

/// The theme file on start: written when missing (an existing file is the user's and stays).
fn write_default_theme(path: &Path) {
    if !path.exists() {
        let _ = std::fs::write(path, DEFAULT_THEME);
    }
}

/// The web UI's settings of this device: one JSON object of its preference keys.
fn read_ui_settings() -> Value {
    std::fs::read_to_string(app().paths.ui_settings())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

static UI_SETTINGS_LOCK: Mutex<()> = Mutex::new(());

/// Merges `{key: value}` into the web UI's settings (a null value removes the key).
fn write_ui_settings(set: &serde_json::Map<String, Value>) -> Result<(), String> {
    let _guard = UI_SETTINGS_LOCK.lock().unwrap();
    let mut cur = read_ui_settings();
    let o = cur.as_object_mut().expect("object");
    for (k, v) in set {
        if v.is_null() {
            o.remove(k);
        } else {
            o.insert(k.clone(), v.clone());
        }
    }
    let path = app().paths.ui_settings();
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&cur).unwrap_or_default())
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// The theme file as served: its own text when it is valid JSON (so the presets keep the file's
/// order in the menu), else the default theme with an `error` note.
fn read_theme() -> String {
    let p = app().paths.theme();
    let text = std::fs::read_to_string(&p).unwrap_or_else(|_| DEFAULT_THEME.to_string());
    match serde_json::from_str::<Value>(&text) {
        Ok(v) if v.is_object() => text,
        r => {
            let e = r
                .err()
                .map_or_else(|| "not a JSON object".to_string(), |e| e.to_string());
            let mut v: Value = serde_json::from_str(DEFAULT_THEME).unwrap_or(json!({}));
            if let Some(o) = v.as_object_mut() {
                o.insert(
                    "error".into(),
                    json!(format!("{}: {e} (using the default theme)", p.display())),
                );
            }
            v.to_string()
        }
    }
}

/// Parse a job body: either the optimizer request itself (with optional `threads`, `no_cache`,
/// `report` keys) or {request, threads, no_cache, report}.
fn parse_job_body(v: &Value) -> Result<(Value, Option<usize>, bool, bool), String> {
    let (mut request, opts) = match v.get("request") {
        Some(r) if r.is_object() => (r.clone(), v.clone()),
        _ if v.get("car").is_some() => (v.clone(), v.clone()),
        _ => {
            return Err(
                "body must be an optimizer request {car, goal, ...} or {\"request\": {...}}".into(),
            );
        }
    };
    if let Some(o) = request.as_object_mut() {
        for k in ["threads", "no_cache", "report"] {
            o.remove(k);
        }
    }
    let car = request
        .get("car")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let known = app().cars.lock().unwrap().as_ref().and_then(|c| {
        c["cars"]
            .as_array()
            .map(|a| a.iter().any(|x| x["id"] == car.as_str()))
    });
    if known == Some(false) {
        return Err(format!("unknown car {car:?} (GET /api/cars lists the ids)"));
    }
    let threads = opts
        .get("threads")
        .and_then(Value::as_u64)
        .filter(|&t| t > 0)
        .map(|t| t as usize);
    let no_cache = opts
        .get("no_cache")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let report = opts.get("report").and_then(Value::as_bool).unwrap_or(true);
    Ok((request, threads, no_cache, report))
}

fn handle(mut stream: TcpStream) {
    let Some(req) = read_req(&mut stream) else {
        return;
    };
    let a = app();
    if req.method == "OPTIONS" {
        return respond(&mut stream, 204, "text/plain", b"");
    }
    // while moving to local scope, network clients may only ask for the status
    let leaving = {
        let net = a.net.lock().unwrap();
        matches!(net.pending, Some((Scope::Local, _)))
    };
    if leaving && !req.local_client && req.path != "/api/status" && req.path != "/" {
        return err_resp(&mut stream, 503, "Motion CSR switched to local access");
    }
    let body_json =
        || serde_json::from_slice::<Value>(&req.body).map_err(|e| format!("invalid JSON: {e}"));
    let src = if req.local_client {
        "this computer"
    } else {
        "network"
    };
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => respond(
            &mut stream,
            200,
            "text/html; charset=utf-8",
            INDEX_HTML.as_bytes(),
        ),
        ("GET", path) if path.starts_with("/docs/") && path.ends_with(".md") => {
            let name = &path["/docs/".len()..path.len() - ".md".len()];
            match DOC_PAGES.iter().find(|(n, _)| *n == name) {
                Some((_, md)) => respond(
                    &mut stream,
                    200,
                    "text/markdown; charset=utf-8",
                    md.as_bytes(),
                ),
                None => err_resp(&mut stream, 404, "not found"),
            }
        }
        // an unknown page name shows the usage guide
        ("GET", path)
            if path == "/docs"
                || path.starts_with("/docs/")
                || path == "/api/docs"
                || path == "/api" =>
        {
            respond(
                &mut stream,
                200,
                "text/html; charset=utf-8",
                DOCS_HTML.as_bytes(),
            )
        }
        ("GET", "/api/docs.md") => respond(
            &mut stream,
            200,
            "text/markdown; charset=utf-8",
            API_MD.as_bytes(),
        ),
        ("GET", "/api/status") => json_resp(&mut stream, 200, &status_json(req.local_client)),
        ("GET", "/api/theme") => respond(
            &mut stream,
            200,
            "application/json; charset=utf-8",
            read_theme().as_bytes(),
        ),
        ("GET", "/favicon.ico") | ("GET", "/favicon.svg") => {
            respond(&mut stream, 200, "image/svg+xml", FAVICON.as_bytes())
        }
        ("GET", path) if path.starts_with("/stars/") || path.starts_with("/fusion/") => {
            match WEB_IMAGES.iter().find(|(p, _)| *p == path) {
                Some((_, bytes)) => respond(&mut stream, 200, "image/png", bytes),
                None => err_resp(&mut stream, 404, "not found"),
            }
        }
        ("GET", "/api/assets") => json_resp(&mut stream, 200, &assets_json()),
        ("POST", "/api/assets/refresh") => {
            let v = if req.body.is_empty() {
                json!({})
            } else {
                match body_json() {
                    Ok(v) => v,
                    Err(e) => return err_resp(&mut stream, 400, &e),
                }
            };
            let force = v.get("force").and_then(Value::as_bool).unwrap_or(false);
            let wait = v.get("wait").and_then(Value::as_bool).unwrap_or(false);
            start_refresh(force, src);
            if wait {
                loop {
                    std::thread::sleep(Duration::from_millis(200));
                    if !a.refresh.lock().unwrap().running {
                        break;
                    }
                }
            }
            json_resp(&mut stream, 200, &assets_json());
        }
        ("POST", "/api/data_mode") => {
            // which game-data stages are used (2026-12-21: any non-empty set of upcoming, current
            // and fallback): {"stages": ["current", "fallback"]} or {"mode": "current+fallback"}
            let mode = body_json().ok().and_then(|v| match v.get("stages") {
                Some(Value::Array(list)) => {
                    let names: Vec<&str> = list.iter().filter_map(Value::as_str).collect();
                    (names.len() == list.len())
                        .then(|| csr2_core::metadata::DataMode::parse(&names.join("+")))
                        .flatten()
                }
                _ => v
                    .get("mode")
                    .and_then(Value::as_str)
                    .and_then(csr2_core::metadata::DataMode::parse),
            });
            let Some(mode) = mode else {
                return err_resp(
                    &mut stream,
                    400,
                    "stages must be a non-empty list of \"upcoming\", \"current\" and \"fallback\"",
                );
            };
            if a.refresh.lock().unwrap().running {
                return err_resp(
                    &mut stream,
                    409,
                    "game data refresh running; try again when it is done",
                );
            }
            match csr2_core::metadata::set_data_mode(&data_dirs().meta, mode) {
                Ok(()) => {
                    say(&format!("data selection: {}", mode.name()));
                    *a.cars.lock().unwrap() = None;
                    a.data_epoch.fetch_add(1, Ordering::Relaxed);
                    std::thread::spawn(history_validate);
                    json_resp(
                        &mut stream,
                        200,
                        &json!({"data_mode": mode.name(), "data_stages": mode.stages().collect::<Vec<_>>()}),
                    )
                }
                Err(e) => err_resp(&mut stream, 500, &e),
            }
        }
        ("GET", "/api/cars") => {
            let cached = a.cars.lock().unwrap().clone();
            let v = match cached {
                Some(v) => Ok(v),
                None => run_query(&["--list-cars"])
                    .inspect(|v| *a.cars.lock().unwrap() = Some(v.clone())),
            };
            match v {
                Ok(v) => json_resp(&mut stream, 200, &v),
                Err(e) => err_resp(&mut stream, 500, &e),
            }
        }
        ("POST", "/api/simulate") => match body_json() {
            Ok(v) => match run_query(&["--simulate", &v.to_string()]) {
                Ok(result) => json_resp(&mut stream, 200, &result),
                Err(e) => err_resp(&mut stream, 400, &e),
            },
            Err(e) => err_resp(&mut stream, 400, &e),
        },
        ("POST", "/api/car-info") => match body_json() {
            Ok(v) => match run_query(&["--car-info", &v.to_string()]) {
                Ok(info) => json_resp(&mut stream, 200, &info),
                Err(e) => err_resp(&mut stream, 400, &e),
            },
            Err(e) => err_resp(&mut stream, 400, &e),
        },
        // Recent runs: removes every finished run (list entries and saved history records); the
        // queued and running ones stay, and so do the cached results.
        ("POST", "/api/jobs/clear") => {
            let ids: Vec<u64> = {
                let mut jobs = a.jobs.lock().unwrap();
                let ids: Vec<u64> = jobs
                    .map
                    .iter()
                    .filter(|(_, j)| !j.state.active())
                    .map(|(k, _)| *k)
                    .collect();
                for id in &ids {
                    jobs.map.remove(id);
                }
                ids
            };
            for id in &ids {
                history_remove(*id);
            }
            a.history_epoch.fetch_add(1, Ordering::Relaxed);
            json_resp(&mut stream, 200, &json!({"ok": true, "removed": ids.len()}));
        }
        // The web UI's settings, kept on disk for viewers on this device only (other devices keep
        // theirs in their browser).
        ("GET", "/api/ui-settings") => {
            let v = if req.local_client {
                json!({"local": true, "settings": read_ui_settings()})
            } else {
                json!({"local": false})
            };
            json_resp(&mut stream, 200, &v);
        }
        ("POST", "/api/ui-settings") => {
            if !req.local_client {
                return err_resp(&mut stream, 403, "settings are kept for this device only");
            }
            let set = body_json().and_then(|v| {
                v.get("set")
                    .and_then(Value::as_object)
                    .cloned()
                    .ok_or_else(|| "body must be {\"set\": {key: value}}".to_string())
            });
            match set.and_then(|m| write_ui_settings(&m)) {
                Ok(()) => json_resp(&mut stream, 200, &json!({"ok": true})),
                Err(e) => err_resp(&mut stream, 400, &e),
            }
        }
        ("POST", "/api/jobs") => match body_json().and_then(|v| parse_job_body(&v)) {
            Ok((request, threads, no_cache, report)) => {
                let id = submit(request, threads, no_cache, report, src);
                json_resp(&mut stream, 200, &json!({"id": id}));
            }
            Err(e) => err_resp(&mut stream, 400, &e),
        },
        ("POST", "/api/optimize") => match body_json().and_then(|v| parse_job_body(&v)) {
            Ok((request, threads, no_cache, report)) => {
                let id = submit(request, threads, no_cache, report, &format!("{src}, API"));
                loop {
                    std::thread::sleep(Duration::from_millis(100));
                    let jobs = a.jobs.lock().unwrap();
                    let Some(job) = jobs.map.get(&id) else {
                        return err_resp(&mut stream, 500, "job vanished");
                    };
                    match job.state {
                        JobState::Done => {
                            let mut r = job.result.clone().unwrap_or(Value::Null);
                            if let Some(o) = r.as_object_mut() {
                                o.insert("job_id".into(), json!(id));
                            }
                            drop(jobs);
                            return json_resp(&mut stream, 200, &r);
                        }
                        JobState::Failed => {
                            let e = job.error.clone().unwrap_or_default();
                            drop(jobs);
                            return json_resp(&mut stream, 400, &json!({"error": e, "job_id": id}));
                        }
                        JobState::Cancelled => {
                            drop(jobs);
                            return json_resp(
                                &mut stream,
                                409,
                                &json!({"error": "cancelled", "job_id": id}),
                            );
                        }
                        _ => {}
                    }
                }
            }
            Err(e) => err_resp(&mut stream, 400, &e),
        },
        ("GET", "/api/jobs") => {
            let jobs = a.jobs.lock().unwrap();
            let list: Vec<Value> = jobs
                .map
                .values()
                .rev()
                .map(|j| job_summary(j, queue_position(&jobs, j)))
                .collect();
            json_resp(
                &mut stream,
                200,
                &json!({"jobs": list, "running": jobs.running}),
            );
        }
        ("POST", "/api/server") => {
            if !req.local_client {
                return err_resp(
                    &mut stream,
                    403,
                    "server controls are only available on the host computer",
                );
            }
            let v = match body_json() {
                Ok(v) => v,
                Err(e) => return err_resp(&mut stream, 400, &e),
            };
            if let Some(c) = v.get("channel") {
                let Some(ch) = c.as_str().and_then(updates::Channel::parse) else {
                    return err_resp(&mut stream, 400, "channel must be stable or nightly");
                };
                set_update_channel(ch, "web UI");
                return json_resp(&mut stream, 200, &json!({"ok": true}));
            }
            if v.get("install").and_then(Value::as_bool) == Some(true) {
                return match install_update("web UI") {
                    Ok(()) => json_resp(&mut stream, 200, &json!({"ok": true})),
                    Err(e) => err_resp(&mut stream, 409, &e),
                };
            }
            if let Some(o) = v.get("online") {
                let Some(on) = o.as_bool() else {
                    return err_resp(&mut stream, 400, "online must be true or false");
                };
                set_online(on, "web UI");
                return json_resp(&mut stream, 200, &json!({"ok": true}));
            }
            if v.get("stop").and_then(Value::as_bool) == Some(true) {
                json_resp(&mut stream, 200, &json!({"ok": true}));
                drop(stream);
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_millis(300));
                    stop_server();
                });
                return;
            }
            let (cur_scope, cur_port) = {
                let net = a.net.lock().unwrap();
                net.pending.unwrap_or((net.scope, net.port))
            };
            let scope = match v.get("scope").and_then(Value::as_str) {
                None => cur_scope,
                Some(s) => match Scope::parse(s) {
                    Some(s) => s,
                    None => return err_resp(&mut stream, 400, "scope must be local or private"),
                },
            };
            let port = match v.get("port") {
                None | Some(Value::Null) => cur_port,
                Some(p) => match p.as_u64().filter(|p| PORTS.contains(p)) {
                    Some(p) => p as u16,
                    None => return err_resp(&mut stream, 400, "port must be 1024..65535"),
                },
            };
            if let Some(t) = v.get("threads") {
                a.settings.lock().unwrap().threads =
                    t.as_u64().filter(|&t| t > 0).map(|t| t as usize);
                save_settings();
            }
            // answer first: the change may close this listener
            json_resp(
                &mut stream,
                200,
                &json!({"ok": true, "url": url_for(scope, port, a.net.lock().unwrap().lan_ip)}),
            );
            drop(stream);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                if let Err(e) = change_server(scope, port) {
                    say(&format!("error: {e}"));
                }
            });
        }
        (m, p) if p.starts_with("/api/jobs/") => {
            let rest = &p["/api/jobs/".len()..];
            let (id_s, action) = rest.split_once('/').unwrap_or((rest, ""));
            let Ok(id) = id_s.parse::<u64>() else {
                return err_resp(&mut stream, 404, "no such job");
            };
            match (m, action) {
                ("GET", "") => {
                    let jobs = a.jobs.lock().unwrap();
                    let queue_pos = jobs.map.get(&id).and_then(|j| queue_position(&jobs, j));
                    let Some(job) = jobs.map.get(&id) else {
                        return err_resp(&mut stream, 404, "no such job");
                    };
                    let since = query_param(&req.query, "since")
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let v = job_detail(job, since, queue_pos);
                    drop(jobs);
                    json_resp(&mut stream, 200, &v);
                }
                ("POST", "finish") => {
                    if finish_now(id) {
                        json_resp(&mut stream, 200, &json!({"ok": true}));
                    } else {
                        err_resp(&mut stream, 404, "no such job");
                    }
                }
                ("POST", "cancel") => {
                    if cancel(id) {
                        json_resp(&mut stream, 200, &json!({"ok": true}));
                    } else {
                        err_resp(&mut stream, 404, "no such job");
                    }
                }
                // Recent runs: removes a finished run from the list and its saved history
                // record; its cached result stays (the same request is still answered at once).
                ("POST", "delete") => {
                    let removed = {
                        let mut jobs = a.jobs.lock().unwrap();
                        match jobs.map.get(&id) {
                            None => None,
                            Some(j) if j.state.active() => Some(false),
                            Some(_) => {
                                jobs.map.remove(&id);
                                Some(true)
                            }
                        }
                    };
                    match removed {
                        Some(true) => {
                            history_remove(id);
                            a.history_epoch.fetch_add(1, Ordering::Relaxed);
                            json_resp(&mut stream, 200, &json!({"ok": true}));
                        }
                        Some(false) => {
                            err_resp(&mut stream, 409, "the run is still active: cancel it first")
                        }
                        None => err_resp(&mut stream, 404, "no such job"),
                    }
                }
                _ => err_resp(&mut stream, 405, "unsupported"),
            }
        }
        _ => err_resp(&mut stream, 404, "not found"),
    }
}

// ------------------------------------------------------------------------------------------------
// Console

fn open_browser(url: &str) {
    #[cfg(windows)]
    let opened = winshell::open(url);
    #[cfg(target_os = "macos")]
    let opened = Command::new("open").arg(url).spawn().is_ok();
    #[cfg(not(any(windows, target_os = "macos")))]
    let opened = Command::new("xdg-open")
        .arg(url)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok();
    if !opened {
        say(&format!("open {url} in your browser"));
    }
}

/// Opening a page in the default browser and the console title, by Windows' own calls (2026-12-24;
/// before, through `cmd`).
#[cfg(windows)]
mod winshell {
    use std::ffi::c_void;
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn ShellExecuteW(
            hwnd: *mut c_void,
            verb: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> isize;
    }
    unsafe extern "system" {
        fn SetConsoleTitleW(title: *const u16) -> i32;
    }
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }
    pub fn open(url: &str) -> bool {
        let (verb, url, none) = (wide("open"), wide(url), std::ptr::null());
        // SAFETY: documented call; the strings outlive it.  Above 32: started.
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                url.as_ptr(),
                none,
                none,
                1,
            ) > 32
        }
    }
    pub fn set_title(title: &str) {
        // SAFETY: documented call; without a console it fails and changes nothing.
        unsafe { SetConsoleTitleW(wide(title).as_ptr()) };
    }
}

#[cfg(windows)]
mod keys {
    unsafe extern "C" {
        fn _getch() -> i32;
    }
    pub struct Raw;
    pub fn raw() -> Option<Raw> {
        Some(Raw)
    }
    impl Raw {
        pub fn key(&mut self) -> Option<u8> {
            loop {
                // SAFETY: CRT console read.
                let c = unsafe { _getch() };
                if c == 0 || c == 0xE0 {
                    // SAFETY: second byte of an extended key, ignored.
                    unsafe { _getch() };
                    continue;
                }
                if c < 0 {
                    return None;
                }
                return Some(c as u8);
            }
        }
    }
}

#[cfg(not(windows))]
mod keys {
    use std::io::Read;
    use std::process::{Command, Stdio};
    pub struct Raw {
        saved: String,
    }
    pub fn raw() -> Option<Raw> {
        let out = Command::new("stty")
            .arg("-g")
            .stdin(Stdio::inherit())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let saved = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let ok = Command::new("stty")
            .args(["-icanon", "-echo", "-isig", "min", "1"])
            .stdin(Stdio::inherit())
            .status()
            .ok()?;
        ok.success().then_some(Raw { saved })
    }
    impl Raw {
        pub fn key(&mut self) -> Option<u8> {
            let mut b = [0u8; 1];
            match std::io::stdin().read(&mut b) {
                Ok(1) => Some(b[0]),
                _ => None,
            }
        }
    }
    impl Drop for Raw {
        fn drop(&mut self) {
            let _ = Command::new("stty")
                .arg(&self.saved)
                .stdin(Stdio::inherit())
                .status();
        }
    }
}

fn help_text() -> String {
    "keys:  [S] start/stop   [L] local   [N] network   [U] update game data   [O] open browser   [C] change port   [T] threads   [I] Player ID   [W] online cache on/off   [V] update channel   [Q] quit".into()
}

fn status_line() -> String {
    let a = app();
    let net = a.net.lock().unwrap();
    let t = a
        .settings
        .lock()
        .unwrap()
        .threads
        .map_or("all".to_string(), |t| t.to_string());
    if net.running {
        format!(
            "{} · {} · threads {t}",
            scope_text(net.scope),
            url_for(net.scope, net.port, net.lan_ip)
        )
    } else {
        format!(
            "stopped · next start: {} · port {} · threads {t}",
            scope_text(a.settings.lock().unwrap().scope),
            a.settings.lock().unwrap().port
        )
    }
}

fn read_number(raw: &mut keys::Raw, prompt: &str) -> Option<u64> {
    read_digits(raw, prompt, 6)?.parse().ok()
}

/// Up to `max` digits typed at the console; Enter confirms, Esc / Ctrl+C cancels.
fn read_digits(raw: &mut keys::Raw, prompt: &str, max: usize) -> Option<String> {
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    loop {
        let k = raw.key()?;
        match k {
            b'\r' | b'\n' => break,
            27 | 3 => {
                print!("  (cancelled)\r\n");
                return None;
            }
            8 | 127 => {
                if s.pop().is_some() {
                    print!("\x08 \x08");
                }
            }
            b'0'..=b'9' if s.len() < max => {
                s.push(k as char);
                print!("{}", k as char);
            }
            _ => {}
        }
        let _ = std::io::stdout().flush();
    }
    print!("\r\n");
    Some(s)
}

fn console_loop(mut raw: keys::Raw) -> ! {
    print!("{}\r\n", help_text());
    let _ = std::io::stdout().flush();
    while let Some(k) = raw.key() {
        let running = app().net.lock().unwrap().running;
        let (scope, port) = {
            let s = app().settings.lock().unwrap();
            (s.scope, s.port)
        };
        match k.to_ascii_lowercase() {
            b's' => {
                if running {
                    stop_server();
                } else if let Err(e) = start_server() {
                    say(&format!("error: {e}"));
                }
            }
            b'l' => {
                if let Err(e) = change_server(Scope::Local, port) {
                    say(&format!("error: {e}"));
                }
            }
            b'p' | b'n' => {
                if let Err(e) = change_server(Scope::Private, port) {
                    say(&format!("error: {e}"));
                }
            }
            b'u' => start_refresh(false, "launcher window"),
            b'o' => match current_url() {
                Some(u) => open_browser(&u),
                None => say("server is stopped (press S to start)"),
            },
            b'c' => {
                if let Some(p) = read_number(
                    &mut raw,
                    &format!("new port (now {port}, Enter to confirm, Esc to cancel): "),
                ) {
                    if PORTS.contains(&p) {
                        if let Err(e) = change_server(scope, p as u16) {
                            say(&format!("error: {e}"));
                        }
                    } else {
                        say("port must be 1024..65535");
                    }
                }
            }
            b't' => {
                if let Some(t) =
                    read_number(&mut raw, "threads per job (0 = all, Enter to confirm): ")
                {
                    app().settings.lock().unwrap().threads = (t > 0).then_some(t as usize);
                    save_settings();
                    say(&format!(
                        "threads: {}",
                        if t > 0 { t.to_string() } else { "all".into() }
                    ));
                }
            }
            b'i' => {
                let now = if player_id_set() { "set" } else { "not set" };
                if let Some(t) = read_digits(
                    &mut raw,
                    &format!("CSR2 Player ID / ZID (now {now}; Enter to confirm, Esc to cancel): "),
                    20,
                ) {
                    match set_player_id(&t, "console") {
                        Ok(false) => say("Player ID unchanged"),
                        Ok(true) => {}
                        Err(e) => say(&format!("Player ID {e}")),
                    }
                }
            }
            b'w' => set_online(!online_on(), "console"),
            b'v' => set_update_channel(
                match update_channel() {
                    updates::Channel::Stable => updates::Channel::Nightly,
                    updates::Channel::Nightly => updates::Channel::Stable,
                },
                "console",
            ),
            b'h' | b'?' | b' ' => {
                say(&status_line());
                print!("{}\r\n", help_text());
            }
            b'q' | 3 | 27 => break,
            _ => {}
        }
        let _ = std::io::stdout().flush();
    }
    drop(raw);
    quit();
}

fn quit() -> ! {
    say("quitting");
    kill_all();
    std::process::exit(0);
}

fn usage() -> ExitCode {
    eprintln!(
        "usage: motion-csr [--port 4444] [--scope local|network] [--threads N] [--player-id ZID]\n\
               \x20                 [--no-browser] [--stopped] [--headless]\n\
               \x20                 [--no-update] [--update-assets [--force]]\n\
               \x20                 [--optimizer PATH] [--workdir DIR] [--out DIR] [--meta DIR] [--cache-dir DIR]\n\
               \x20                 [--state-dir DIR]"
    );
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut port = None;
    let mut scope = None;
    let mut threads = None;
    let mut no_browser = false;
    let mut stopped = false;
    let mut no_update = false;
    let mut update_only = false;
    let mut force = false;
    let mut headless = false;
    let mut console_flag = false;
    let mut optimizer = None;
    let mut workdir = None;
    let mut passthrough = Vec::new();
    let mut state: Option<PathBuf> = None;
    let mut player_id: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next();
        match a.as_str() {
            "--port" => match val()
                .and_then(|v| v.parse::<u16>().ok())
                .filter(|&p| PORTS.contains(&u64::from(p)))
            {
                Some(p) => port = Some(p),
                None => return usage(),
            },
            "--scope" => match val().as_deref().and_then(Scope::parse) {
                Some(s) => scope = Some(s),
                None => return usage(),
            },
            "--host" => match val().as_deref() {
                Some("0.0.0.0") => scope = Some(Scope::Private),
                Some(_) => scope = Some(Scope::Local),
                None => return usage(),
            },
            "--threads" => threads = val().and_then(|v| v.parse::<usize>().ok()),
            "--player-id" => match val()
                .as_deref()
                .map(csr2_core::game_assets::normalize_player_id)
            {
                Some(Ok(id)) => player_id = Some(id),
                Some(Err(e)) => {
                    eprintln!("--player-id: {e}");
                    return usage();
                }
                None => return usage(),
            },
            "--no-browser" => no_browser = true,
            "--open" => {}
            "--stopped" => stopped = true,
            "--no-update" => no_update = true,
            "--update-assets" => update_only = true,
            "--force" => force = true,
            "--headless" => headless = true,
            "--console" => console_flag = true,
            "--optimizer" => optimizer = val().map(PathBuf::from),
            "--workdir" => workdir = val().map(PathBuf::from),
            "--state-dir" => match val() {
                Some(v) => state = Some(PathBuf::from(v)),
                None => return usage(),
            },
            "--out" | "--meta" | "--cache-dir" => match val() {
                Some(v) => {
                    passthrough.push(a.clone());
                    passthrough.push(v);
                }
                None => return usage(),
            },
            "-h" | "--help" => {
                let _ = usage();
                return ExitCode::SUCCESS;
            }
            _ => return usage(),
        }
    }
    // Windows: the window, unless a console mode is asked for (then the console of the
    // terminal that started us, or a new one for --console)
    let gui = !headless && !update_only && !console_flag && gui_possible();
    GUI.store(gui, Ordering::Relaxed);
    #[cfg(windows)]
    if !gui {
        winconsole::attach(console_flag);
    }
    #[cfg(windows)]
    if !gui {
        winshell::set_title(APP_NAME);
    }
    if !gui {
        println!("{APP_NAME} {VERSION}");
    }
    let (root, workdir, optimizer) = match discover(workdir, optimizer) {
        Ok(v) => v,
        Err(e) => {
            fatal(&e);
            pause_on_error();
            return ExitCode::from(1);
        }
    };
    if let Some(dir) = &state
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        fatal(&format!("--state-dir {}: {e}", dir.display()));
        return ExitCode::from(1);
    }
    // the result cache goes with the history (an entry is kept only while it is cached)
    if !passthrough.iter().any(|a| a == "--cache-dir") {
        passthrough.push("--cache-dir".into());
        let dir = state.as_deref().unwrap_or(&workdir).join("cache");
        passthrough.push(dir.to_string_lossy().into_owned());
    }
    let paths = Paths {
        root,
        workdir,
        state,
        optimizer,
        passthrough,
    };
    apply_waiting_update(&paths);
    // settings: file, then command line
    let mut settings = std::fs::read_to_string(paths.settings())
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .map_or_else(
            || Settings::from_json(&Value::Null),
            |v| Settings::from_json(&v),
        );
    if let Some(p) = port {
        settings.port = p;
    }
    if let Some(s) = scope {
        settings.scope = s;
    }
    if threads.is_some() {
        settings.threads = threads.filter(|&t| t > 0);
    }
    write_default_theme(&paths.theme());
    let console = !gui && !headless && std::io::IsTerminal::is_terminal(&std::io::stdin());
    let open = settings.open_browser && !no_browser;
    let autostart = settings.autostart && !stopped;
    let _ = APP.set(App {
        paths,
        settings: Mutex::new(settings),
        net: Mutex::new(Net {
            running: false,
            scope: Scope::Local,
            port: DEFAULT_PORT,
            pending: None,
            listeners: Vec::new(),
            retiring: Vec::new(),
            lan_ip: None,
        }),
        epoch: AtomicU64::new(1),
        jobs: Mutex::new(Jobs::default()),
        cars: Mutex::new(None),
        console,
        refresh: Mutex::new(Refresh::default()),
        data_epoch: AtomicU64::new(1),
        history_epoch: AtomicU64::new(1),
        update: Mutex::default(),
    });
    save_settings();
    history_load();
    say(&format!("{APP_NAME} {VERSION}"));
    // --player-id: kept only after the game metadata has been downloaded with it (as in the window)
    if let Some(id) = player_id
        && let Err(e) = set_player_id(&id, "command line")
    {
        fatal(&format!("--player-id {e}"));
        pause_on_error();
        return ExitCode::from(1);
    }
    #[cfg(any(windows, target_os = "linux"))]
    if gui {
        // the window comes up at once; the start-up (game data, car list, server) runs beside it
        std::thread::spawn(move || {
            if let Err(e) = startup(false, force, no_update, autostart, open) {
                say(&format!("error: {e}"));
                gui::error_box(&e);
            }
        });
        gui::run(APP_NAME, gui_hooks());
        quit();
    }
    match startup(update_only, force, no_update, autostart, open) {
        Ok(true) => return ExitCode::SUCCESS,
        Ok(false) => {}
        Err(e) => {
            fatal(&e);
            pause_on_error();
            return ExitCode::from(1);
        }
    }
    if console {
        match keys::raw() {
            Some(raw) => console_loop(raw),
            None => loop {
                std::thread::sleep(Duration::from_secs(3600));
            },
        }
    } else {
        say("headless mode: stop with Ctrl+C");
        loop {
            std::thread::sleep(Duration::from_secs(3600));
        }
    }
}

/// Game data, car list and server start.  `Ok(true)`: only the data update was asked for.
/// At start (2026-12-20): installs an update downloaded earlier and starts the new version
/// (desktop; the Android app installs its own), then removes what earlier updates left.
fn apply_waiting_update(paths: &Paths) {
    let dir = paths.state_root().join("update");
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let note = |n: String| STARTUP_NOTES.lock().unwrap().push(n);
    if let Ok(from) = std::env::var("MOTION_CSR_UPDATED") {
        note(format!("updated from {from} to {VERSION}"));
        if let Some(v) = self_update::ready(&dir, VERSION) {
            // the new files do not report the version they were downloaded as: never loop
            note(format!(
                "the installed files report {VERSION}, not {v}: that update is discarded"
            ));
            let _ = std::fs::remove_dir_all(&dir);
        }
    } else if !cfg!(target_os = "android")
        && updates::Version::parse(VERSION).is_some()
        && paths.optimizer.parent() == exe.parent()
        && let Some(v) = self_update::ready(&dir, VERSION)
    {
        if !GUI.load(Ordering::Relaxed) {
            println!("installing {APP_NAME} {v}…");
        }
        match self_update::install(&dir, &v, &exe, &paths.optimizer) {
            Ok(()) => note(self_update::restart(&exe, VERSION)),
            Err(e) => note(format!("update {v} not installed: {e}")),
        }
    }
    self_update::clean_up(&dir, VERSION, &exe, &paths.optimizer);
}

fn startup(
    update_only: bool,
    force: bool,
    no_update: bool,
    autostart: bool,
    open: bool,
) -> Result<bool, String> {
    let a = app();
    say(&format!("project: {}", a.paths.root.display()));
    say(&format!(
        "settings: {}  ·  theme: {}",
        a.paths.settings().display(),
        a.paths.theme().display()
    ));
    say(&format!(
        "version {VERSION}; update channel: {}",
        update_channel().label()
    ));
    for n in std::mem::take(&mut *STARTUP_NOTES.lock().unwrap()) {
        say(&n);
    }
    // a downloaded update still waiting (Android: until the app installs it)
    a.update.lock().unwrap().ready = self_update::ready(&update_dir(), VERSION);
    if !update_only {
        start_update_checks();
    }
    let online = online_on();
    say(&format!(
        "online cache: {} ({})",
        if online { "on" } else { "off" },
        online_note(online)
    ));
    let auto_update = a.settings.lock().unwrap().assets.auto_update;
    let needs_data = !data_dirs().has_runtime_data();
    if needs_data && no_update && !update_only {
        return Err("Game data has not been set up. Connect to the internet and start MotionCSR without --no-update to set up the game data.".into());
    }
    let updating = update_only || (!no_update && (auto_update || needs_data));
    // (2026-12-24) With game data installed the server starts at once and the check for new data
    // runs beside it, as the Update button's does: optimizations wait until it is done, and open
    // pages load the car list again if it changed.  Without usable data (first setup, or a car list
    // that does not load) and when asked to (--force) the update comes first.
    let list = || run_query(&["--list-cars"]);
    let mut cars = None;
    if updating && !update_only && !force && !needs_data {
        cars = list().ok();
    }
    let beside = cars.is_some();
    if updating && !beside {
        if needs_data && !player_id_set() {
            wait_for_player_id()?;
        }
        say(if needs_data {
            "first-time setup: downloading and generating game data…"
        } else {
            "checking for new game data (disable with --no-update or assets.auto_update=false)…"
        });
        let rep = run_update(force);
        let errors = rep["errors"]
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        a.refresh.lock().unwrap().last = Some(rep);
        if !data_dirs().has_runtime_data() {
            return Err(format!(
                "Game data setup is incomplete. Check your internet connection and restart MotionCSR to retry.\n{errors}"
            ));
        }
        if update_only {
            return Ok(true);
        }
    }
    let v = match cars {
        Some(v) => v,
        None => list()?,
    };
    say(&format!(
        "{} cars loaded",
        v["cars"].as_array().map_or(0, Vec::len)
    ));
    *a.cars.lock().unwrap() = Some(v);
    // both hold no page back; the refresh checks the history itself, after the update
    if beside {
        say("checking for new game data (disable with --no-update or assets.auto_update=false)…");
        start_refresh(false, "start-up");
    } else {
        std::thread::spawn(history_validate);
    }
    if autostart {
        match start_server() {
            Ok(url) => {
                if open {
                    open_browser(&url);
                }
            }
            Err(e) => say(&format!(
                "error: {e} ({})",
                if gui_mode() {
                    "choose another port and press Apply"
                } else {
                    "press C to choose another port"
                }
            )),
        }
    } else {
        say(if gui_mode() {
            "server not started (press Start server)"
        } else {
            "server not started (press S to start)"
        });
    }
    Ok(false)
}

/// Whether the launcher can show its window: always on Windows; on Linux with a display and
/// GTK 3 (`gui::available`, which also initialises GTK on this, the main, thread).
fn gui_possible() -> bool {
    #[cfg(windows)]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        gui::available()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}

/// The window's view of the launcher (2026-10-08).
#[cfg(any(windows, target_os = "linux"))]
fn gui_hooks() -> gui::Hooks {
    fn status() -> (bool, String, Option<String>, String) {
        let a = app();
        let (running, scope, port, lan) = {
            let n = a.net.lock().unwrap();
            (n.running, n.scope, n.port, n.lan_ip)
        };
        let threads = a
            .settings
            .lock()
            .unwrap()
            .threads
            .map_or("all threads".to_string(), |t| {
                format!("{t} thread{}", if t == 1 { "" } else { "s" })
            });
        let refreshing = a.refresh.lock().unwrap().running;
        let (running_jobs, queued) = {
            let j = a.jobs.lock().unwrap();
            (usize::from(j.running.is_some()), j.queue.len())
        };
        let cars = a
            .cars
            .lock()
            .unwrap()
            .as_ref()
            .map(|v| v["cars"].as_array().map_or(0, Vec::len));
        let line = if running {
            format!("● Running  ·  {}", scope_text(scope))
        } else if cars.is_none() {
            "Starting…".to_string()
        } else {
            "○ Server stopped".to_string()
        };
        let jobs = format!(
            "{}{} running, {} queued  ·  {threads}{}",
            cars.map_or(String::new(), |n| format!("{n} cars  ·  optimizations: ")),
            running_jobs,
            queued,
            if refreshing {
                "  ·  updating game data…"
            } else {
                ""
            }
        );
        (
            running,
            line,
            running.then(|| url_for(scope, port, lan)),
            jobs,
        )
    }
    fn settings() -> (bool, u16, String, String) {
        let s = app().settings.lock().unwrap();
        (
            s.scope == Scope::Private,
            s.port,
            s.threads.map_or(String::new(), |t| t.to_string()),
            s.assets.player_id.clone(),
        )
    }
    fn toggle_server() {
        std::thread::spawn(|| {
            if app().net.lock().unwrap().running {
                stop_server();
            } else if let Err(e) = start_server() {
                say(&format!("error: {e}"));
            }
        });
    }
    fn open_now() {
        match current_url() {
            Some(u) => open_browser(&u),
            None => say("server is stopped (press Start server)"),
        }
    }
    fn update_data() {
        start_refresh(false, "launcher window");
    }
    fn apply(network: bool, port: u16, threads: String, player_id: String) {
        // the Player ID check downloads the game metadata: beside the window, one at a time
        if !CHECKING_PLAYER_ID.swap(true, Ordering::Relaxed) {
            std::thread::spawn(move || {
                if let Err(e) = set_player_id(&player_id, "launcher window") {
                    say(&format!("Player ID {e}"));
                }
                CHECKING_PLAYER_ID.store(false, Ordering::Relaxed);
            });
        }
        let t = threads.trim().parse::<usize>().ok().filter(|&t| t > 0);
        {
            let mut s = app().settings.lock().unwrap();
            if s.threads != t {
                s.threads = t;
                drop(s);
                save_settings();
                say(&format!(
                    "threads: {}",
                    t.map_or("all".to_string(), |t| t.to_string())
                ));
            }
        }
        if !PORTS.contains(&u64::from(port)) {
            say("port must be 1024..65535");
            return;
        }
        let scope = if network {
            Scope::Private
        } else {
            Scope::Local
        };
        let (cur_scope, cur_port) = {
            let s = app().settings.lock().unwrap();
            (s.scope, s.port)
        };
        if scope != cur_scope || port != cur_port {
            // Saved here, before the move: the window reloads its fields from the settings right
            // after Apply (2026-11-05: reading them before the move thread had saved them put the
            // old port back into the field, and the next Apply moved the server back to it).
            {
                let mut s = app().settings.lock().unwrap();
                s.scope = scope;
                s.port = port;
            }
            save_settings();
            // (network access may ask for the firewall rule: off the window's thread)
            std::thread::spawn(move || {
                if let Err(e) = change_server(scope, port) {
                    say(&format!("error: {e}"));
                }
            });
        }
    }
    fn theme() -> u8 {
        app().settings.lock().unwrap().launcher_theme
    }
    fn set_theme(t: u8) {
        app().settings.lock().unwrap().launcher_theme = t.min(2);
        save_settings();
    }
    fn busy() -> usize {
        let j = app().jobs.lock().unwrap();
        usize::from(j.running.is_some()) + j.queue.len()
    }
    fn set_online_window(on: bool) {
        set_online(on, "launcher window");
    }
    fn channel_index() -> u8 {
        u8::from(update_channel() == updates::Channel::Nightly)
    }
    fn set_channel_window(i: u8) {
        set_update_channel(
            if i == 1 {
                updates::Channel::Nightly
            } else {
                updates::Channel::Stable
            },
            "launcher window",
        );
    }
    fn update_status() -> (String, bool) {
        let v = update_text();
        let act = v.ready || v.download.is_some();
        (v.text, act)
    }
    fn download_update() {
        let v = update_text();
        if v.ready {
            if let Err(e) = install_update("launcher window") {
                say(&format!("update: {e}"));
            }
        } else if let Some(url) = v.download {
            open_browser(&url);
        }
    }
    gui::Hooks {
        status,
        settings,
        log_since,
        toggle_server,
        open_browser: open_now,
        update_data,
        apply,
        busy_jobs: busy,
        theme,
        set_theme,
        online: online_on,
        set_online: set_online_window,
        online_note,
        update_channel: channel_index,
        set_update_channel: set_channel_window,
        update_status,
        download_update,
    }
}

/// Windows console for the console modes of the windowed program (2026-10-08).
#[cfg(windows)]
mod winconsole {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn AttachConsole(pid: u32) -> i32;
        fn AllocConsole() -> i32;
    }
    /// Use the console of the terminal that started us; `--console` opens one if there is none.
    pub fn attach(open_new: bool) {
        // SAFETY: plain Win32 calls without pointers.
        unsafe {
            if AttachConsole(u32::MAX) == 0 && open_new {
                AllocConsole();
            }
        }
    }
}

fn pause_on_error() {
    if cfg!(windows) && !gui_mode() && std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        eprintln!("press Enter to close");
        let mut s = String::new();
        let _ = std::io::stdin().read_line(&mut s);
    }
}

#[cfg(test)]
mod firewall_settings_tests {
    use super::*;
    #[test]
    fn firewall_success_survives_settings_edits_and_defaults_to_false() {
        assert!(!Settings::from_json(&json!({"scope":"local"})).firewall_rule_added);
        let mut settings =
            Settings::from_json(&json!({"scope":"network","port":5555,"firewall_rule_added":true}));
        settings.scope = Scope::Local;
        settings.port = 6666;
        let loaded = Settings::from_json(&settings.to_json());
        assert!(loaded.firewall_rule_added);
        assert_eq!(loaded.port, 6666);
        assert_eq!(loaded.scope, Scope::Local);
    }

    #[test]
    fn online_cache_settings() {
        // defaults: on, the built-in relay, results shared, no token
        let d = Settings::from_json(&json!({})).online;
        assert!(d.enabled && d.upload && d.url.is_empty() && d.admin_token.is_empty());
        assert_eq!(
            d.relay(),
            (!ONLINE_CACHE_URL.is_empty()).then_some(ONLINE_CACHE_URL)
        );
        let mut s = Settings::from_json(&json!({"online_cache": {
            "url": " https://relay.example ", "upload": false, "admin_token": "t"}}));
        assert_eq!(s.online.relay(), Some("https://relay.example"));
        assert_eq!(Settings::from_json(&s.to_json()).online, s.online);
        s.online.enabled = false;
        assert_eq!(s.online.relay(), None);
        assert_eq!(Settings::from_json(&s.to_json()).online, s.online);
    }
}
