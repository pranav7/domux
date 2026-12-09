//! The domux server: one core task owns the model, the panes and the clients.

pub mod agents;
pub mod api;
pub mod claims;
pub mod client;
pub mod command;
pub mod copy_mode;
pub mod core;
pub mod facts;
pub mod git;
pub mod input;
pub mod link;
pub mod log;
pub mod machine;
pub mod migrate;
pub mod mouse;
pub mod pane;
pub mod pasted;
pub mod persist;
pub mod process;
pub mod render;
pub mod socket;
pub mod stay_awake;
pub mod subprocess;
pub mod testing;
pub mod toast;
pub mod upgrade;
pub mod worktree_conf;

use crate::core::{Core, CoreMsg};
use crate::facts::FactProvider;
use crate::pane::PtySpawner;
use crate::process::ProcessInspector;
use anyhow::Context;
use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use domux_core::config::{Config, ConfigError};
use domux_core::facts::{Fact, FactKey};
use domux_core::ids::PaneId;
use domux_core::keymap::Keymap;
use domux_core::model::Model;
use domux_core::theme::{builtin::BUILTIN, Themes};
use domux_term::Size;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// The configuration as loaded: what applies, and what went wrong. A bad file never blocks
/// startup (architecture spec section 9); `error` carries the line for the notice.
#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub path: PathBuf,
    pub config: Config,
    pub keymap: Keymap,
    pub error: Option<ConfigError>,
    pub warnings: Vec<String>,
    /// The theme `config` names, resolved. A theme that cannot be used gives `auto` here.
    pub themes: Themes,
    /// True when the theme `config` names cannot be used, and `warnings` says why. At start
    /// `themes` is `auto`; a reload keeps the themes drawn before instead (design section 3.5).
    pub theme_unused: bool,
}

/// Resolves the theme a config names, reading its files from `themes/` beside the config
/// file. Answers the themes, or `None` when the theme cannot be used, with every warning to
/// report. Each warning is also logged, so a theme that failed at start is in the log.
pub fn load_themes(config_path: &Path, config: &Config) -> (Option<Themes>, Vec<String>) {
    let dir = domux_core::paths::themes_dir_beside(config_path);
    let choice = config.theme.choice();
    // The name was checked before it reaches here, so it is never more than a file name.
    let read = |name: &str| match std::fs::read_to_string(dir.join(format!("{name}.toml"))) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("could not read the file: {e}")),
    };
    let (chain, found) = domux_core::theme::resolve(&choice, BUILTIN, read);
    let warnings: Vec<String> = found.into_iter().map(|w| w.0).collect();
    for warning in &warnings {
        tracing::warn!("{warning}");
    }
    let themes = chain.ok().map(|chain| Themes {
        file: matches!(choice, domux_core::theme::ThemeChoice::File(_)).then_some(chain),
        choice,
    });
    (themes, warnings)
}

pub fn load_config(path: &Path) -> LoadedConfig {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return LoadedConfig {
                path: path.to_path_buf(),
                config: Config::default(),
                keymap: Keymap::defaults(),
                // A file that could not be opened has no line to send the reader to.
                error: Some(ConfigError {
                    line: None,
                    column: None,
                    message: format!("could not read the file: {e}"),
                }),
                warnings: Vec::new(),
                themes: Themes::default(),
                theme_unused: false,
            };
        }
    };
    match Config::parse(&text) {
        Ok(parsed) => {
            let mut warnings: Vec<String> = parsed.warnings.into_iter().map(|w| w.0).collect();
            match Keymap::from_config(&parsed.config.keys) {
                Ok((keymap, kw)) => {
                    warnings.extend(kw.into_iter().map(|w| w.0));
                    let (themes, tw) = load_themes(path, &parsed.config);
                    warnings.extend(tw);
                    LoadedConfig {
                        path: path.to_path_buf(),
                        config: parsed.config,
                        keymap,
                        error: None,
                        warnings,
                        theme_unused: themes.is_none(),
                        themes: themes.unwrap_or_default(),
                    }
                }
                // The file parsed, so the toml has no error and there is no span to take a
                // line from: the message names the setting instead. Absent, not line 1.
                Err(message) => LoadedConfig {
                    path: path.to_path_buf(),
                    config: Config::default(),
                    keymap: Keymap::defaults(),
                    error: Some(ConfigError {
                        line: None,
                        column: None,
                        message,
                    }),
                    warnings,
                    themes: Themes::default(),
                    theme_unused: false,
                },
            }
        }
        Err(error) => LoadedConfig {
            path: path.to_path_buf(),
            config: Config::default(),
            keymap: Keymap::defaults(),
            error: Some(error),
            warnings: Vec::new(),
            themes: Themes::default(),
            theme_unused: false,
        },
    }
}

/// Wall-clock time, behind a trait so frames in tests show a fixed clock.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Local>;
}

pub struct SystemClock;
impl Clock for SystemClock {
    fn now(&self) -> DateTime<Local> {
        Local::now()
    }
}

