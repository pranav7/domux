//! The headless harness: an in-process server on a temp socket plus clients that speak the
//! attach protocol and keep a buffer. Frames render in the golden format of
//! `domux_term::Grid::to_text` so a failing test prints a picture.

use crate::command::FakeRunner;
use crate::core::CoreMsg;
use crate::machine::spawn::FakeLinkSpawner;
use crate::pane::{FakeSpawner, PtySpawner, RealSpawner};
use crate::process::{FakeInspector, ForegroundProcess, ProcessInspector};
use crate::{load_config, CoreDeps, LoadedConfig, Server, ServerHandle, ServerOptions};
use domux_core::api::{AgentInfo, AgentListResult, AgentReportResult, ApiError, Request, Response};
use domux_core::config::Config;
use domux_core::facts::{Fact, FactKey};
use domux_core::ids::{ClientId, PaneId, TabId, WorkspaceId};
use domux_core::keymap::{KeyName, Keymap};
use domux_core::model::agent::Agent;
use domux_core::model::{AgentKind, ClientView, Focus, Model, TextInput};
use domux_core::proto::{
    encode, Capabilities, ClientMsg, CursorState, Decoder, FrameDiff, Hello, ServerMsg, WireColor,
    PROTOCOL_VERSION,
};
use domux_core::theme::{Desktop, TerminalColors};
use domux_term::{
    Attrs, Cell, Color, Cursor, CursorShape, Grid, Key, KeyAction, KeyEvent, Mods, MouseAction,
    MouseButton, MouseEvent, Rgb, Size,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color as RColor, Modifier};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

/// How long the harness waits for the server to reach a state it asked for. Long enough
/// that a loaded machine does not fail the test, short enough that a hang is a failure with
/// a message rather than a stuck CI job.
const SETTLE: Duration = Duration::from_secs(5);

/// Runs `f` on its own thread and fails, rather than hanging, when it does not finish inside
/// `limit`. `what` names the call in the failure.
///
/// For the synchronous tests whose regression is a hang and not a wrong answer: a test binary
/// has no way to report "this never finished", so a lost bound would stall the whole suite
/// silently instead of failing one test. The same reasoning as the outer `tokio::time::timeout`
/// around `wait_for_fact` in `tests/facts_harness.rs`, for code that is not async.
///
/// A thread that outlives its limit is left running: joining it is the hang this avoids. The
/// test harness ends the process when the run is over.
pub fn finishes_within<T: Send + 'static>(
    limit: Duration,
    what: &str,
    f: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    match rx.recv_timeout(limit) {
        Ok(value) => value,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            panic!("{what} did not finish within {limit:?}")
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => panic!("{what} panicked"),
    }
}

pub struct HarnessOptions {
    pub config: Config,
    pub cols: u16,
    pub rows: u16,
    /// Real shells through portable-pty. Default false: the fake spawner, no processes.
    pub real_ptys: bool,
    /// Reuse a state directory, for resume tests. Default: a fresh temp directory.
    pub state_dir: Option<PathBuf>,
    pub project_root: Option<PathBuf>,
    /// Whether a server with no projects registers `project_root` when it starts. Default
    /// true; false is the server `domux link` starts (`server run --no-seed`, decision 0072),
    /// which holds no project, so the harness attaches no first client to it.
    pub seed: bool,
    /// What the fake inspector reports as every pane's foreground command. Default `sh`.
    pub foreground: Option<String>,
    /// Who observes the facts. Default empty, matching `ServerOptions.providers`: a test
    /// asks for a provider by name here rather than shelling out to git or `gh` by default.
    pub providers: Vec<Arc<dyn crate::facts::FactProvider>>,
    /// The operating system the server believes it is on. Default `macos`, so a test that
    /// says nothing gets the same answers on every machine the suite runs on.
    pub platform: Option<&'static str>,
    /// The runner every command goes through. Default: a fresh one. A test that has to set a
    /// program up before the server starts builds its own and passes it here.
    pub runner: Option<Arc<FakeRunner>>,
    /// Every client drawn in this theme rather than the config's (`ServerOptions.theme`).
    /// Default `None`. The probe test sets it; nothing else does.
    pub theme: Option<domux_core::theme::Theme>,
    /// How links to machines start. Default: a fresh fake, which reaches no host until a test
    /// routes one.
    pub links: Option<Arc<FakeLinkSpawner>>,
}

impl HarnessOptions {
    pub fn new(config: Config, cols: u16, rows: u16) -> HarnessOptions {
        HarnessOptions {
            config,
            cols,
            rows,
            real_ptys: false,
            state_dir: None,
            project_root: None,
            seed: true,
            foreground: None,
            providers: Vec::new(),
            platform: None,
            runner: None,
            theme: None,
            links: None,
        }
    }
}

/// A clock a test can move. It starts where `FixedClock` does, so every frame that has ever
/// asserted on `14:32` still reads it, and a test that needs time to pass says so.
pub struct MovableClock(std::sync::Mutex<chrono::DateTime<chrono::Local>>);

impl MovableClock {
    pub fn at(s: &str) -> MovableClock {
        MovableClock(std::sync::Mutex::new(crate::FixedClock::at(s).0))
    }

    pub fn advance(&self, by: Duration) {
        let mut now = self.0.lock().unwrap();
        *now += chrono::Duration::from_std(by).expect("a sane step");
    }
}

impl crate::Clock for MovableClock {
    fn now(&self) -> chrono::DateTime<chrono::Local> {
        *self.0.lock().unwrap()
    }
}

struct HeadlessClient {
    writer: tokio::net::unix::OwnedWriteHalf,
    rx: mpsc::Receiver<ServerMsg>,
    buffer: Buffer,
    cursor: Option<CursorState>,
    clipboard: Vec<String>,
    /// Every `ClipboardFromPane` the server sent, in order: a program's writes, apart from
    /// copy mode's.
    pane_clipboard: Vec<String>,
    detached: Option<String>,
    bells: usize,
    /// Every `FollowColors` the server sent, in order.
    follow_colors: Vec<bool>,
    /// Every `TakesImages` the server sent, in order.
    takes_images: Vec<bool>,
}

/// An opener that opens nothing and remembers what it was handed (MUX-13), so a test can
/// assert on the link without a browser arriving on the author's screen.
#[derive(Default)]
pub struct RecordingOpener {
    opened: std::sync::Mutex<Vec<String>>,
    /// What every call answers from now on. `None` is success.
    refuses_with: std::sync::Mutex<Option<String>>,
}

impl RecordingOpener {
    /// Every target handed over, in order.
    pub fn opened(&self) -> Vec<String> {
        self.opened.lock().unwrap().clone()
    }

    /// Makes every call from here on fail with `reason`, for a test about what the reader is
    /// told when the desktop will not open something.
    pub fn refuse_with(&self, reason: &str) {
        *self.refuses_with.lock().unwrap() = Some(reason.to_string());
    }
}

impl crate::Opener for RecordingOpener {
    fn open(&self, target: &str) -> Result<(), String> {
        self.opened.lock().unwrap().push(target.to_string());
        match self.refuses_with.lock().unwrap().clone() {
            Some(reason) => Err(reason),
            None => Ok(()),
        }
    }
}

