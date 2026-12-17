//! Operator GUI (Slint, Material 3). It controls local or remote playout over
//! HTTP and WebSocket. The desktop decodes previews of local media itself.
//!
//! * [`shell`] — window setup; the interface itself lives in `ui/` (`.slint`)
//! * [`bridge`] — one controller per screen: server data → UI models,
//!   UI callbacks → API requests
//! * [`logic`] — pure, unit-tested helpers (timeline, placement, rules, …)
//! * [`net`] — background requests, polling and the event stream
//! * [`model`] — client-side cache of server data
//! * [`fmt`] — shared formatting
//! * [`update`] — new versions from GitHub releases
//! * [`prefs`] / [`sysprefs`] — persisted UI preferences, OS accessibility hints

mod audio;
mod autostart;
mod bridge;
mod chrome;
mod connect;
#[cfg(feature = "snapshot")]
pub mod devtools;
mod fmt;
#[cfg(test)]
mod input_tests;
mod keymap;
mod keys;
mod listen;
mod logic;
mod model;
mod net;
mod notify;
mod pointer;
mod prefs;
mod preview;
mod ru;
mod shell;
mod single;
mod symbols;
mod sysprefs;
mod theme_transition;
mod tray;
mod update;
mod weblogin;

/// How to reach the API.
#[derive(Debug, Clone)]
pub struct GuiOptions {
    /// e.g. `http://127.0.0.1:8787`
    pub base_url: String,
    pub token: Option<String>,
    /// Preferred channel (default: first).
    pub channel: Option<String>,
    /// The engine runs inside this process: quitting stops the broadcast.
    pub embedded_engine: bool,
    /// Project folder when the server runs on this computer: graphics drafts
    /// are then drawn here, without a server round trip per edit.
    pub project: Option<std::path::PathBuf>,
    /// Working with a server elsewhere: its paths are not ours, so files
    /// are uploaded and folders are browsed on the server.
    pub remote: bool,
    /// Start hidden in the notification area (`gui --minimized`, used by
    /// the start-with-the-system entry); without a tray icon: minimized.
    pub minimized: bool,
    /// What the program around the interface does for it when the user
    /// switches between servers and this computer.
    pub hooks: Hooks,
}

/// Start the broadcast on this computer: the options to open it with.
pub type StartLocal = std::sync::Arc<dyn Fn() -> Result<GuiOptions, String> + Send + Sync>;

/// Switching servers happens inside the running program: these start and
/// stop the broadcast engine of this computer.
#[derive(Clone, Default)]
pub struct Hooks {
    /// Start (or find running) the engine of this computer's project.
    pub local: Option<StartLocal>,
    /// Stop the engine this process started (its broadcast ends).
    pub stop_engine: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

impl std::fmt::Debug for Hooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hooks").field("local", &self.local.is_some()).field("stop_engine", &self.stop_engine.is_some()).finish()
    }
}

pub use connect::{Choice, forget_token, is_local_url, normalize_url};

/// The connection screen (blocks until the user signs in, picks this
/// computer or closes it). A valid saved session for `url` is used without
/// asking unless `message` says why the screen is shown.
pub fn choose_server(url: Option<&str>, can_local: bool, message: Option<&str>) -> Result<Choice, String> {
    if message.is_none()
        && let Some(c) = connect::resume(url)
    {
        return Ok(c);
    }
    connect::choose(url, can_local, message)
}

/// Open the main window (blocks until the user quits; with a tray icon
/// closing the window only hides it).
pub fn run(opts: GuiOptions) -> Result<(), String> {
    shell::run(opts)
}

/// Used by the supervisor after the application process has exited.
pub fn show_crash_report(log: &str, path: &str) -> Result<(), String> {
    use slint::ComponentHandle;
    // The application may have crashed in its graphics driver. Reporting
    // must be able to open without initializing GPU rendering again.
    slint::BackendSelector::new().backend_name("winit".into()).renderer_name("software".into()).select().map_err(|e| e.to_string())?;
    let window = shell::CrashWindow::new().map_err(|e| e.to_string())?;
    crate::chrome::wire(&window);
    let mode = match crate::prefs::UiPrefs::load().theme {
        crate::prefs::ThemeMode::System => shell::ThemeMode::System,
        crate::prefs::ThemeMode::Light => shell::ThemeMode::Light,
        crate::prefs::ThemeMode::Dark => shell::ThemeMode::Dark,
    };
    window.global::<shell::Theme>().set_mode(mode);
    window.set_log(log.into());
    window.set_log_path(path.into());
    window.show().map_err(|e| e.to_string())?;
    crate::chrome::decorate(window.window());
    slint::run_event_loop().map_err(|e| e.to_string())
}