pub struct FixedClock(pub DateTime<Local>);
impl FixedClock {
    /// `"2026-09-04T14:32:00"` in local time.
    pub fn at(s: &str) -> FixedClock {
        let naive =
            NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").expect("fixed clock format");
        FixedClock(
            Local
                .from_local_datetime(&naive)
                .single()
                .expect("unambiguous local time"),
        )
    }
}
impl Clock for FixedClock {
    fn now(&self) -> DateTime<Local> {
        self.0
    }
}

/// Hands a link to whatever the desktop opens it with, behind a trait so no test opens a
/// browser. What may be handed over at all is `link`'s to decide, not this one's: an
/// implementation here does what it is told (decision record 0024).
pub trait Opener: Send + Sync {
    /// `Ok` means the opener was started, not that anything was displayed: the program it
    /// hands to reports to the desktop and not back here.
    fn open(&self, target: &str) -> Result<(), String>;
}

/// macOS's `open`, which is what a terminal there hands a link to.
pub struct SystemOpener;
impl Opener for SystemOpener {
    fn open(&self, target: &str) -> Result<(), String> {
        // `--` so a target that begins with a dash is an argument and never a flag. `link`
        // has already refused everything but an http or https URL and a path that exists, so
        // this is the second of the two guards rather than the only one.
        let out = std::process::Command::new("open")
            .arg("--")
            .arg(target)
            .output()
            .map_err(|e| format!("could not run open: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        let said = String::from_utf8_lossy(&out.stderr);
        let last = said.lines().rev().find(|l| !l.trim().is_empty());
        Err(match last {
            Some(line) => line.trim().to_string(),
            None => format!("open exited {}", out.status),
        })
    }
}

/// What the core needs from the outside world. Tests pass fakes.
#[derive(Clone)]
pub struct CoreDeps {
    pub spawner: Arc<dyn PtySpawner>,
    pub inspector: Arc<dyn ProcessInspector>,
    pub clock: Arc<dyn Clock>,
    pub opener: Arc<dyn Opener>,
    /// Runs the programs that are not a pane's own. Stay awake starts and stops its holder
    /// through this, so a test records those calls rather than making them.
    pub runner: Arc<dyn crate::command::CommandRunner>,
    pub id_seed: u64,
    /// What `server.upgrade` replaces the process with (decision 0046). A test records the call
    /// rather than making it.
    pub exec: Arc<dyn crate::upgrade::Exec>,
    /// The operating system, as `std::env::consts::OS` spells it. Given rather than read, so
    /// a test can ask what this server does on a machine it is not running on.
    pub platform: String,
    /// How a link to a machine starts (decision 0069): the system `ssh`, or a fake in a test.
    pub links: Arc<dyn crate::machine::spawn::LinkSpawner>,
    /// The home directory of the user the server runs as, which a `project.add` path that
    /// starts with `~` is read against (decision 0072). Given rather than read, so a test
    /// names a directory of its own. `None` when `HOME` is unset or empty, and then a path
    /// that starts with `~` is refused rather than read against `/`.
    pub home: Option<PathBuf>,
}

pub struct ServerOptions {
    pub socket_path: PathBuf,
    pub state_dir: PathBuf,
    pub config: LoadedConfig,
    /// The directory a server with no projects registers when it starts (decision 0010), and
    /// `None` for a server that registers nothing: the one `domux link` starts, with
    /// `server run --no-seed` (decision 0072). Ignored when `state.json` already has a
    /// project, and by a server an upgrade handed over to.
    pub project_root: Option<PathBuf>,
    pub deps: CoreDeps,
    /// Who observes the facts. A real server passes `facts::default_providers()`; a test
    /// passes its own list, so no test shells out to git or `gh`.
    pub providers: Vec<Arc<dyn FactProvider>>,
    /// Every client drawn in this theme rather than the config's. The probe test sets it, so
    /// each role can be told apart on the screen; nothing else does, and a real server passes
    /// `None`.
    pub theme: Option<domux_core::theme::Theme>,
    /// The `handoff.json` an upgrade wrote, when this server is the one it hands over to
    /// (decision 0046). Its panes are adopted rather than spawned, and its listener is served
    /// rather than a new one bound.
    pub handoff: Option<PathBuf>,
}

pub struct ServerHandle {
    pub core_tx: mpsc::Sender<CoreMsg>,
    pub socket_path: PathBuf,
    /// The model as of the end of the core's last batch. The core writes it; everyone else
    /// clones what they need out of it, so no reader ever holds the core's own state.
    pub snapshot: Arc<Mutex<Model>>,
    /// Each live pane's emulator size, which is what its program believes its screen is.
    /// The Model does not carry it - a pane's size lives in its runtime, not in the state
    /// that persists - so it is published beside the model rather than inside it. Written
    /// just before `snapshot` in the same batch, so a pane visible in the model always has
    /// a size here.
    pub pane_sizes: Arc<Mutex<HashMap<PaneId, Size>>>,
    /// Every fact the core currently holds, published beside `snapshot` for the same
    /// reason: the harness (and, later, a control API method) reads it rather than
    /// reaching into the core task, which owns all mutable state.
    pub facts: Arc<Mutex<HashMap<FactKey, Fact>>>,
    core: tokio::task::JoinHandle<Option<socket::Acceptor>>,
    persist: tokio::task::JoinHandle<()>,
    tick: tokio::task::JoinHandle<()>,
    animation: tokio::task::JoinHandle<()>,
}

impl ServerHandle {
    /// Persists, closes the PTYs, removes the socket. Returns once `state.json` is written.
    pub async fn stop(self) {
        let _ = self.core_tx.send(CoreMsg::Shutdown).await;
        // Still accepting until the file is gone, so no second server can bind the path in
        // between and lose its file to the removal below.
        let acceptor = self.core.await.ok().flatten();
        let _ = self.persist.await;
        self.tick.abort();
        self.animation.abort();
        let _ = std::fs::remove_file(&self.socket_path);
        drop(acceptor);
    }

    /// Waits for a server that has handed itself over to finish (decision 0046). Its panes,
    /// its listener and its socket file belong to the new server, so nothing is closed or
    /// removed here. Only a test sees this: a real handover replaces the process.
    pub async fn handed_over(self) {
        let _ = self.core.await;
        let _ = self.persist.await;
        self.tick.abort();
        self.animation.abort();
    }
}

pub struct Server;

impl Server {
    pub async fn start(opts: ServerOptions) -> anyhow::Result<ServerHandle> {
        std::fs::create_dir_all(&opts.state_dir)
            .with_context(|| format!("create {}", opts.state_dir.display()))?;
        let (core_tx, core_rx) = mpsc::channel::<CoreMsg>(1024);
        let (persist_tx, persist_rx) = mpsc::channel(64);
        let state_file = opts.state_dir.join("state.json");
        // Read before anything else runs, so a handover this build cannot read stops the start
        // before a single pane is touched.
        let handoff = match &opts.handoff {
            Some(path) => Some(upgrade::read(path)?),
            None => None,
        };
        let persist = tokio::spawn(persist::spawn(state_file.clone(), persist_rx));
        let socket_path = opts.socket_path.clone();
        let handoff_path = opts.handoff.clone();
        let snapshot = Arc::new(Mutex::new(Model::new(opts.deps.id_seed)));
        let pane_sizes = Arc::new(Mutex::new(HashMap::new()));
        let facts = Arc::new(Mutex::new(HashMap::new()));
        let listener = match &handoff {
            // Safe: the descriptor crossed the exec open, and nothing else in this process
            // owns it.
            Some(h) => {
                use std::os::unix::io::FromRawFd;
                pane::set_cloexec(h.listener, true)
                    .context("mark the handed over socket close-on-exec")?;
                unsafe { std::os::unix::net::UnixListener::from_raw_fd(h.listener) }
            }
            None => socket::bind(&socket_path)?,
        };
        let mut core = Core::new(
            opts,
            core_tx.clone(),
            persist_tx,
            &state_file,
            snapshot.clone(),
            pane_sizes.clone(),
            facts.clone(),
            handoff.map(|h| {
                let dir = handoff_path
                    .as_deref()
                    .and_then(Path::parent)
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                (h, dir)
            }),
        )?;
        core.serve(socket::serve(listener, core_tx.clone())?);
        // What it held is adopted now, and a screen file holds what a pane showed.
        if let Some(dir) = handoff_path.as_deref().and_then(Path::parent) {
            if let Err(e) = std::fs::remove_dir_all(dir) {
                tracing::warn!(
                    "the handover at {} could not be removed: {e}",
                    dir.display()
                );
            }
        }
        let tick_tx = core_tx.clone();
        let tick = tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(1));
            loop {
                interval.tick().await;
                if tick_tx.send(CoreMsg::Tick).await.is_err() {
                    break;
                }
            }
        });
        // The working glyph, one tick every 70 ms. It runs from here to shutdown whether or
        // not anything is working: the core is what decides that, so there is no timer to
        // start and stop and no state about it to get wrong (M3 plan assumption 35). A tick
        // the core was too busy to take is skipped rather than queued, so a server that falls
        // behind resumes the animation instead of replaying the frames it missed.
        let animation_tx = core_tx.clone();
        let animation = tokio::spawn(async move {
            let mut interval = tokio::time::interval(crate::agents::labels::ANIMATION_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                interval.tick().await;
                if animation_tx.send(CoreMsg::AnimationTick).await.is_err() {
                    break;
                }
            }
        });
        let core = tokio::spawn(core.run(core_rx));
        Ok(ServerHandle {
            core_tx,
            socket_path,
            snapshot,
            pane_sizes,
            facts,
            core,
            persist,
            tick,
            animation,
        })
    }
}