/// What `server.upgrade` would have replaced the process with, recorded rather than run
/// (decision 0046). Each call answers `Ok`, which the core reads as "this process is the new
/// server now", unless the test told it to fail.
#[derive(Default)]
pub struct FakeExec {
    calls: std::sync::Mutex<Vec<(PathBuf, PathBuf)>>,
    fails_with: std::sync::Mutex<Option<String>>,
}

impl FakeExec {
    /// Every binary and handover the core asked to exec, in order.
    pub fn calls(&self) -> Vec<(PathBuf, PathBuf)> {
        self.calls.lock().unwrap().clone()
    }

    /// Makes every exec from here on fail with `reason`, the way a binary that cannot run does.
    pub fn fail_with(&self, reason: &str) {
        *self.fails_with.lock().unwrap() = Some(reason.to_string());
    }
}

impl crate::upgrade::Exec for FakeExec {
    fn exec(&self, binary: &Path, handoff: &Path) -> std::io::Result<()> {
        self.calls
            .lock()
            .unwrap()
            .push((binary.to_path_buf(), handoff.to_path_buf()));
        match self.fails_with.lock().unwrap().clone() {
            Some(reason) => Err(std::io::Error::other(reason)),
            None => Ok(()),
        }
    }
}

pub struct Harness {
    /// The first attached client.
    pub client: ClientId,
    server: Option<ServerHandle>,
    clients: HashMap<ClientId, HeadlessClient>,
    pub spawner: Option<Arc<FakeSpawner>>,
    pub inspector: Arc<FakeInspector>,
    /// What a link was handed to. It opens nothing, so no test puts a browser on the screen.
    pub opener: Arc<RecordingOpener>,
    /// What every command was asked to run. It runs nothing, so no test holds this machine
    /// awake, kills a process or asks for a password.
    pub runner: Arc<FakeRunner>,
    /// The server's clock, which a test moves when it is waiting for time to pass.
    pub clock: Arc<MovableClock>,
    /// What an upgrade would have run. It runs nothing: `Harness::upgrade` starts the server
    /// the upgrade hands over to in this process instead.
    pub exec: Arc<FakeExec>,
    /// How links to machines start. No ssh runs: a host reaches what the test routed it to.
    pub links: Arc<FakeLinkSpawner>,
    /// The handover the next server start takes over from.
    handoff: Option<PathBuf>,
    _tmp: tempfile::TempDir,
    /// Temp directories the harness made on a caller's behalf, kept alive until it drops:
    /// `git_project` hands back a path inside one, and a caller that had to bind the temp
    /// directory itself would be one `let _` away from a repository deleted mid-test.
    kept: Vec<tempfile::TempDir>,
    state_dir: PathBuf,
    project_root: PathBuf,
    /// The home directory the server reads a path that starts with `~` against (decision 0072).
    home: PathBuf,
    seed: bool,
    socket: PathBuf,
    config: Config,
    cols: u16,
    rows: u16,
    providers: Vec<Arc<dyn crate::facts::FactProvider>>,
    platform: &'static str,
    /// The next process id `set_foreground_for` hands out. Counts up from `FIRST_FAKE_PID` so
    /// every process a test puts in a foreground has its own, and the numbers a failure
    /// prints are the same every run.
    next_pid: u32,
    theme: Option<domux_core::theme::Theme>,
}

/// What the harness's own clients say they can do: truecolor and OSC 52, and no colours.
fn harness_caps() -> Capabilities {
    Capabilities {
        truecolor: true,
        osc52: true,
        ..Default::default()
    }
}

/// Builds a terminal's answers from hex values, so a constant reads like the theme file it
/// came from.
const fn answers(bg: u32, fg: u32, palette: [u32; 16]) -> TerminalColors {
    const fn rgb(v: u32) -> Option<Rgb> {
        Some(Rgb {
            r: (v >> 16) as u8,
            g: (v >> 8) as u8,
            b: v as u8,
        })
    }
    let mut slots = [None; 16];
    let mut i = 0;
    while i < 16 {
        slots[i] = rgb(palette[i]);
        i += 1;
    }
    TerminalColors {
        fg: rgb(fg),
        bg: rgb(bg),
        palette: slots,
    }
}

/// What a terminal drawing Omarchy's Ristretto theme answers: its background, foreground and
/// the 16 palette slots, from the theme's own files.
pub const RISTRETTO: TerminalColors = answers(
    0x2c2525,
    0xe6d9db,
    [
        0x2c2525, 0xfd6883, 0xadda78, 0xf9cc6c, 0xf38d70, 0xa8a9eb, 0x85dacc, 0xe6d9db, 0x72696a,
        0xff8297, 0xc8e292, 0xfcd675, 0xf8a788, 0xbebffd, 0x9bf1e1, 0xe6d9db,
    ],
);

/// Omarchy's Catppuccin Latte, a light theme.
pub const CATPPUCCIN_LATTE: TerminalColors = answers(
    0xeff1f5,
    0x4c4f69,
    [
        0xeff1f5, 0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0x4c4f69, 0xacb0be,
        0xd20f39, 0x40a02b, 0xdf8e1d, 0x1e66f5, 0xea76cb, 0x179299, 0x4c4f69,
    ],
);

/// Omarchy's Vantablack: black and white, with a grey in every palette slot.
pub const VANTABLACK: TerminalColors = answers(
    0x000000,
    0xffffff,
    [
        0x000000, 0xa4a4a4, 0xb6b6b6, 0xcecece, 0x8d8d8d, 0x9b9b9b, 0xb0b0b0, 0xffffff, 0x7a7a7a,
        0xa4a4a4, 0xb6b6b6, 0xcecece, 0x8d8d8d, 0x9b9b9b, 0xb0b0b0, 0xffffff,
    ],
);

/// Where `Harness::set_foreground_for` starts numbering. Clear of the pid the harness gives
/// every pane's default `sh`, and clear of the low numbers a real system uses.
const FIRST_FAKE_PID: u32 = 5000;

impl Harness {
    pub async fn start(config: Config, cols: u16, rows: u16) -> Harness {
        Harness::start_with(HarnessOptions::new(config, cols, rows)).await
    }

    pub async fn start_with(opts: HarnessOptions) -> Harness {
        let tmp = tempfile::tempdir().expect("temp dir");
        let state_dir = opts
            .state_dir
            .clone()
            .unwrap_or_else(|| tmp.path().join("state"));
        let project_root = opts
            .project_root
            .clone()
            .unwrap_or_else(|| tmp.path().join("proj"));
        std::fs::create_dir_all(&project_root).unwrap();
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let socket = tmp.path().join(domux_core::names::SOCKET_FILE_NAME);
        let inspector = Arc::new(FakeInspector::default());
        inspector.set(
            Some(ForegroundProcess {
                pid: 1,
                name: opts.foreground.clone().unwrap_or_else(|| "sh".into()),
            }),
            None,
        );
        let mut config = opts.config.clone();
        if opts.real_ptys && config.terminal.shell.is_none() {
            config.terminal.shell = Some("/bin/sh".into());
        }
        let spawner: Option<Arc<FakeSpawner>> = if opts.real_ptys {
            None
        } else {
            Some(Arc::new(FakeSpawner::default()))
        };
        let mut h = Harness {
            client: ClientId("c_0000".into()),
            server: None,
            clients: HashMap::new(),
            spawner,
            inspector,
            opener: Arc::new(RecordingOpener::default()),
            runner: opts.runner.clone().unwrap_or_default(),
            clock: Arc::new(MovableClock::at("2026-09-04T14:32:00")),
            exec: Arc::new(FakeExec::default()),
            links: opts.links.clone().unwrap_or_default(),
            handoff: None,
            _tmp: tmp,
            kept: Vec::new(),
            state_dir,
            project_root,
            home,
            seed: opts.seed,
            socket,
            config,
            cols: opts.cols,
            rows: opts.rows,
            providers: opts.providers,
            platform: opts.platform.unwrap_or("macos"),
            next_pid: FIRST_FAKE_PID,
            theme: opts.theme,
        };
        h.start_server().await;
        if opts.seed {
            h.client = h.attach(opts.cols, opts.rows).await;
        }
        h
    }

    async fn start_server(&mut self) {
        let spawner: Arc<dyn PtySpawner> = match &self.spawner {
            Some(fake) => fake.clone(),
            None => Arc::new(RealSpawner),
        };
        let inspector: Arc<dyn ProcessInspector> = self.inspector.clone();
        let config_path = self.state_dir.join("domux.toml");
        let mut loaded: LoadedConfig = load_config(&config_path);
        if loaded.error.is_none() && !config_path.exists() {
            loaded.config = self.config.clone();
            loaded.keymap = Keymap::from_config(&self.config.keys)
                .expect("test config keymap")
                .0;
            // The options' config names its theme the way a file would, from `themes/`.
            let (themes, warnings) = crate::load_themes(&config_path, &self.config);
            loaded.warnings.extend(warnings);
            loaded.theme_unused = themes.is_none();
            loaded.themes = themes.unwrap_or_default();
        }
        let opts = ServerOptions {
            socket_path: self.socket.clone(),
            state_dir: self.state_dir.clone(),
            config: loaded,
            project_root: self.seed.then(|| self.project_root.clone()),
            providers: self.providers.clone(),
            theme: self.theme.clone(),
            handoff: self.handoff.take(),
            deps: CoreDeps {
                spawner,
                inspector,
                clock: self.clock.clone(),
                opener: self.opener.clone(),
                runner: self.runner.clone(),
                exec: self.exec.clone(),
                id_seed: 7,
                platform: self.platform.into(),
                links: self.links.clone(),
                home: Some(self.home.clone()),
            },
        };
        self.server = Some(Server::start(opts).await.expect("server starts"));
    }

    /// Moves the server's clock on. What is drawn for a length of time - a toast - goes away
    /// on the tick after the clock passes it, so a test asks for the frame after this.
    pub fn advance(&self, by: Duration) {
        self.clock.advance(by);
    }

    /// Runs one tick now rather than waiting up to a second for the next, and returns once the
    /// core has handled it.
    pub async fn tick(&mut self) {
        let core_tx = self.server.as_ref().expect("server").core_tx.clone();
        core_tx
            .send(CoreMsg::Tick)
            .await
            .expect("the core is running");
        // The core handles its messages in order, so the answer to this comes after the tick.
        self.api("server.info", serde_json::json!({}))
            .await
            .expect("server.info");
    }

    /// Routes `host` to `machine`'s socket and adds it as a machine of this server, which
    /// answers once the link is live (decision 0069).
    pub async fn link_to(&mut self, machine: &Harness, host: &str) {
        self.links.route(host, machine.socket_path().to_path_buf());
        if let Err(e) = self
            .api("machine.add", serde_json::json!({ "host": host }))
            .await
        {
            panic!("machine.add {host} was refused: {}", e.message);
        }
    }

    /// This client's screen with its styles, for a test about a colour. `frame` is the text
    /// of the same buffer.
    pub fn buffer(&self, client: &ClientId) -> Buffer {
        self.clients
            .get(client)
            .expect("known client")
            .buffer
            .clone()
    }

    /// Writes a config file into the harness state dir and reloads. For config tests.
    pub fn config_path(&self) -> PathBuf {
        self.state_dir.join("domux.toml")
    }

    /// Writes `themes/<name>.toml` beside `config_path`, where the server looks for a theme
    /// file. It is read at the next start or `config.reload`, the same as the config.
    pub fn write_theme(&self, name: &str, text: &str) {
        let dir = self.state_dir.join(domux_core::names::THEMES_DIR_NAME);
        std::fs::create_dir_all(&dir).expect("themes directory");
        std::fs::write(dir.join(format!("{name}.toml")), text).expect("theme file");
    }

    pub async fn attach(&mut self, cols: u16, rows: u16) -> ClientId {
        match self
            .try_attach(cols, rows, harness_caps(), Desktop::Unknown)
            .await
        {
            Ok(id) => id,
            Err(reason) => panic!("refused: {reason}"),
        }
    }

    /// Why the server would not take a client. For a test about a server with nothing to
    /// seat one on, where the refusal is the behaviour rather than a failure.
    pub async fn attach_refusal(&mut self, cols: u16, rows: u16) -> String {
        match self
            .try_attach(cols, rows, harness_caps(), Desktop::Unknown)
            .await
        {
            Ok(id) => panic!("the server attached client {id} rather than refusing"),
            Err(reason) => reason,
        }
    }

    /// A client on a terminal of its own: the capabilities it says it has, which carry the
    /// colours it answered, and the desktop it runs on. `attach` is this with a terminal that
    /// answered no colours on a desktop it does not know.
    pub async fn attach_with(
        &mut self,
        cols: u16,
        rows: u16,
        caps: Capabilities,
        desktop: Desktop,
    ) -> ClientId {
        match self.try_attach(cols, rows, caps, desktop).await {
            Ok(id) => id,
            Err(reason) => panic!("refused: {reason}"),
        }
    }

    async fn try_attach(
        &mut self,
        cols: u16,
        rows: u16,
        caps: Capabilities,
        desktop: Desktop,
    ) -> Result<ClientId, String> {
        let stream = UnixStream::connect(&self.socket).await.expect("connect");
        let (mut reader, mut writer) = stream.into_split();
        let hello = ClientMsg::Hello(Hello {
            version: domux_core::VERSION.into(),
            protocol: PROTOCOL_VERSION,
            cols,
            rows,
            caps,
            desktop,
        });
        writer.write_all(&encode(&hello).unwrap()).await.unwrap();
        let (tx, rx) = mpsc::channel(1024);
        tokio::spawn(async move {
            let mut dec = Decoder::default();
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                while let Ok(Some(msg)) = dec.next::<ServerMsg>() {
                    if tx.send(msg).await.is_err() {
                        return;
                    }
                }
                match reader.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => dec.push(&buf[..n]),
                }
            }
        });
        let mut client = HeadlessClient {
            writer,
            rx,
            buffer: Buffer::empty(Rect::new(0, 0, cols, rows)),
            cursor: None,
            clipboard: Vec::new(),
            pane_clipboard: Vec::new(),
            detached: None,
            bells: 0,
            follow_colors: Vec::new(),
            takes_images: Vec::new(),
        };
        let id = match tokio::time::timeout(SETTLE, client.rx.recv())
            .await
            .expect("welcome in time")
            .expect("open")
        {
            ServerMsg::Welcome { client, .. } => client,
            ServerMsg::Refused { reason } => return Err(reason),
            other => panic!("unexpected first message {other:?}"),
        };
        self.clients.insert(id.clone(), client);
        // The welcome is sent while the core is still handling the attach, so it can reach
        // here before the core finishes the batch and publishes the model. Every caller
        // that asks the harness about this client - `focused_pane`, `current_tab` - reads
        // that snapshot, so hand back a client the model already holds rather than one that
        // is a scheduling accident away from being there.
        self.settle_until(
            |m| m.client(&id).is_some(),
            "the model never held the new client",
        )
        .await;
        Ok(id)
    }

    /// Waits until the published model satisfies `ready`, or panics after `SETTLE`.
    async fn settle_until(&self, ready: impl Fn(&Model) -> bool, what: &str) {
        let deadline = tokio::time::Instant::now() + SETTLE;
        loop {
            if ready(&self.model()) {
                return;
            }
            assert!(tokio::time::Instant::now() < deadline, "{what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn send(&mut self, client: &ClientId, msg: ClientMsg) {
        let c = self.clients.get_mut(client).expect("known client");
        c.writer
            .write_all(&encode(&msg).unwrap())
            .await
            .expect("send");
    }

    /// The terminal's colours changed: what a client following a desktop theme sends.
    pub async fn send_colors(&mut self, client: ClientId, colors: TerminalColors) {
        self.send(&client, ClientMsg::Colors(colors)).await;
    }

    /// Every `FollowColors` the server has sent this client, in order.
    pub async fn follow_colors(&mut self, client: ClientId) -> Vec<bool> {
        self.pump(&client, Duration::from_millis(50)).await;
        self.clients[&client].follow_colors.clone()
    }

    /// Every `TakesImages` the server has sent this client, in order.
    pub async fn takes_images(&mut self, client: ClientId) -> Vec<bool> {
        self.pump(&client, Duration::from_millis(50)).await;
        self.clients[&client].takes_images.clone()
    }

    /// Images pasted with ctrl+v: what a client the server told `TakesImages(true)` sends when
    /// its clipboard holds an image (decision 0074).
    pub async fn paste_images(&mut self, client: ClientId, images: Vec<domux_core::image::Image>) {
        self.send(
            &client,
            ClientMsg::PasteImages {
                images,
                instead: domux_core::proto::PasteInstead::Key(KeyEvent {
                    key: Key::Char('v'),
                    mods: Mods::CTRL,
                    action: KeyAction::Press,
                }),
            },
        )
        .await;
    }

    /// A key by its config name: `C-s`, `s`, `Enter`, `Esc`, `S-Left`.
    pub async fn key(&mut self, client: ClientId, key: &str) {
        let name = KeyName::parse(key).unwrap_or_else(|e| panic!("{key}: {e}"));
        let mut mods = name.mods;
        if let Key::Char(c) = name.key {
            if c.is_uppercase() {
                mods |= Mods::SHIFT;
            }
        }
        self.send(
            &client,
            ClientMsg::Key(KeyEvent {
                key: name.key,
                mods,
                action: KeyAction::Press,
            }),
        )
        .await;
    }

    /// A key let go of, by its config name: what a client whose terminal reports releases sends
    /// after the press.
    pub async fn key_release(&mut self, client: ClientId, key: &str) {
        let name = KeyName::parse(key).unwrap_or_else(|e| panic!("{key}: {e}"));
        self.send(
            &client,
            ClientMsg::Key(KeyEvent {
                key: name.key,
                mods: name.mods,
                action: KeyAction::Release,
            }),
        )
        .await;
    }

    pub async fn type_text(&mut self, client: ClientId, text: &str) {
        for ch in text.chars() {
            let mods = if ch.is_uppercase() {
                Mods::SHIFT
            } else {
                Mods::empty()
            };
            self.send(
                &client,
                ClientMsg::Key(KeyEvent {
                    key: Key::Char(ch),
                    mods,
                    action: KeyAction::Press,
                }),
            )
            .await;
        }
    }

    /// The reader pressed or let go of the super key, cmd on macOS: what a client that can
    /// tell sends (decision record 0065).
    pub async fn super_held(&mut self, client: ClientId, held: bool) {
        self.send(&client, ClientMsg::SuperHeld(held)).await;
    }

    /// A line the client found for its hint row, such as a terminal that keeps cmd and a number
    /// (decision record 0066).
    pub async fn notice(&mut self, client: ClientId, text: &str) {
        self.send(&client, ClientMsg::Notice(text.to_string()))
            .await;
    }

    /// The client's terminal gained or lost the focus.
    pub async fn focus(&mut self, client: ClientId, focused: bool) {
        self.send(&client, ClientMsg::Focus(focused)).await;
    }

    pub async fn paste(&mut self, client: ClientId, text: &str) {
        self.send(&client, ClientMsg::Paste(text.to_string())).await;
    }

    pub async fn scroll(&mut self, client: ClientId, column: u16, row: u16, lines: i16) {
        self.send(&client, ClientMsg::Scroll { column, row, lines })
            .await;
    }

    /// One left button event at a screen cell. `count` is which press of a repeated click this
    /// is, which the client counts and the server is told: 1, 2 for a double, 3 for a triple.
    pub async fn mouse(
        &mut self,
        client: ClientId,
        action: MouseAction,
        column: u16,
        row: u16,
        count: u8,
    ) {
        self.button(client, MouseButton::Left, action, column, row, count)
            .await;
    }

    /// One event of any button at a screen cell, for the tests about the other two.
    pub async fn button(
        &mut self,
        client: ClientId,
        button: MouseButton,
        action: MouseAction,
        column: u16,
        row: u16,
        count: u8,
    ) {
        self.send(
            &client,
            ClientMsg::Mouse {
                event: MouseEvent {
                    button,
                    action,
                    mods: Mods::empty(),
                    row,
                    col: column,
                },
                count,
            },
        )
        .await;
    }

    /// A whole drag: press at the first cell, drag to the second, release there.
    pub async fn drag(&mut self, client: ClientId, from: (u16, u16), to: (u16, u16)) {
        self.mouse(client.clone(), MouseAction::Press, from.0, from.1, 1)
            .await;
        self.mouse(client.clone(), MouseAction::Drag, to.0, to.1, 1)
            .await;
        self.mouse(client, MouseAction::Release, to.0, to.1, 1)
            .await;
    }

    pub async fn resize(&mut self, client: ClientId, cols: u16, rows: u16) {
        self.clients.get_mut(&client).unwrap().buffer = Buffer::empty(Rect::new(0, 0, cols, rows));
        self.send(&client, ClientMsg::Resize { cols, rows }).await;
    }

    pub async fn detach(&mut self, client: ClientId) {
        self.send(&client, ClientMsg::Detach).await;
    }

    /// One hook payload from `pane`, the way the agent report subcommand posts it.
    /// One hook payload from `pane`, through the handler the report subcommand reaches.
    ///
    /// It opens the session first when the payload names one domux is not tracking, because a
    /// hook from a session domux never saw the start of makes no record at all (decision
    /// record 0030). A test that wants that rule reports a `SessionStart` of its own, or names
    /// no session; every other test is about what happens once an agent is running.
    pub async fn report(
        &mut self,
        pane: PaneId,
        kind: AgentKind,
        payload: &str,
    ) -> AgentReportResult {
        let payload = serde_json::from_str::<Value>(payload)
            .unwrap_or_else(|_| Value::String(payload.into()));
        let event = payload.get("hook_event_name").and_then(Value::as_str);
        let session = payload.get("session_id").and_then(Value::as_str);
        if let (Some(event), Some(session)) = (event, session) {
            let known = self
                .model()
                .agents
                .iter()
                .any(|a| a.session_id.as_deref() == Some(session));
            if event != "SessionStart" && !known {
                let open = serde_json::json!({
                    "hook_event_name": "SessionStart", "session_id": session,
                });
                self.api(
                    "agent.report",
                    serde_json::json!({"pane": pane, "kind": kind, "payload": open}),
                )
                .await
                .expect("agent.report");
            }
        }
        let value = self
            .api(
                "agent.report",
                serde_json::json!({"pane": pane, "kind": kind, "payload": payload}),
            )
            .await
            .expect("agent.report");
        serde_json::from_value(value).expect("AgentReportResult")
    }

    /// One hook payload with nothing added, for the two tests that are about a hook landing on
    /// no record at all.
    pub async fn report_raw(
        &mut self,
        pane: PaneId,
        kind: AgentKind,
        payload: &str,
    ) -> AgentReportResult {
        let payload = serde_json::from_str::<Value>(payload)
            .unwrap_or_else(|_| Value::String(payload.into()));
        let value = self
            .api(
                "agent.report",
                serde_json::json!({"pane": pane, "kind": kind, "payload": payload}),
            )
            .await
            .expect("agent.report");
        serde_json::from_value(value).expect("AgentReportResult")
    }

    /// Every record in the interface's sort order.
    pub async fn agents(&mut self) -> Vec<AgentInfo> {
        let value = self
            .api("agent.list", serde_json::json!({}))
            .await
            .expect("agent.list");
        serde_json::from_value::<AgentListResult>(value)
            .expect("AgentListResult")
            .agents
    }

    /// One control API call over a fresh connection.
    pub async fn api(&mut self, method: &str, params: Value) -> Result<Value, ApiError> {
        let s = UnixStream::connect(&self.socket).await.expect("connect");
        let (r, mut w) = s.into_split();
        let req = Request {
            id: Value::from(1),
            method: method.into(),
            params,
        };
        w.write_all(format!("{}\n", serde_json::to_string(&req).unwrap()).as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        // Bounded: a call the server never answers must fail with the method's name, not
        // hang until CI's own timeout kills the job and says nothing.
        tokio::time::timeout(SETTLE, BufReader::new(r).read_line(&mut line))
            .await
            .unwrap_or_else(|_| panic!("{method} was not answered within {SETTLE:?}"))
            .unwrap();
        let resp: Response = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"));
        match (resp.result, resp.error) {
            (Some(v), None) => Ok(v),
            (None, Some(e)) => Err(e),
            other => panic!("malformed response {other:?}"),
        }
    }

    /// Applies every message the server has sent so far, waiting 50 ms for more after the
    /// last one, then renders the client's buffer as text.
    pub async fn frame(&mut self, client: ClientId) -> String {
        self.pump(&client, Duration::from_millis(50)).await;
        self.render(&client)
    }

    async fn pump(&mut self, client: &ClientId, quiet: Duration) {
        let c = self.clients.get_mut(client).expect("known client");
        // Ends on the quiet window elapsing (`Err`) or the stream closing (`Ok(None)`).
        while let Ok(Some(msg)) = tokio::time::timeout(quiet, c.rx.recv()).await {
            apply(c, msg);
        }
    }

    fn render(&self, client: &ClientId) -> String {
        let c = self.clients.get(client).expect("known client");
        let mut grid = Grid::new(Size {
            cols: c.buffer.area.width,
            rows: c.buffer.area.height,
        });
        for (i, cell) in c.buffer.content.iter().enumerate() {
            let (x, y) = c.buffer.pos_of(i);
            let out: &mut Cell = grid.cell_mut(y, x);
            out.text = cell.symbol().into();
            out.width = domux_core::text::display_width(cell.symbol()).clamp(0, 2) as u8;
            if cell.symbol().is_empty() {
                out.width = 0;
            }
            out.fg = from_rcolor(cell.fg);
            out.bg = from_rcolor(cell.bg);
            out.underline_color = if cell.underline_color == RColor::Reset {
                None
            } else {
                Some(from_rcolor(cell.underline_color))
            };
            out.attrs = attrs_from(cell.modifier);
        }
        // The cell after a wide glyph is its spacer: width 0 so `to_text` prints it once.
        for y in 0..c.buffer.area.height {
            for x in 0..c.buffer.area.width.saturating_sub(1) {
                if grid.cell(y, x).width == 2 {
                    let spacer = grid.cell_mut(y, x + 1);
                    spacer.width = 0;
                    spacer.text.clear();
                }
            }
        }
        let cursor = match &c.cursor {
            Some(cs) => Cursor {
                row: cs.y,
                col: cs.x,
                visible: true,
                shape: cs.shape,
                blink: cs.blink,
            },
            None => Cursor {
                visible: false,
                ..Cursor::default()
            },
        };
        grid.to_text(&cursor)
    }

    /// Polls `frame` until `pred` holds or `timeout` passes; panics with the last frame.
    pub async fn wait_for(
        &mut self,
        client: ClientId,
        pred: impl Fn(&str) -> bool,
        timeout: Duration,
    ) -> String {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let f = self.frame(client.clone()).await;
            if pred(&f) {
                return f;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!("condition not met within {timeout:?}; last frame:\n{f}");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// The model as of the last batch the core finished. Call `frame` first when the change
    /// you want to see was just requested.
    pub fn model(&self) -> Model {
        self.server
            .as_ref()
            .expect("server")
            .snapshot
            .lock()
            .unwrap()
            .clone()
    }

    /// The one record, once it says what the test is waiting for.
    ///
    /// What the tick answers takes a tick to arrive, and the recap and the session name are
    /// both read there now: a hook reads no transcript (decision record 0034). So a test that
    /// writes a transcript and sends a hook waits here rather than reading the model straight
    /// back.
    pub async fn wait_for_agent(
        &mut self,
        pred: impl Fn(&Agent) -> bool,
        timeout: Duration,
    ) -> Agent {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let m = self.model();
            assert_eq!(m.agents.len(), 1, "one record");
            let a = m.agents[0].clone();
            if pred(&a) {
                return a;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!("the record did not say it within {timeout:?}; it says: {a:?}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// The fact at `key` as of the last batch the core finished, published beside the model
    /// (see `ServerHandle::facts`). `None` when the fact is absent, whether because no
    /// provider has answered yet or because the last answer was absence.
    pub fn fact(&self, key: &FactKey) -> Option<Fact> {
        self.server
            .as_ref()
            .expect("server")
            .facts
            .lock()
            .unwrap()
            .get(key)
            .cloned()
    }

    /// Polls the published fact at `key` until `pred` holds, or panics after `timeout` with
    /// the last value seen. A fact takes at least one tick to arrive (Task 8's providers run
    /// off the core, on an interval), so a test that wants one waits for it here rather than
    /// sleeping a guessed-at duration and hoping the provider was faster.
    pub async fn wait_for_fact(
        &self,
        key: &FactKey,
        pred: impl Fn(Option<&Fact>) -> bool,
        timeout: Duration,
    ) -> Option<Fact> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let fact = self.fact(key);
            if pred(fact.as_ref()) {
                return fact;
            }
            if tokio::time::Instant::now() >= deadline {
                panic!("condition on {key} not met within {timeout:?}; last fact: {fact:?}");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub fn focused_pane(&self, client: ClientId) -> PaneId {
        let m = self.model();
        m.client_tab(&client)
            .map(|t| t.focused.clone())
            .expect("client has a tab")
    }

    /// A pane's emulator size: the screen its program believes it has, which is what the
    /// client used last on the tab gives it. Published beside the model after every batch,
    /// so call `frame` first when the resize you want to see was only just requested.
    pub fn pane_size(&self, pane: &PaneId) -> Size {
        self.server
            .as_ref()
            .expect("server")
            .pane_sizes
            .lock()
            .unwrap()
            .get(pane)
            .copied()
            .unwrap_or_else(|| panic!("no pane {pane}"))
    }

    /// Whether the server still holds a runtime for `pane`: its PTY and its emulator.
    /// Published beside the model, so call `frame` first when the change you want to see
    /// was only just requested. A pane whose record has gone but whose runtime has not is a
    /// process nothing will ever close.
    pub fn pane_is_running(&self, pane: &PaneId) -> bool {
        self.server
            .as_ref()
            .expect("server")
            .pane_sizes
            .lock()
            .unwrap()
            .contains_key(pane)
    }

    pub fn current_tab(&self, client: ClientId) -> TabId {
        self.model()
            .client(&client)
            .map(|c| c.tab.clone())
            .expect("client")
    }

    /// Types a command and Enter into a pane. Needs real PTYs.
    pub async fn spawn_in_pane(&mut self, pane: PaneId, command: &[&str]) {
        assert!(
            self.spawner.is_none(),
            "spawn_in_pane needs real PTYs: use Harness::start_with(HarnessOptions {{ real_ptys: true, .. }})"
        );
        let line = format!("{}\n", command.join(" "));
        self.api(
            "pane.send_text",
            serde_json::json!({"pane": pane.as_str(), "text": line}),
        )
        .await
        .expect("send_text");
    }

    /// Bytes as if the pane's program printed them. Works with fake and real PTYs.
    pub async fn feed_pane(&mut self, pane: PaneId, bytes: &[u8]) {
        self.core_tx()
            .send(CoreMsg::PaneOutput {
                pane,
                bytes: bytes.to_vec(),
            })
            .await
            .unwrap();
    }

    /// As if the pane's child exited.
    pub async fn exit_pane(&mut self, pane: PaneId, status: Option<i32>) {
        self.core_tx()
            .send(CoreMsg::PaneExited { pane, status })
            .await
            .unwrap();
    }

    /// Everything written to a fake pane's PTY: the bytes the program would have received.
    pub fn pane_input(&self, pane: &PaneId) -> Vec<u8> {
        self.spawner
            .as_ref()
            .expect("pane_input needs fake PTYs")
            .written(pane)
    }

    pub async fn clipboard(&mut self, client: ClientId) -> Vec<String> {
        self.pump(&client, Duration::from_millis(50)).await;
        self.clients[&client].clipboard.clone()
    }

    /// The texts programs in panes wrote to this client's clipboard (decision 0070).
    pub async fn pane_clipboard(&mut self, client: ClientId) -> Vec<String> {
        self.pump(&client, Duration::from_millis(50)).await;
        self.clients[&client].pane_clipboard.clone()
    }

    /// How many bells the server has rung at this client.
    pub async fn bells(&mut self, client: ClientId) -> usize {
        self.pump(&client, Duration::from_millis(50)).await;
        self.clients[&client].bells
    }

    pub async fn detached_reason(&mut self, client: ClientId) -> Option<String> {
        self.pump(&client, Duration::from_millis(50)).await;
        self.clients[&client].detached.clone()
    }

    pub fn set_foreground(&self, name: &str) {
        self.inspector.set(
            Some(ForegroundProcess {
                pid: 1,
                name: name.into(),
            }),
            None,
        );
    }

    /// Puts a process in front of one pane, or nothing, and answers with its process id. The
    /// fake inspector answers per PTY descriptor, so two panes can hold two agents.
    ///
    /// Every call is a new process id, as a new program in a pane is: a test that puts a tool
    /// in the foreground and then the agent back is describing three processes, not one.
    pub async fn set_foreground_for(&mut self, pane: &PaneId, name: Option<&str>) -> u32 {
        let fd = self
            .spawner
            .as_ref()
            .expect("set_foreground_for needs fake PTYs")
            .raw_fd(pane)
            .unwrap_or_else(|| panic!("pane {pane} has no PTY"));
        let pid = self.next_pid;
        self.next_pid += 1;
        self.inspector.set_for(
            fd,
            name.map(|n| ForegroundProcess {
                pid,
                name: n.into(),
            }),
            None,
        );
        pid
    }

    /// Puts a group of processes in front of one pane, the first in front and each one after
    /// it started by the one before, all in the same process group: `["bash", "mise", "codex"]`
    /// is an agent a user's wrapper started. Answers their process ids in the same order.
    pub async fn set_foreground_group_for(&mut self, pane: &PaneId, names: &[&str]) -> Vec<u32> {
        let leader = self.set_foreground_for(pane, names.first().copied()).await;
        let mut pids = vec![leader];
        for name in names.iter().skip(1) {
            let pid = self.next_pid;
            self.next_pid += 1;
            self.inspector
                .set_process(pid, name, Some(*pids.last().expect("the leader")));
            self.inspector.set_group(pid, leader);
            pids.push(pid);
        }
        let front = names.first().copied().unwrap_or_default();
        self.inspector.set_process(leader, front, None);
        self.inspector.set_group(leader, leader);
        pids
    }

    /// The processes above every control API call this harness makes from now on, nearest
    /// first: `["claude"]` is a hook its agent ran, and `["claude", "zsh", "claude"]` is a hook
    /// run by an agent that another agent started from its shell.
    ///
    /// The server reads the caller's process id from the socket. Every call this harness makes
    /// comes from the test process, so the chain starts at the test process.
    pub fn hooks_run_under(&mut self, names: &[&str]) {
        let chain: Vec<(&str, Option<u32>)> = names.iter().map(|name| (*name, None)).collect();
        self.hooks_run_under_processes(&chain);
    }

    /// The same chain, with the process id of an entry that has one. The agent the observer
    /// bound to a record is a process the test already named, and a hook that agent ran walks
    /// up through it; an entry with no id is a process of this chain's own.
    pub fn hooks_run_under_processes(&mut self, chain: &[(&str, Option<u32>)]) {
        let mut child = std::process::id();
        self.inspector.set_process(child, "domux", None);
        for (name, pid) in chain {
            let pid = pid.unwrap_or_else(|| {
                self.next_pid += 1;
                self.next_pid - 1
            });
            let child_name = self.inspector.name_of(child).unwrap_or_default();
            self.inspector.set_process(child, &child_name, Some(pid));
            self.inspector.set_process(pid, name, None);
            child = pid;
        }
    }

    /// The process is gone; the inspector says so from the next tick on.
    pub async fn kill_process(&mut self, pid: u32) {
        self.inspector.set_dead(pid);
    }

    /// The directory the server was started in, which is the project it seeded.
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// The home directory of the user the server runs as, as far as the server knows: a
    /// directory of the harness's own, so a test that registers `~/...` touches no real home.
    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn state_dir(&self) -> &Path {
        &self.state_dir
    }

    /// The socket this harness server listens on, for a test that drives a real client or
    /// the CLI through `DOMUX_SOCKET`.
    pub fn socket_path(&self) -> &Path {
        &self.socket
    }

    fn core_tx(&self) -> mpsc::Sender<CoreMsg> {
        self.server.as_ref().expect("server").core_tx.clone()
    }

    /// Registers a temporary git repository as a project and returns its root.
    ///
    /// The repository has an origin, one commit and `origin/HEAD` set, so
    /// `git::default_branch` resolves rather than falling back. The temp directory it lives
    /// in is kept by the harness, so a caller does not have to bind one to keep the
    /// repository alive for the length of the test.
    ///
    /// `git_project_with_two_slots` builds slots on top of this one.
    pub async fn git_project(&mut self, default_branch: &str) -> PathBuf {
        let (tmp, repo) = repo_with_origin(default_branch);
        self.kept.push(tmp);
        self.api(
            "project.add",
            serde_json::json!({ "path": repo.to_str().expect("a temp path is utf-8") }),
        )
        .await
        .expect("project.add");
        repo
    }

    /// A git project with two carried over slots, `workspace-1` and `workspace-2`: worktrees
    /// under `.domux/worktrees` that `project.add` finds and registers, the way a state file
    /// written before decision 0077 holds them. domux makes no new ones. Returns the project
    /// root and the two workspace ids, in slot order.
    pub async fn git_project_with_two_slots(&mut self) -> (PathBuf, WorkspaceId, WorkspaceId) {
        let (tmp, root) = repo_with_origin("main");
        self.kept.push(tmp);
        for n in 1..=2 {
            let path = crate::git::slot_path(&root, n);
            worktree_add(&root, &path, &format!("workspace-{n}"), "origin/main")
                .expect("the slot's worktree");
        }
        self.api(
            "project.add",
            serde_json::json!({ "path": root.to_str().expect("a temp path is utf-8") }),
        )
        .await
        .expect("project.add");
        let canonical = root.canonicalize().expect("the project root is there");
        let model = self.model();
        let slot = |n: u32| {
            model
                .project_at(&canonical)
                .and_then(|p| {
                    p.workspaces
                        .iter()
                        .find(|w| w.handle == domux_core::model::WorkspaceHandle::Slot(n))
                })
                .map(|w| w.id.clone())
                .expect("project.add registered the slot")
        };
        (root, slot(1), slot(2))
    }

    /// The first pane of a workspace's first tab, for a test that reads what was typed into a
    /// workspace that is not the client's.
    ///
    /// Waits for the tab: a create answers its caller from inside the batch that made the
    /// workspace, so the snapshot this reads can be one batch behind the answer.
    pub async fn first_pane_of(&mut self, workspace: &str) -> PaneId {
        let id = WorkspaceId(workspace.to_string());
        let deadline = tokio::time::Instant::now() + SETTLE;
        loop {
            let found = self
                .model()
                .workspace(&id)
                .and_then(|w| w.tabs.first().map(|t| t.focused.clone()));
            if let Some(pane) = found {
                return pane;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "workspace {workspace} had no tab within {SETTLE:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Stops the server (persisting) and drops every client. The state dir stays.
    pub async fn stop(&mut self) {
        if let Some(server) = self.server.take() {
            server.stop().await;
        }
        self.clients.clear();
    }

    /// Asks the server to upgrade to `binary` over a fresh control connection, and answers the
    /// refusal when there is one. `None` is the connection closing unanswered, which is what a
    /// server that handed over does (decision 0046).
    pub async fn request_upgrade(&mut self, binary: &Path) -> Option<ApiError> {
        let s = UnixStream::connect(&self.socket).await.expect("connect");
        let (r, mut w) = s.into_split();
        let req = Request {
            id: Value::from(1),
            method: "server.upgrade".into(),
            params: serde_json::json!({
                "binary": binary,
                "handoff": crate::upgrade::HANDOFF_FORMAT,
            }),
        };
        w.write_all(format!("{}\n", serde_json::to_string(&req).unwrap()).as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        let read = tokio::time::timeout(
            Duration::from_secs(30),
            BufReader::new(r).read_line(&mut line),
        )
        .await
        .expect("server.upgrade was answered or the connection closed");
        match read {
            Ok(0) | Err(_) => None,
            Ok(_) => {
                let resp: Response =
                    serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"));
                Some(
                    resp.error
                        .unwrap_or_else(|| panic!("server.upgrade answered {line}")),
                )
            }
        }
    }

    /// Upgrades the server in place, the way `domux server upgrade` does, with the exec made
    /// in this process: the old server hands over and ends, and a new one starts from its
    /// handover with the same spawner, so the panes it adopts are the panes the old one had.
    /// A fresh first client attaches, as a client that reattached after the upgrade would.
    pub async fn upgrade(&mut self) {
        self.hand_over().await;
        self.client = self.attach(self.cols, self.rows).await;
    }

    /// `upgrade` with no client attached after it, for a server that holds nothing to seat
    /// one on.
    pub async fn hand_over(&mut self) {
        let binary = std::env::current_exe().expect("the test binary");
        let refused = self.request_upgrade(&binary).await;
        assert!(refused.is_none(), "the upgrade was refused: {refused:?}");
        let server = self.server.take().expect("server");
        tokio::time::timeout(SETTLE, server.handed_over())
            .await
            .expect("the old server ended after handing over");
        let (_, handoff) = self
            .exec
            .calls()
            .pop()
            .expect("the old server asked to exec the new binary");
        self.clients.clear();
        self.handoff = Some(handoff);
        self.start_server().await;
    }

    /// Starts a new server on the same state dir and attaches a fresh first client. The
    /// fake spawner is kept, so its recorded requests accumulate across restarts.
    pub async fn restart(&mut self) {
        self.stop().await;
        self.start_server().await;
        self.client = self.attach(self.cols, self.rows).await;
    }
}

fn apply(c: &mut HeadlessClient, msg: ServerMsg) {
    match msg {
        ServerMsg::Frame(FrameDiff {
            full,
            cols,
            rows,
            cells,
            cursor,
        }) => {
            if full || c.buffer.area.width != cols || c.buffer.area.height != rows {
                c.buffer = Buffer::empty(Rect::new(0, 0, cols, rows));
            }
            for u in cells {
                if u.x >= cols || u.y >= rows {
                    continue;
                }
                let cell = &mut c.buffer[(u.x, u.y)];
                cell.set_symbol(&u.symbol);
                cell.fg = to_rcolor(&u.fg);
                cell.bg = to_rcolor(&u.bg);
                cell.underline_color = u.underline.as_ref().map(to_rcolor).unwrap_or(RColor::Reset);
                cell.modifier = Modifier::from_bits_truncate(u.modifiers);
            }
            c.cursor = cursor;
        }
        ServerMsg::Clipboard(text) => c.clipboard.push(text),
        ServerMsg::ClipboardFromPane(text) => c.pane_clipboard.push(text),
        ServerMsg::Bell => c.bells += 1,
        ServerMsg::Detached { reason } => c.detached = Some(reason),
        ServerMsg::FollowColors(follow) => c.follow_colors.push(follow),
        ServerMsg::TakesImages(takes) => c.takes_images.push(takes),
        ServerMsg::Welcome { .. } | ServerMsg::Refused { .. } => {}
    }
}

fn to_rcolor(c: &WireColor) -> RColor {
    match c {
        WireColor::Reset => RColor::Reset,
        WireColor::Indexed(i) => RColor::Indexed(*i),
        WireColor::Rgb(r, g, b) => RColor::Rgb(*r, *g, *b),
    }
}

fn from_rcolor(c: RColor) -> Color {
    match c {
        RColor::Reset => Color::Default,
        RColor::Indexed(i) => Color::Indexed(i),
        RColor::Rgb(r, g, b) => Color::Rgb(Rgb { r, g, b }),
        other => Color::Indexed(crate::client::wire_index(other)),
    }
}

fn attrs_from(m: Modifier) -> Attrs {
    let mut a = Attrs::empty();
    if m.contains(Modifier::BOLD) {
        a |= Attrs::BOLD;
    }
    if m.contains(Modifier::DIM) {
        a |= Attrs::DIM;
    }
    if m.contains(Modifier::ITALIC) {
        a |= Attrs::ITALIC;
    }
    if m.contains(Modifier::UNDERLINED) {
        a |= Attrs::UNDERLINE;
    }
    if m.contains(Modifier::SLOW_BLINK) {
        a |= Attrs::BLINK;
    }
    if m.contains(Modifier::REVERSED) {
        a |= Attrs::INVERSE;
    }
    if m.contains(Modifier::HIDDEN) {
        a |= Attrs::INVISIBLE;
    }
    if m.contains(Modifier::CROSSED_OUT) {
        a |= Attrs::STRIKETHROUGH;
    }
    a
}

/// One `ClientView` with every field at the value a render fixture starts from, for the
/// tests that draw a surface without a server behind them.
///
/// Six render modules and `tests/render_primitives.rs` each built this by hand, so every
/// field added to `ClientView` had to be written into seven places that were already the
/// same. Each of them now spreads this and names only the fields its own fixture cares
/// about, which is also what makes those fixtures readable: what is written down is what the
/// test is about.
///
/// It lives here rather than in a `#[cfg(test)]` module under `render`, because
/// `tests/render_primitives.rs` is compiled as its own crate and can only see what the
/// library exports.
pub fn client_view() -> ClientView {
    ClientView {
        id: ClientId("c_0001".into()),
        size: Size { cols: 80, rows: 24 },
        caps: Capabilities::default(),
        desktop: Desktop::Unknown,
        workspace: WorkspaceId("w_0001".into()),
        tab: TabId("t_0001".into()),
        focus: Focus::Pane(PaneId("p_0001".into())),
        sidebar_open: false,
        sidebar_forced: false,
        overlay: None,
        chord: None,
        filter: String::new(),
        last_active_seq: 0,
        projects_cursor: None,
        projects_scroll: 0,
        agents_cursor: None,
        navigator_cursor: None,
        navigator_scroll: 0,
        agents_scroll: 0,
        filtering: false,
        input: TextInput::new(""),
        overlay_under: None,
        pill: None,
        super_held: None,
    }
}

/// The nth `|...|` row of a frame, without the trailing newline.
/// How many boxes a frame draws, counted by their top left corners. A box beside or under
/// another shares its line, so its corner is `┬`, `├` or `┼` rather than `┌` (decision record
/// 0064), and counting `┌` alone counts only the first.
pub fn boxes(frame: &str) -> usize {
    frame
        .lines()
        .filter(|l| l.starts_with('|'))
        .flat_map(str::chars)
        .filter(|c| matches!(c, '┌' | '┬' | '├' | '┼'))
        .count()
}

pub fn row(frame: &str, n: usize) -> &str {
    frame
        .lines()
        .filter(|l| l.starts_with('|'))
        .nth(n)
        .unwrap_or_else(|| panic!("frame has no row {n}:\n{frame}"))
}

pub fn shape_name(shape: CursorShape) -> &'static str {
    match shape {
        CursorShape::Block => "block",
        CursorShape::Underline => "underline",
        CursorShape::Bar => "bar",
    }
}

/// Temporary git repositories for tests. Here rather than in `tests/support` so the harness
/// and the tests that drive it build repositories the same way; `tests/support/mod.rs`
/// re-exports these.
/// Runs git and returns its trimmed stdout, panicking with stderr on failure.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("git {args:?}: {e}"));
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A worktree of `root` at `path` on a fresh branch from `base`, the way an agent or the
/// author makes one with `git worktree add`. domux makes none itself (decision 0077); tests
/// make them to have something to take on or to find. A `Result` so a caller can `unwrap` it
/// the way it unwraps every other step.
pub fn worktree_add(root: &Path, path: &Path, branch: &str, base: &str) -> Result<(), String> {
    git(
        root,
        &[
            "worktree",
            "add",
            "-q",
            "--no-track",
            "-B",
            branch,
            path.to_str().ok_or("a temp path is utf-8")?,
            base,
        ],
    );
    Ok(())
}

/// A commit with one file, so a repository has history to branch from.
pub fn commit(dir: &Path, name: &str, body: &str) {
    std::fs::write(dir.join(name), body).unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-q", "-m", &format!("Add {name}")]);
}

/// A bare origin and a clone of it with one commit on `branch` and `origin/HEAD` set, which
/// is what `git::default_branch` reads. Returns the temp dir (keep it alive) and the clone.
pub fn repo_with_origin(branch: &str) -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("audrey-app");
    std::fs::create_dir_all(&work).unwrap();
    repo_with_origin_at(&work, branch);
    (tmp, work)
}

/// The same repository, built inside a directory that is already there, with `origin.git`
/// and the hooks path beside it.
///
/// It is separate from `repo_with_origin` so that a test can register a path while it is a
/// plain folder and then make it the repository it will be found to be, which is the shape
/// every state file written before decision record 0010 holds.
pub fn repo_with_origin_at(work: &Path, branch: &str) {
    let beside = work.parent().expect("the work tree has a parent");
    let origin = beside.join("origin.git");
    std::fs::create_dir_all(&origin).unwrap();
    // Every other git call in these tests names its directory with `-C`. This one takes the
    // repository as an argument instead, so it is given an explicit working directory as well:
    // without one it would run in the test binary's own directory, inside a real checkout. A
    // bare init that failed would surface later as a confusing push error, so read its status
    // rather than dropping it.
    let status = Command::new("git")
        .current_dir(beside)
        .args(["init", "-q", "--bare", "-b", branch])
        .arg(&origin)
        .status()
        .unwrap();
    assert!(status.success(), "git init --bare in {}", origin.display());
    git(work, &["init", "-q", "-b", branch]);
    git(work, &["config", "user.email", "test@example.com"]);
    git(work, &["config", "user.name", "domux test"]);
    // The author's own git configuration reaches these repositories otherwise, and a global
    // `commit.gpgsign` would have these tests try to sign, a global `core.hooksPath` would run
    // that machine's hooks inside them. Repository configuration wins over global for every
    // command against this repository, including the ones that go through `git::run` and the
    // ones that run in its worktrees, so the isolation belongs here and not in production code.
    let no_hooks = beside.join("no-hooks");
    git(
        work,
        &["config", "core.hooksPath", no_hooks.to_str().unwrap()],
    );
    git(work, &["config", "commit.gpgsign", "false"]);
    // The push below runs origin's receive hooks, so origin needs the same.
    git(
        &origin,
        &["config", "core.hooksPath", no_hooks.to_str().unwrap()],
    );
    commit(work, "README.md", "hello\n");
    git(work, &["remote", "add", "origin", origin.to_str().unwrap()]);
    git(work, &["push", "-q", "-u", "origin", branch]);
    git(work, &["remote", "set-head", "origin", branch]);
}
