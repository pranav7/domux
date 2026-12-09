//! The thin domux client: raw mode, capability negotiation, keys out, frames in.

pub mod caps;
pub mod clipboard;
pub mod control;
pub mod desktop;
pub mod frame;
pub mod ghostty;
pub mod input;
pub mod omarchy;
pub mod super_key;
pub mod terminal;

use crate::frame::Screen;
use crate::terminal::TerminalGuard;
use anyhow::Context;
use crossterm::event::{Event, EventStream, MouseEventKind};
// `SERVER_STOPPED` and `SERVER_UPGRADING` are the reasons the server sends when the whole server
// is going away, rather than one view. They are defined beside the message that carries them, so
// the server writing one and this crate reading it are one string rather than two literals a
// reword could part.
use domux_core::proto::{
    encode, Capabilities, ClientMsg, Decoder, Hello, PasteInstead, ServerMsg, PROTOCOL_VERSION,
    SERVER_STOPPED, SERVER_UPGRADING,
};
use domux_core::theme::{Desktop, TerminalColors};
use domux_term::{Key, KeyAction, Mods, MouseAction, MouseButton, MouseEvent};
use futures::{Stream, StreamExt};
use ratatui::backend::{Backend, CrosstermBackend};
use std::future::Future;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::signal::unix::{signal, SignalKind};

/// How the client's own session ended. The caller prints it, after the terminal is back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachOutcome {
    /// The server ended the session on request; the string is its reason.
    Detached(String),
    ServerStopped,
    /// The server is handing over to a new build of itself, which the caller attaches to once
    /// it is up (decision 0046).
    ServerUpgrading,
    ConnectionLost,
    Refused(String),
}

/// How often a following client looks at Omarchy's theme files: three `stat` calls a look.
const FOLLOW_POLL: Duration = Duration::from_secs(1);

/// The client's own reason when the terminal it draws on has gone.
const TERMINAL_ENDED: &str = "the terminal ended";

/// One discrete terminal wheel report moves this many rows. Terminals do not carry the
/// physical gesture's magnitude in the mouse protocol, so every report needs one stable step.
const WHEEL_LINES: i16 = 3;

fn detach_outcome(reason: String) -> AttachOutcome {
    if reason == SERVER_STOPPED {
        AttachOutcome::ServerStopped
    } else if reason == SERVER_UPGRADING {
        AttachOutcome::ServerUpgrading
    } else {
        AttachOutcome::Detached(reason)
    }
}

/// V2 runs in its own terminal, not inside tmux (the coexistence table).
fn refuse_inside_tmux(tmux: Option<std::ffi::OsString>) -> anyhow::Result<()> {
    if tmux.is_some() {
        anyhow::bail!(
            "{} runs in its own terminal, not inside tmux; open a new Ghostty tab and run it there",
            domux_core::names::BIN_NAME
        );
    }
    Ok(())
}

/// Puts text on the outer terminal's clipboard. A field on the session rather than a direct
/// call, so a test can drive the failure path without touching the real clipboard.
type CopyFn = fn(&str, &Capabilities) -> Result<(), String>;

/// What ends the loop from outside the socket and the terminal.
enum Stop {
    Terminate,
    Hangup,
}

/// The session's terminal-facing half: the decoder, the screen and the clipboard route.
/// Split from the socket so the loop can be driven in a test with no terminal at all.
struct Session<B: Backend> {
    caps: Capabilities,
    screen: Screen,
    backend: B,
    dec: Decoder,
    copy: CopyFn,
    /// Repeated presses, for the count a double and a triple click are told apart by.
    clicks: Clicks,
    /// Omarchy's current theme, when the client found Omarchy at attach and the terminal was
    /// drawing that theme. `None` means nothing is ever watched (design section 6.2).
    follow: Option<omarchy::Follow>,
    /// Whether the server said the client's theme reads the terminal, with `FollowColors`.
    following: bool,
    /// Reads whether the super key is down, once the check at attach found that cmd and a
    /// number reaches domux. `None` sends nothing, and the server then writes the agents'
    /// numbers all the time (decision records 0065 and 0066).
    super_key: Option<super_key::Reader>,
    /// The check at attach, running beside the session because it may ask Ghostty, which takes
    /// a tenth of a second the reader should not wait for. Taken by `run`.
    super_check: Option<tokio::task::JoinHandle<super_key::Check>>,
    /// Whether the outer terminal has the focus, from its focus reports. True at attach, since
    /// the reader has just typed the command into it.
    focused: bool,
    /// What the server was last told about the super key, or `None` before the first look.
    super_sent: Option<bool>,
    /// Whether the server said a ctrl+v from here would reach an agent on a machine, with
    /// `TakesImages`. Only then is the clipboard read for an image (decision 0074).
    takes_images: bool,
    /// Reads the images of a paste. A field for the reason `copy` is one.
    read_images: clipboard::ReadImagesFn,
}

impl<B: Backend> Session<B>
where
    B::Error: std::error::Error + Send + Sync + 'static,
{
    /// Server messages in, terminal events out, until something ends the session. Every exit
    /// leaves through this one return, so the caller's guard restores the terminal once.
    async fn run<R, W, E>(
        &mut self,
        reader: &mut R,
        writer: &mut W,
        events: &mut E,
        stop: impl Future<Output = Stop>,
    ) -> anyhow::Result<AttachOutcome>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
        E: Stream<Item = std::io::Result<Event>> + Unpin,
    {
        let mut buf = vec![0u8; 256 * 1024];
        // Polled only while following; a tick missed while not following is taken at once
        // when following turns on, and finds the stamp `read_now` just took.
        let mut follow_poll = tokio::time::interval(FOLLOW_POLL);
        follow_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The same for the super key: the first tick is the look at attach, and one missed
        // while the terminal had no focus is taken as soon as it has it again.
        let mut super_poll = tokio::time::interval(super_key::POLL);
        super_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut super_check = self.super_check.take();
        tokio::pin!(stop);
        let outcome = loop {
            tokio::select! {
                read = reader.read(&mut buf) => {
                    let n = match read {
                        Ok(0) => break AttachOutcome::ConnectionLost,
                        // The error is what the user's next question is about, so it is
                        // logged rather than folded into the outcome and lost.
                        Err(err) => {
                            tracing::warn!(%err, "reading from the server failed");
                            break AttachOutcome::ConnectionLost;
                        }
                        Ok(n) => n,
                    };
                    self.dec.push(&buf[..n]);
                    let mut done = None;
                    // A decode error is terminal for the stream, so `?` ends the session and
                    // drops the connection rather than meeting the same bytes again.
                    while let Some(msg) = self.dec.next::<ServerMsg>()? {
                        // The first outcome in a read is the one that happened. A frame
                        // behind it would be drawn on a screen about to be given back, and a
                        // second outcome would overwrite the reason for the first.
                        if let Some(outcome) = self.on_server_msg(msg, writer).await? {
                            done = Some(outcome);
                            break;
                        }
                    }
                    if let Some(outcome) = done {
                        break outcome;
                    }
                }
                event = events.next() => {
                    match event {
                        Some(Ok(event)) => {
                            let msg = match self.image_source(&event) {
                                Some((source, instead)) => Some(self.paste_images(source, instead).await),
                                None => self.on_event(event),
                            };
                            if let Some(msg) = msg {
                                // The socket is healthy, so `ConnectionLost` would be a lie and
                                // ending the session over one oversized input would be
                                // disproportionate. Drop the input that could not be framed
                                // and keep the session.
                                match encode(&msg) {
                                    Err(err) => tracing::warn!(%err, "an input was too large to send and was dropped"),
                                    Ok(bytes) => {
                                        if writer.write_all(&bytes).await.is_err() {
                                            break AttachOutcome::ConnectionLost;
                                        }
                                    }
                                }
                            }
                        }
                        // The terminal is gone: nothing left to draw on and no one left to
                        // type. Tell the server rather than leave a view attached to nothing.
                        ended => {
                            if let Some(Err(err)) = ended {
                                tracing::warn!(%err, "the terminal's events ended with an error");
                            }
                            if let Ok(bytes) = encode(&ClientMsg::Detach) {
                                let _ = writer.write_all(&bytes).await;
                            }
                            break AttachOutcome::Detached(TERMINAL_ENDED.into());
                        }
                    }
                }
                found = async { super_check.as_mut().expect("the branch runs only while it is there").await }, if super_check.is_some() => {
                    super_check = None;
                    if let Some(msg) = self.on_super_check(found) {
                        match encode(&msg) {
                            Err(err) => tracing::warn!(%err, "the check of cmd and a number could not be framed and was not sent"),
                            Ok(bytes) => {
                                if writer.write_all(&bytes).await.is_err() {
                                    break AttachOutcome::ConnectionLost;
                                }
                            }
                        }
                    }
                }
                _ = super_poll.tick(), if self.polls_super() => {
                    if let Some(msg) = self.super_changed() {
                        match encode(&msg) {
                            Err(err) => tracing::warn!(%err, "the super key's state could not be framed and was not sent"),
                            Ok(bytes) => {
                                if writer.write_all(&bytes).await.is_err() {
                                    break AttachOutcome::ConnectionLost;
                                }
                            }
                        }
                    }
                }
                _ = follow_poll.tick(), if self.following && self.follow.is_some() => {
                    let polled = match self.follow.as_mut() {
                        Some(follow) => follow.poll(),
                        None => omarchy::Polled::Unchanged,
                    };
                    if !self.on_polled(polled, writer).await {
                        break AttachOutcome::ConnectionLost;
                    }
                }
                stop = &mut stop => match stop {
                    Stop::Terminate => {
                        if let Ok(bytes) = encode(&ClientMsg::Detach) {
                            let _ = writer.write_all(&bytes).await;
                        }
                        break AttachOutcome::Detached("detached".into());
                    }
                    // A hangup is the terminal going away, not the connection: the server
                    // is still there and is told, the same as when the event stream ends.
                    Stop::Hangup => {
                        if let Ok(bytes) = encode(&ClientMsg::Detach) {
                            let _ = writer.write_all(&bytes).await;
                        }
                        break AttachOutcome::Detached(TERMINAL_ENDED.into());
                    }
                },
            }
        };
        Ok(outcome)
    }

    /// One server message. `Some` means the session ended.
    async fn on_server_msg<W: AsyncWrite + Unpin>(
        &mut self,
        msg: ServerMsg,
        writer: &mut W,
    ) -> anyhow::Result<Option<AttachOutcome>> {
        match msg {
            ServerMsg::Welcome { .. } => {}
            ServerMsg::Refused { reason } => return Ok(Some(AttachOutcome::Refused(reason))),
            ServerMsg::Frame(diff) => self.screen.apply(&diff, &mut self.backend)?,
            ServerMsg::Clipboard(text) => {
                if let Err(reason) = (self.copy)(&text, &self.caps) {
                    // The server turns this into a hint. A clipboard that did not happen is
                    // worth saying; it is not worth ending the session over.
                    if let Ok(bytes) = encode(&ClientMsg::ClipboardFailed(reason)) {
                        let _ = writer.write_all(&bytes).await;
                    }
                }
            }
            ServerMsg::ClipboardFromPane(text) => clipboard::copy_from_pane(&text, &self.caps),
            ServerMsg::Bell => {
                let _ = write_bell(&mut std::io::stdout());
            }
            ServerMsg::Detached { reason } => return Ok(Some(detach_outcome(reason))),
            ServerMsg::FollowColors(true) => {
                // A client with no `Follow` watches nothing, whatever the server says. One that
                // turns on reads the theme at once, so a change made since attach, or while it
                // was not following, is sent now rather than never. A theme left as attach
                // found it sends nothing: the terminal's answers stand until the first change.
                if self.following {
                    return Ok(None);
                }
                let Some(follow) = self.follow.as_mut() else {
                    return Ok(None);
                };
                self.following = true;
                let polled = follow.read_now();
                if !self.on_polled(polled, writer).await {
                    return Ok(Some(AttachOutcome::ConnectionLost));
                }
            }
            // The poll stops. The last read stays, so following again sends only a difference.
            ServerMsg::FollowColors(false) => self.following = false,
            ServerMsg::TakesImages(takes) => self.takes_images = takes,
        }
        Ok(None)
    }

    /// What one look at Omarchy's theme found: new colours are sent, and a theme that could not
    /// be read is logged. `false` means the write failed, so the
    /// connection is gone.
    async fn on_polled<W: AsyncWrite + Unpin>(
        &mut self,
        polled: omarchy::Polled,
        writer: &mut W,
    ) -> bool {
        match polled {
            omarchy::Polled::Changed(colors) => match encode(&ClientMsg::Colors(colors.clone())) {
                Ok(bytes) => {
                    if writer.write_all(&bytes).await.is_err() {
                        return false;
                    }
                }
                Err(err) => {
                    tracing::warn!(%err, "the terminal colours could not be framed and were not sent")
                }
            },
            omarchy::Polled::Unreadable(reason) => {
                tracing::warn!(%reason, "Omarchy's theme could not be read, so the colours were not sent");
            }
            omarchy::Polled::Unchanged | omarchy::Polled::Same => {}
        }
        true
    }

    /// What the check at attach found: a reader to start the looks with, or the hint that names
    /// the install when Ghostty keeps the chord (decision record 0066).
    fn on_super_check(
        &mut self,
        found: Result<super_key::Check, tokio::task::JoinError>,
    ) -> Option<ClientMsg> {
        match found {
            Ok(super_key::Check::Reads(read)) => {
                self.super_key = Some(read);
                None
            }
            Ok(super_key::Check::GhosttyKeeps(_)) => {
                Some(ClientMsg::Notice(ghostty::KEEPS_HINT.to_string()))
            }
            Ok(super_key::Check::CannotTell) => None,
            Err(err) => {
                tracing::warn!(%err, "the check of cmd and a number did not finish");
                None
            }
        }
    }

    /// Whether the super key is worth a look: while the terminal has the focus, and once more
    /// after it lost the focus with the key down, to say the key is up.
    fn polls_super(&self) -> bool {
        self.super_key.is_some() && (self.focused || self.super_sent == Some(true))
    }

    /// What a look at the super key calls for: its state, when that is not what the server was
    /// last told. The key is up whenever the terminal has no focus, because a key held in
    /// another window is not held here.
    fn super_changed(&mut self) -> Option<ClientMsg> {
        let held = self.focused && (self.super_key.as_ref()?)();
        if self.super_sent == Some(held) {
            return None;
        }
        self.super_sent = Some(held);
        Some(ClientMsg::SuperHeld(held))
    }

    /// Where the images of a paste would come from, when `event` is one and the focused pane
    /// takes images: ctrl+v and an empty paste read the clipboard, and a paste of image paths
    /// reads those files. With it, the message the event is without images (decision 0074).
    fn image_source(&self, event: &Event) -> Option<(clipboard::ImageSource, PasteInstead)> {
        if !self.takes_images {
            return None;
        }
        match event {
            Event::Key(key) => {
                let key = input::to_key_event(key)?;
                let ctrl_v = key.key == Key::Char('v')
                    && key.mods == Mods::CTRL
                    && key.action == KeyAction::Press;
                ctrl_v.then_some((clipboard::ImageSource::Clipboard, PasteInstead::Key(key)))
            }
            Event::Paste(text) if text.is_empty() => Some((
                clipboard::ImageSource::Clipboard,
                PasteInstead::Paste(String::new()),
            )),
            Event::Paste(text) => domux_core::image::dropped_paths(text).map(|paths| {
                (
                    clipboard::ImageSource::Files(paths),
                    PasteInstead::Paste(text.clone()),
                )
            }),
            _ => None,
        }
    }

    /// The message for a paste that may hold images: the images when there are any, the message
    /// without them when there are none, and a line for the hint row when they cannot be sent.
    /// The read runs off the loop's thread, and the loop waits for it, so a key typed after the
    /// paste still arrives after it.
    async fn paste_images(
        &mut self,
        source: clipboard::ImageSource,
        instead: PasteInstead,
    ) -> ClientMsg {
        let read = self.read_images;
        let read = tokio::task::spawn_blocking(move || read(&source))
            .await
            .unwrap_or_else(|e| Err(format!("could not read the clipboard: {e}")));
        match read {
            Ok(images) if !images.is_empty() => ClientMsg::PasteImages { images, instead },
            Ok(_) => instead.into(),
            Err(reason) => ClientMsg::Notice(reason),
        }
    }

    /// The message one terminal event becomes, or `None` for an event with nothing to say.
    fn on_event(&mut self, event: Event) -> Option<ClientMsg> {
        match event {
            Event::Key(key) => input::to_key_event(&key).map(ClientMsg::Key),
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => Some(ClientMsg::Scroll {
                    column: mouse.column,
                    row: mouse.row,
                    lines: WHEEL_LINES,
                }),
                MouseEventKind::ScrollDown => Some(ClientMsg::Scroll {
                    column: mouse.column,
                    row: mouse.row,
                    lines: -WHEEL_LINES,
                }),
                MouseEventKind::Down(button) => {
                    button_event(&mut self.clicks, &mouse, button, MouseAction::Press)
                }
                MouseEventKind::Up(button) => {
                    button_event(&mut self.clicks, &mouse, button, MouseAction::Release)
                }
                MouseEventKind::Drag(button) => {
                    button_event(&mut self.clicks, &mouse, button, MouseAction::Drag)
                }
                // Horizontal scroll has nothing to do, and motion with no button held is not
                // asked for: mode 1003 stays off (decision 0014).
                MouseEventKind::Moved
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight => None,
            },
            Event::Paste(text) => Some(ClientMsg::Paste(text)),
            // The server answers a resize with a full frame, so the screen starts empty at
            // the new size rather than diffing against a size that is gone.
            Event::Resize(cols, rows) => {
                self.screen = Screen::new(cols, rows);
                Some(ClientMsg::Resize { cols, rows })
            }
            Event::FocusGained => {
                self.focused = true;
                Some(ClientMsg::Focus(true))
            }
            Event::FocusLost => {
                self.focused = false;
                Some(ClientMsg::Focus(false))
            }
        }
    }
}

/// How long after a press another press on the same cell is the second of a double click.
const REPEAT_WINDOW: Duration = Duration::from_millis(400);

/// Counts repeated presses, so the server is told which press of a click sequence it has.
///
/// The same cell rather than a distance in pixels: domux has no pixels, and the cell is what
/// the gesture selects anyway. The count cycles at three, because there is no fourth gesture:
/// a fourth press starts a new sequence rather than meaning something nothing implements.
#[derive(Default)]
struct Clicks {
    last: Option<(std::time::Instant, u16, u16, u8)>,
}

impl Clicks {
    fn press(&mut self, now: std::time::Instant, row: u16, col: u16) -> u8 {
        let count = match self.last {
            Some((at, r, c, n))
                if r == row && c == col && n < 3 && now.duration_since(at) <= REPEAT_WINDOW =>
            {
                n + 1
            }
            _ => 1,
        };
        self.last = Some((now, row, col, count));
        count
    }

    /// The count a drag or a release belongs to: the press before it, or one when there was
    /// none, so a gesture that started before this client attached is a single.
    fn current(&self) -> u8 {
        self.last.map(|(_, _, _, n)| n).unwrap_or(1)
    }
}

/// One button event at the cell it happened on, or `None` for a button domux has nothing to
/// do with. The wheel does not come through here: it arrives as its own crossterm kind and
/// carries a step count rather than a press and a release.
fn button_event(
    clicks: &mut Clicks,
    mouse: &crossterm::event::MouseEvent,
    button: crossterm::event::MouseButton,
    action: MouseAction,
) -> Option<ClientMsg> {
    let button = match button {
        crossterm::event::MouseButton::Left => MouseButton::Left,
        crossterm::event::MouseButton::Middle => MouseButton::Middle,
        crossterm::event::MouseButton::Right => MouseButton::Right,
    };
    let count = match action {
        MouseAction::Press => clicks.press(std::time::Instant::now(), mouse.row, mouse.column),
        MouseAction::Drag | MouseAction::Release => clicks.current(),
    };
    Some(ClientMsg::Mouse {
        event: MouseEvent {
            button,
            action,
            mods: mods_of(mouse.modifiers),
            row: mouse.row,
            col: mouse.column,
        },
        count,
    })
}

/// The modifiers a mouse event carried. Keys go through `input::to_key_event`, which has its
/// own conversion for the modifiers a key can hold; this is the same question for the three
/// a mouse report can carry.
fn mods_of(m: crossterm::event::KeyModifiers) -> Mods {
    let mut mods = Mods::empty();
    if m.contains(crossterm::event::KeyModifiers::SHIFT) {
        mods |= Mods::SHIFT;
    }
    if m.contains(crossterm::event::KeyModifiers::CONTROL) {
        mods |= Mods::CTRL;
    }
    if m.contains(crossterm::event::KeyModifiers::ALT) {
        mods |= Mods::ALT;
    }
    if m.contains(crossterm::event::KeyModifiers::SUPER) {
        mods |= Mods::SUPER;
    }
    mods
}

/// The bell the outer terminal rings. A parameter rather than stdout, so a test reads the
/// byte the terminal would have read.
fn write_bell(out: &mut impl std::io::Write) -> std::io::Result<()> {
    out.write_all(b"\x07")?;
    out.flush()
}

/// What the client tells the server it can do: the environment's answer, plus the colours
/// the terminal named for itself. A colour the terminal did not name stays absent, so the
/// server paints in its own default rather than in a colour nobody chose.
fn client_capabilities(env: &caps::CapsEnv, colors: TerminalColors) -> Capabilities {
    Capabilities {
        colors,
        ..caps::detect(env)
    }
}

/// The first message on the wire: who the client is, how big its terminal is, what that
/// terminal can do and the desktop it runs on. A function rather than a block inside
/// `attach`, so a test reads the bytes the server would have read.
async fn send_hello<W: AsyncWrite + Unpin>(
    writer: &mut W,
    caps: &Capabilities,
    desktop: Desktop,
    cols: u16,
    rows: u16,
) -> anyhow::Result<()> {
    let hello = ClientMsg::Hello(Hello {
        version: domux_core::VERSION.into(),
        protocol: PROTOCOL_VERSION,
        cols,
        rows,
        caps: caps.clone(),
        desktop,
    });
    writer.write_all(&encode(&hello)?).await?;
    Ok(())
}

/// The test-only panic timer. `DOMUX_CLIENT_PANIC_AFTER_MS` makes the client panic after
/// that many milliseconds so a test can prove the terminal comes back. It panics on the
/// client's own task rather than a spawned one: a client left running after its panic hook
/// had already restored the terminal would be a stranger state than the crash it stands in
/// for. An unreadable value asks for no panic at all.
async fn test_panic_timer() -> Stop {
    let ms = std::env::var("DOMUX_CLIENT_PANIC_AFTER_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    match ms {
        Some(ms) => {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            panic!("test panic requested by DOMUX_CLIENT_PANIC_AFTER_MS");
        }
        None => std::future::pending().await,
    }
}

/// Omarchy's current theme under `home`, kept only when the terminal's `answers` show it is
/// drawing that theme (design section 6.1, step 5). The log says why a client does not follow.
fn follow_omarchy(home: &Path, answers: &TerminalColors) -> Option<omarchy::Follow> {
    match omarchy::Follow::start(home, answers) {
        Ok(follow) => Some(follow),
        Err(omarchy::NotFollowing::Unreadable(reason)) => {
            tracing::warn!(%reason, "Omarchy's theme could not be read, so its changes are not followed");
            None
        }
        Err(omarchy::NotFollowing::NotOmarchysTheme) => {
            tracing::info!(
                "the terminal is not drawing Omarchy's theme, so its changes are not followed"
            );
            None
        }
    }
}

/// Attaches to a running server. Returns after the terminal is restored; the caller prints.
pub async fn attach(socket: &Path) -> anyhow::Result<AttachOutcome> {
    refuse_inside_tmux(std::env::var_os("TMUX"))?;
    let stream = UnixStream::connect(socket)
        .await
        .with_context(|| format!("connect to {}", socket.display()))?;
    let (mut reader, mut writer) = stream.into_split();
    // Raw mode turns off ISIG, so the terminal never sends these itself, but `kill -INT` and
    // `pkill -INT` on the binary do. Without them the process ends with no unwind, no panic hook and
    // no `Drop`, leaving the user in raw mode on the alternate screen with a hidden cursor
    // (principle 11: every exit path). They go on before raw mode does, so one that lands while
    // attach waits for the terminal's answers is held and ends the session as soon as it starts.
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut sighup = signal(SignalKind::hangup())?;
    let mut sigint = signal(SignalKind::interrupt())?;
    let mut sigquit = signal(SignalKind::quit())?;
    let env = caps::CapsEnv::from_process();
    // The hook goes on before raw mode does, so even a panic inside `enter` prints on a
    // terminal the user can still type into.
    TerminalGuard::install_panic_hook(env.keyboard_enhancement);
    let guard = TerminalGuard::enter(env.keyboard_enhancement)?;
    // In raw mode and before the event stream reads stdin: the answers are on stdin, and
    // whichever reader gets there first keeps them. Focus reports are already on, so the one
    // a terminal sends when they are turned on is read and dropped here.
    let colors = caps::ask_terminal_colors(caps::attach_cap(env.probe_took));
    let capabilities = client_capabilities(&env, colors);
    let (cols, rows) = crossterm::terminal::size()?;
    let desktop_env = desktop::DesktopEnv::from_process();
    let desktop = desktop::detect(&desktop_env);
    let remote = desktop_env.remote;
    let terminal = env.term_program.clone();
    let super_check = tokio::task::spawn_blocking(move || {
        super_key::check(remote, terminal.as_deref(), || {
            let bin = ghostty::binary(
                std::env::var_os("GHOSTTY_BIN_DIR").as_deref(),
                std::env::var_os("PATH").as_deref(),
            )?;
            ghostty::list_keybinds(&bin)
        })
    });
    let follow = match (desktop, std::env::var_os("HOME")) {
        (Desktop::Omarchy, Some(home)) => follow_omarchy(Path::new(&home), &capabilities.colors),
        _ => None,
    };
    // Every `?` from here on leaves through the guard's `Drop`, which restores the terminal
    // before the error reaches a caller that prints it (principle 11).
    send_hello(&mut writer, &capabilities, desktop, cols, rows).await?;
    let mut session = Session {
        caps: capabilities,
        screen: Screen::new(cols, rows),
        backend: CrosstermBackend::new(std::io::stdout()),
        dec: Decoder::default(),
        copy: clipboard::copy,
        clicks: Clicks::default(),
        follow,
        following: false,
        super_key: None,
        super_check: Some(super_check),
        focused: true,
        super_sent: None,
        takes_images: false,
        read_images: clipboard::read_images,
    };
    let mut events = EventStream::new();
    let stop = async move {
        tokio::select! {
            _ = sigterm.recv() => Stop::Terminate,
            _ = sigint.recv() => Stop::Terminate,
            _ = sigquit.recv() => Stop::Terminate,
            _ = sighup.recv() => Stop::Hangup,
            stop = test_panic_timer() => stop,
        }
    };
    let outcome = session
        .run(&mut reader, &mut writer, &mut events, stop)
        .await;
    // Explicit as well as on drop, so the terminal is back before the caller prints.
    drop(guard);
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::omarchy::fixture::{
        catppuccin, omarchy_home, ristretto, set_theme, CATPPUCCIN_COLORS_TOML,
        RISTRETTO_COLORS_TOML,
    };
    use crossterm::event::{
        KeyCode, KeyEvent as CtKey, KeyEventKind, KeyEventState, KeyModifiers,
        MouseButton as CtButton, MouseEvent as CtMouse,
    };
    use domux_core::proto::{CellUpdate, FrameDiff, WireColor, MAX_FRAME};
    use domux_term::{Key, KeyEvent, Mods, Rgb};
    use futures::channel::mpsc::{unbounded, UnboundedSender};
    use ratatui::backend::TestBackend;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

    type Events = UnboundedSender<std::io::Result<Event>>;
    type Ran = tokio::task::JoinHandle<(anyhow::Result<AttachOutcome>, Session<TestBackend>)>;

    fn clipboard_works(_: &str, _: &Capabilities) -> Result<(), String> {
        Ok(())
    }

    fn clipboard_fails(_: &str, _: &Capabilities) -> Result<(), String> {
        Err("no clipboard tool found".into())
    }

    /// A running session with its socket and its terminal events in the test's hands.
    fn running(cols: u16, rows: u16, copy: CopyFn) -> (Events, DuplexStream, Ran) {
        running_until(cols, rows, copy, std::future::pending::<Stop>())
    }

    /// The same, with something that ends the session from outside the socket and the
    /// terminal: a signal, in the client the user runs.
    fn running_until(
        cols: u16,
        rows: u16,
        copy: CopyFn,
        stop: impl Future<Output = Stop> + Send + 'static,
    ) -> (Events, DuplexStream, Ran) {
        running_with(cols, rows, copy, stop, None, None)
    }

    /// The same, with the `Follow` attach kept.
    fn running_with(
        cols: u16,
        rows: u16,
        copy: CopyFn,
        stop: impl Future<Output = Stop> + Send + 'static,
        follow: Option<omarchy::Follow>,
        check: Option<super_key::Check>,
    ) -> (Events, DuplexStream, Ran) {
        running_reading(cols, rows, copy, stop, follow, check, no_images)
    }

    fn no_images(_: &clipboard::ImageSource) -> Result<Vec<domux_core::image::Image>, String> {
        Ok(Vec::new())
    }

    /// The same, with the reader of a paste's images in the test's hands.
    fn running_reading(
        cols: u16,
        rows: u16,
        copy: CopyFn,
        stop: impl Future<Output = Stop> + Send + 'static,
        follow: Option<omarchy::Follow>,
        check: Option<super_key::Check>,
        read_images: clipboard::ReadImagesFn,
    ) -> (Events, DuplexStream, Ran) {
        let (client, server) = tokio::io::duplex(1024 * 1024);
        let (mut reader, mut writer) = tokio::io::split(client);
        let (events_tx, mut events_rx) = unbounded();
        let mut session = Session {
            caps: Capabilities::default(),
            screen: Screen::new(cols, rows),
            backend: TestBackend::new(cols, rows),
            dec: Decoder::default(),
            copy,
            clicks: Clicks::default(),
            follow,
            following: false,
            super_key: None,
            super_check: check.map(|c| tokio::spawn(async move { c })),
            focused: true,
            super_sent: None,
            takes_images: false,
            read_images,
        };
        let task = tokio::spawn(async move {
            let outcome = session
                .run(&mut reader, &mut writer, &mut events_rx, stop)
                .await;
            (outcome, session)
        });
        (events_tx, server, task)
    }

    fn one_cell_frame(symbol: &str) -> ServerMsg {
        ServerMsg::Frame(FrameDiff {
            full: true,
            cols: 4,
            rows: 2,
            cells: vec![CellUpdate {
                x: 0,
                y: 0,
                symbol: symbol.into(),
                fg: WireColor::Reset,
                bg: WireColor::Reset,
                underline: None,
                modifiers: 0,
            }],
            cursor: None,
        })
    }

    fn key(c: char) -> Event {
        Event::Key(CtKey {
            code: KeyCode::Char(c),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        })
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> Event {
        Event::Mouse(CtMouse {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }

    /// Reads exactly the bytes `expected` would occupy and compares them, so a test fails on
    /// what was sent rather than hanging on what was not.
    async fn expect_frame(server: &mut DuplexStream, expected: &ClientMsg) {
        let want = encode(expected).unwrap();
        let mut got = vec![0u8; want.len()];
        server.read_exact(&mut got).await.unwrap();
        assert_eq!(got, want);
    }

    #[tokio::test]
    async fn a_welcome_and_a_frame_reach_the_screen() {
        let (_events, mut server, task) = running(4, 2, clipboard_works);
        server
            .write_all(
                &encode(&ServerMsg::Welcome {
                    client: domux_core::ids::ClientId("c_1".into()),
                    version: domux_core::VERSION.into(),
                })
                .unwrap(),
            )
            .await
            .unwrap();
        server
            .write_all(&encode(&one_cell_frame("a")).unwrap())
            .await
            .unwrap();
        drop(server);
        let (outcome, session) = task.await.unwrap();
        assert_eq!(outcome.unwrap(), AttachOutcome::ConnectionLost);
        session.backend.assert_buffer_lines(["a   ", "    "]);
    }

    /// The server dies with a frame half written. The bytes that did arrive are not a
    /// message, so nothing is drawn from them and the session ends.
    #[tokio::test]
    async fn a_server_that_vanishes_mid_frame_draws_nothing_and_ends_the_session() {
        let (_events, mut server, task) = running(4, 2, clipboard_works);
        let frame = encode(&one_cell_frame("a")).unwrap();
        server.write_all(&frame[..frame.len() - 1]).await.unwrap();
        drop(server);
        let (outcome, session) = task.await.unwrap();
        assert_eq!(outcome.unwrap(), AttachOutcome::ConnectionLost);
        session.backend.assert_buffer_lines(["    ", "    "]);
    }

    /// A decode error is terminal: the bytes stay in the decoder, so a client that carried
    /// on would meet the same error forever and spin. It drops the connection instead.
    #[tokio::test]
    async fn a_corrupt_frame_ends_the_session_rather_than_repeating_forever() {
        let (_events, mut server, task) = running(4, 2, clipboard_works);
        server.write_all(&4u32.to_be_bytes()).await.unwrap();
        server.write_all(&[0xff, 0xff, 0xff, 0xff]).await.unwrap();
        let (outcome, _) = task.await.unwrap();
        assert!(
            outcome.is_err(),
            "a stream that cannot be decoded must end, not loop"
        );
    }

    /// One paste too large to frame is dropped. The socket is healthy, so ending the whole
    /// session over it would be a lie and a disproportionate loss.
    #[tokio::test]
    async fn a_paste_too_large_to_frame_is_dropped_and_the_session_keeps_going() {
        let (events, mut server, task) = running(4, 2, clipboard_works);
        events
            .unbounded_send(Ok(Event::Paste("x".repeat(MAX_FRAME as usize))))
            .unwrap();
        events.unbounded_send(Ok(key('a'))).unwrap();
        expect_frame(
            &mut server,
            &ClientMsg::Key(KeyEvent::press(Key::Char('a'), Mods::empty())),
        )
        .await;
        drop(server);
        let (outcome, _) = task.await.unwrap();
        assert_eq!(outcome.unwrap(), AttachOutcome::ConnectionLost);
    }

    #[tokio::test]
    async fn vertical_wheel_events_carry_their_cell_and_horizontal_scroll_is_ignored() {
        let (events, mut server, task) = running(40, 10, clipboard_works);
        events
            .unbounded_send(Ok(mouse(MouseEventKind::ScrollUp, 7, 4)))
            .unwrap();
        expect_frame(
            &mut server,
            &ClientMsg::Scroll {
                column: 7,
                row: 4,
                lines: WHEEL_LINES,
            },
        )
        .await;
        events
            .unbounded_send(Ok(mouse(MouseEventKind::ScrollLeft, 7, 4)))
            .unwrap();
        // Motion with no button held: mode 1003 is not enabled and nothing reads it, so a
        // terminal that reports it anyway is not turned into a message.
        events
            .unbounded_send(Ok(mouse(MouseEventKind::Moved, 7, 4)))
            .unwrap();
        events.unbounded_send(Ok(key('a'))).unwrap();
        expect_frame(
            &mut server,
            &ClientMsg::Key(KeyEvent::press(Key::Char('a'), Mods::empty())),
        )
        .await;
        events
            .unbounded_send(Ok(mouse(MouseEventKind::ScrollDown, 9, 6)))
            .unwrap();
        expect_frame(
            &mut server,
            &ClientMsg::Scroll {
                column: 9,
                row: 6,
                lines: -WHEEL_LINES,
            },
        )
        .await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    /// A drag is a press, motion while the button is held, and a release. All three are
    /// reported with the cell they happened on, because the server hit-tests that cell.
    #[tokio::test]
    async fn a_press_a_drag_and_a_release_are_reported_with_their_cells() {
        let (events, mut server, task) = running(40, 10, clipboard_works);
        for (kind, column, row, action) in [
            (
                MouseEventKind::Down(CtButton::Left),
                7,
                4,
                MouseAction::Press,
            ),
            (
                MouseEventKind::Drag(CtButton::Left),
                9,
                6,
                MouseAction::Drag,
            ),
            (
                MouseEventKind::Up(CtButton::Left),
                9,
                6,
                MouseAction::Release,
            ),
        ] {
            events.unbounded_send(Ok(mouse(kind, column, row))).unwrap();
            expect_frame(
                &mut server,
                &ClientMsg::Mouse {
                    event: MouseEvent {
                        button: MouseButton::Left,
                        action,
                        mods: Mods::empty(),
                        row,
                        col: column,
                    },
                    count: 1,
                },
            )
            .await;
        }
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    /// The modifiers a mouse report carried reach the server, so a chord over a pane can mean
    /// something later without the client being changed for it.
    #[tokio::test]
    async fn a_button_event_carries_its_modifiers() {
        let (events, mut server, task) = running(40, 10, clipboard_works);
        events
            .unbounded_send(Ok(Event::Mouse(CtMouse {
                kind: MouseEventKind::Down(CtButton::Right),
                column: 3,
                row: 2,
                modifiers: KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            })))
            .unwrap();
        expect_frame(
            &mut server,
            &ClientMsg::Mouse {
                event: MouseEvent {
                    button: MouseButton::Right,
                    action: MouseAction::Press,
                    mods: Mods::CTRL | Mods::SHIFT,
                    row: 2,
                    col: 3,
                },
                count: 1,
            },
        )
        .await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nred";

    fn ctrl_v() -> Event {
        Event::Key(CtKey {
            code: KeyCode::Char('v'),
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        })
    }

    fn ctrl_v_key() -> KeyEvent {
        KeyEvent {
            key: Key::Char('v'),
            mods: Mods::CTRL,
            action: domux_term::KeyAction::Press,
        }
    }

    fn png() -> domux_core::image::Image {
        domux_core::image::Image::from_bytes(PNG.to_vec()).unwrap()
    }

    /// A clipboard that holds an image, and a disk where only `/tmp/a b.png` is one.
    fn an_image(source: &clipboard::ImageSource) -> Result<Vec<domux_core::image::Image>, String> {
        match source {
            clipboard::ImageSource::Clipboard => Ok(vec![png()]),
            clipboard::ImageSource::Files(paths) if paths == &["/tmp/a b.png".to_string()] => {
                Ok(vec![png()])
            }
            clipboard::ImageSource::Files(_) => Ok(Vec::new()),
        }
    }

    fn too_large(_: &clipboard::ImageSource) -> Result<Vec<domux_core::image::Image>, String> {
        Err("the image is larger than 32 MiB, so it was not pasted".into())
    }

    fn reading(read: clipboard::ReadImagesFn) -> (Events, DuplexStream, Ran) {
        running_reading(
            40,
            10,
            clipboard_fails,
            std::future::pending::<Stop>(),
            None,
            None,
            read,
        )
    }

    #[tokio::test]
    async fn ctrl_v_sends_the_clipboard_image_while_the_pane_takes_images() {
        let (events, mut server, task) = reading(an_image);
        send_and_settle(&mut server, &ServerMsg::TakesImages(true)).await;
        events.unbounded_send(Ok(ctrl_v())).unwrap();
        expect_frame(
            &mut server,
            &ClientMsg::PasteImages {
                images: vec![png()],
                instead: PasteInstead::Key(ctrl_v_key()),
            },
        )
        .await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    #[tokio::test]
    async fn ctrl_v_is_only_a_key_while_the_pane_does_not_take_images() {
        let (events, mut server, task) = reading(an_image);
        send_and_settle(&mut server, &ServerMsg::TakesImages(true)).await;
        send_and_settle(&mut server, &ServerMsg::TakesImages(false)).await;
        events.unbounded_send(Ok(ctrl_v())).unwrap();
        expect_frame(&mut server, &ClientMsg::Key(ctrl_v_key())).await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    #[tokio::test]
    async fn ctrl_v_with_no_image_on_the_clipboard_is_the_key() {
        let (events, mut server, task) = reading(no_images);
        send_and_settle(&mut server, &ServerMsg::TakesImages(true)).await;
        events.unbounded_send(Ok(ctrl_v())).unwrap();
        expect_frame(&mut server, &ClientMsg::Key(ctrl_v_key())).await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    /// Cmd+v with only an image on the clipboard reaches the client as an empty paste.
    #[tokio::test]
    async fn an_empty_paste_sends_the_clipboard_image_while_the_pane_takes_images() {
        let (events, mut server, task) = reading(an_image);
        send_and_settle(&mut server, &ServerMsg::TakesImages(true)).await;
        events
            .unbounded_send(Ok(Event::Paste(String::new())))
            .unwrap();
        expect_frame(
            &mut server,
            &ClientMsg::PasteImages {
                images: vec![png()],
                instead: PasteInstead::Paste(String::new()),
            },
        )
        .await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    #[tokio::test]
    async fn a_pasted_image_path_sends_the_file_and_other_text_is_a_paste() {
        let (events, mut server, task) = reading(an_image);
        send_and_settle(&mut server, &ServerMsg::TakesImages(true)).await;
        let dropped = "/tmp/a\\ b.png".to_string();
        events
            .unbounded_send(Ok(Event::Paste(dropped.clone())))
            .unwrap();
        expect_frame(
            &mut server,
            &ClientMsg::PasteImages {
                images: vec![png()],
                instead: PasteInstead::Paste(dropped),
            },
        )
        .await;
        // A path that is no image file here, and plain text, are pasted as they are.
        for text in ["/tmp/elsewhere.png", "hello"] {
            events
                .unbounded_send(Ok(Event::Paste(text.into())))
                .unwrap();
            expect_frame(&mut server, &ClientMsg::Paste(text.into())).await;
        }
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    #[tokio::test]
    async fn an_image_that_cannot_be_sent_says_why_on_the_hint_row() {
        let (events, mut server, task) = reading(too_large);
        send_and_settle(&mut server, &ServerMsg::TakesImages(true)).await;
        events.unbounded_send(Ok(ctrl_v())).unwrap();
        expect_frame(
            &mut server,
            &ClientMsg::Notice("the image is larger than 32 MiB, so it was not pasted".into()),
        )
        .await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    #[tokio::test]
    async fn a_resize_replaces_the_screen_and_tells_the_server() {
        let (events, mut server, task) = running(4, 2, clipboard_works);
        events.unbounded_send(Ok(Event::Resize(10, 3))).unwrap();
        expect_frame(&mut server, &ClientMsg::Resize { cols: 10, rows: 3 }).await;
        drop(events);
        let (_, session) = task.await.unwrap();
        assert_eq!(
            session.screen.buffer.area,
            ratatui::layout::Rect::new(0, 0, 10, 3),
            "the next diff is measured against the new size, not the old one"
        );
    }

    /// The outer terminal went away. The client tells the server rather than leaving a view
    /// attached to a terminal that no longer exists.
    #[tokio::test]
    async fn a_terminal_that_ends_detaches_and_says_so() {
        let (events, mut server, task) = running(4, 2, clipboard_works);
        drop(events);
        expect_frame(&mut server, &ClientMsg::Detach).await;
        let (outcome, _) = task.await.unwrap();
        assert_eq!(
            outcome.unwrap(),
            AttachOutcome::Detached("the terminal ended".into())
        );
    }

    /// A copy that fails with the text it was given, so the failure says which copy it was.
    fn clipboard_fails_naming_the_text(text: &str, _: &Capabilities) -> Result<(), String> {
        Err(text.to_string())
    }

    /// A pane's clipboard write never takes the copy route and never says it failed: the
    /// session's terminal takes no OSC 52, and the first failure the server hears is the copy
    /// mode message sent after it.
    #[tokio::test]
    async fn a_clipboard_write_from_a_pane_without_osc52_is_dropped_without_a_word() {
        let (_events, mut server, task) = running(4, 2, clipboard_fails_naming_the_text);
        let mut bytes = encode(&ServerMsg::ClipboardFromPane("from the pane".into())).unwrap();
        bytes.extend(encode(&ServerMsg::Clipboard("copy mode".into())).unwrap());
        server.write_all(&bytes).await.unwrap();
        expect_frame(&mut server, &ClientMsg::ClipboardFailed("copy mode".into())).await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    #[tokio::test]
    async fn a_clipboard_that_could_not_be_written_is_reported_to_the_server() {
        let (_events, mut server, task) = running(4, 2, clipboard_fails);
        server
            .write_all(&encode(&ServerMsg::Clipboard("hello".into())).unwrap())
            .await
            .unwrap();
        expect_frame(
            &mut server,
            &ClientMsg::ClipboardFailed("no clipboard tool found".into()),
        )
        .await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    #[tokio::test]
    async fn a_refusal_ends_the_session_with_the_servers_own_reason() {
        let (_events, mut server, task) = running(4, 2, clipboard_works);
        server
            .write_all(
                &encode(&ServerMsg::Refused {
                    reason: "the server is domux 2.0.0 and this client is 1.9.0".into(),
                })
                .unwrap(),
            )
            .await
            .unwrap();
        let (outcome, _) = task.await.unwrap();
        assert_eq!(
            outcome.unwrap(),
            AttachOutcome::Refused("the server is domux 2.0.0 and this client is 1.9.0".into())
        );
    }

    /// The server sends one message for both, and the reason is the only thing that tells
    /// them apart, so pin the string the server actually sends.
    #[test]
    fn a_server_that_stopped_is_a_different_outcome_from_a_detach() {
        assert_eq!(
            detach_outcome(SERVER_STOPPED.into()),
            AttachOutcome::ServerStopped
        );
        assert_eq!(
            detach_outcome(SERVER_UPGRADING.into()),
            AttachOutcome::ServerUpgrading
        );
        assert_eq!(
            detach_outcome("detached".into()),
            AttachOutcome::Detached("detached".into())
        );
    }

    #[test]
    fn attach_refuses_to_run_inside_tmux() {
        assert!(refuse_inside_tmux(None).is_ok());
        let err = refuse_inside_tmux(Some("/tmp/tmux-501/default,1,0".into()))
            .unwrap_err()
            .to_string();
        assert!(err.contains("tmux"), "{err}");
    }

    /// The hello is the first thing on the wire and the only consumer of the colour queries.
    /// Its bytes are read back the way the server reads them: the palette and the desktop
    /// reach the server along with the two default colours.
    #[tokio::test]
    async fn the_hello_carries_the_protocol_version_the_size_and_the_terminals_own_colours() {
        let env = caps::CapsEnv {
            colorterm: Some("truecolor".into()),
            term: Some("xterm-ghostty".into()),
            term_program: None,
            ssh_tty: None,
            keyboard_enhancement: true,
            probe_took: Some(Duration::from_millis(3)),
        };
        let fg = Rgb {
            r: 0xcd,
            g: 0xd6,
            b: 0xf4,
        };
        let bg = Rgb {
            r: 0x1e,
            g: 0x1e,
            b: 0x2e,
        };
        let mut palette = [None; 16];
        palette[4] = Some(fg);
        palette[15] = Some(bg);
        let colors = TerminalColors {
            fg: Some(fg),
            bg: Some(bg),
            palette,
        };
        let caps = client_capabilities(&env, colors.clone());
        let (mut client, mut server) = tokio::io::duplex(4096);
        send_hello(&mut client, &caps, Desktop::Omarchy, 80, 24)
            .await
            .unwrap();
        let mut buf = vec![0u8; 4096];
        let n = server.read(&mut buf).await.unwrap();
        let mut dec = Decoder::default();
        dec.push(&buf[..n]);
        let Some(ClientMsg::Hello(hello)) = dec.next::<ClientMsg>().unwrap() else {
            panic!("the first message on the wire must be the hello");
        };
        assert_eq!(hello.protocol, PROTOCOL_VERSION);
        assert_eq!(hello.version, domux_core::VERSION);
        assert_eq!((hello.cols, hello.rows), (80, 24));
        assert_eq!(
            hello.caps.colors, colors,
            "the colours the terminal answered with must reach the server"
        );
        assert_eq!(hello.desktop, Desktop::Omarchy);
        assert!(hello.caps.truecolor && hello.caps.kitty_keyboard && hello.caps.osc52);
    }

    /// A terminal that answered neither query. The server hears absence, not a guess.
    #[test]
    fn capabilities_stay_absent_when_the_terminal_named_no_colours() {
        let env = caps::CapsEnv {
            colorterm: None,
            term: Some("xterm".into()),
            term_program: None,
            ssh_tty: None,
            keyboard_enhancement: false,
            probe_took: None,
        };
        let caps = client_capabilities(&env, TerminalColors::default());
        assert_eq!(caps, Capabilities::default());
    }

    /// A signal that asks the client to end. The server is told, so the view is not left
    /// attached to a terminal nobody is at.
    #[tokio::test]
    async fn a_signal_to_terminate_detaches_and_tells_the_server() {
        let (_events, mut server, task) =
            running_until(4, 2, clipboard_works, async { Stop::Terminate });
        expect_frame(&mut server, &ClientMsg::Detach).await;
        let (outcome, _) = task.await.unwrap();
        assert_eq!(outcome.unwrap(), AttachOutcome::Detached("detached".into()));
    }

    /// A hangup is the terminal ending, not the connection being lost. The client says which
    /// of the two happened, and the server is still there to be told.
    #[tokio::test]
    async fn a_hangup_detaches_as_the_terminal_ending_rather_than_a_lost_connection() {
        let (_events, mut server, task) =
            running_until(4, 2, clipboard_works, async { Stop::Hangup });
        expect_frame(&mut server, &ClientMsg::Detach).await;
        let (outcome, _) = task.await.unwrap();
        assert_eq!(
            outcome.unwrap(),
            AttachOutcome::Detached(TERMINAL_ENDED.into())
        );
    }

    /// A refusal, a frame and a second outcome in one read. The refusal is what happened:
    /// the frame is not drawn on a screen about to be given back, and the reason is the
    /// first one, not the last.
    #[tokio::test]
    async fn nothing_after_the_first_outcome_in_a_read_is_acted_on() {
        let (_events, mut server, task) = running(4, 2, clipboard_works);
        let mut bytes = encode(&ServerMsg::Refused {
            reason: "the server is domux 2.0.0 and this client is 1.9.0".into(),
        })
        .unwrap();
        bytes.extend(encode(&one_cell_frame("a")).unwrap());
        bytes.extend(
            encode(&ServerMsg::Detached {
                reason: "detached".into(),
            })
            .unwrap(),
        );
        server.write_all(&bytes).await.unwrap();
        let (outcome, session) = task.await.unwrap();
        assert_eq!(
            outcome.unwrap(),
            AttachOutcome::Refused("the server is domux 2.0.0 and this client is 1.9.0".into())
        );
        session.backend.assert_buffer_lines(["    ", "    "]);
    }

    /// `expect_frame`, with a limit: under a paused clock a message that is never sent would
    /// otherwise wait forever, because no timer is left to move the clock.
    async fn expect_soon(server: &mut DuplexStream, expected: &ClientMsg) {
        tokio::time::timeout(FOLLOW_POLL * 10, expect_frame(server, expected))
            .await
            .unwrap_or_else(|_| panic!("nothing was sent within 10 polls; wanted {expected:?}"));
    }

    /// A client that can read the super key says where it is at attach and at each change, and
    /// says it is up when the terminal loses the focus, whatever the key does in the other
    /// window. Back in this one, it says the key is down again (decision record 0065).
    #[tokio::test]
    async fn super_key_is_sent_at_attach_and_at_each_change_while_focused() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let down = Arc::new(AtomicBool::new(false));
        let read = down.clone();
        let (events, mut server, _task) = running_with(
            4,
            2,
            clipboard_works,
            std::future::pending::<Stop>(),
            None,
            Some(super_key::Check::Reads(Box::new(move || {
                read.load(Ordering::SeqCst)
            }))),
        );
        expect_soon(&mut server, &ClientMsg::SuperHeld(false)).await;
        down.store(true, Ordering::SeqCst);
        expect_soon(&mut server, &ClientMsg::SuperHeld(true)).await;
        events.unbounded_send(Ok(Event::FocusLost)).unwrap();
        expect_soon(&mut server, &ClientMsg::Focus(false)).await;
        expect_soon(&mut server, &ClientMsg::SuperHeld(false)).await;
        events.unbounded_send(Ok(Event::FocusGained)).unwrap();
        expect_soon(&mut server, &ClientMsg::Focus(true)).await;
        expect_soon(&mut server, &ClientMsg::SuperHeld(true)).await;
    }

    /// A Ghostty that keeps cmd and a number leaves a hint naming the install, and the client
    /// never says where cmd is, so the server writes the numbers all the time (decision record
    /// 0066). The clipboard message after it is answered only once the hint has gone, so the
    /// failure that follows proves nothing came between.
    #[tokio::test]
    async fn super_key_is_not_read_while_ghostty_keeps_the_chord() {
        let (_events, mut server, _task) = running_with(
            4,
            2,
            clipboard_fails,
            std::future::pending::<Stop>(),
            None,
            Some(super_key::Check::GhosttyKeeps(vec![1, 9])),
        );
        expect_soon(
            &mut server,
            &ClientMsg::Notice(ghostty::KEEPS_HINT.to_string()),
        )
        .await;
        server
            .write_all(&encode(&ServerMsg::Clipboard("x".into())).unwrap())
            .await
            .unwrap();
        expect_soon(
            &mut server,
            &ClientMsg::ClipboardFailed("no clipboard tool found".into()),
        )
        .await;
    }

    /// A session on Omarchy whose terminal draws Ristretto, as attach leaves it: the `Follow`
    /// kept, having read Ristretto. The clipboard fails, so a
    /// clipboard message is answered and the test can tell when the session has read what came
    /// before it.
    fn following_ristretto() -> (tempfile::TempDir, Events, DuplexStream, Ran) {
        let home = omarchy_home("ristretto", &[("colors.toml", RISTRETTO_COLORS_TOML)]);
        let follow = omarchy::Follow::start(home.path(), &ristretto()).unwrap();
        let (events, server, task) = running_with(
            4,
            2,
            clipboard_fails,
            std::future::pending::<Stop>(),
            Some(follow),
            None,
        );
        (home, events, server, task)
    }

    /// Sends `msg` and waits until the session has handled it: a clipboard message behind it
    /// in the same write is answered only after it.
    async fn send_and_settle(server: &mut DuplexStream, msg: &ServerMsg) {
        let mut bytes = encode(msg).unwrap();
        bytes.extend(encode(&ServerMsg::Clipboard("settle".into())).unwrap());
        server.write_all(&bytes).await.unwrap();
        expect_soon(
            server,
            &ClientMsg::ClipboardFailed("no clipboard tool found".into()),
        )
        .await;
    }

    /// Lets several polls pass, then types a key: the key's message is the next thing the
    /// server reads only when no poll sent anything.
    async fn expect_nothing_sent(events: &Events, server: &mut DuplexStream) {
        tokio::time::sleep(FOLLOW_POLL * 5).await;
        events.unbounded_send(Ok(key('z'))).unwrap();
        expect_soon(
            server,
            &ClientMsg::Key(KeyEvent::press(Key::Char('z'), Mods::empty())),
        )
        .await;
    }

    fn set_catppuccin(home: &Path) {
        set_theme(
            home,
            "catppuccin",
            &[("colors.toml", CATPPUCCIN_COLORS_TOML)],
        );
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_watched_until_the_server_says_to_follow() {
        let (home, events, mut server, task) = following_ristretto();
        set_catppuccin(home.path());
        expect_nothing_sent(&events, &mut server).await;
        server
            .write_all(&encode(&ServerMsg::FollowColors(true)).unwrap())
            .await
            .unwrap();
        expect_soon(&mut server, &ClientMsg::Colors(catppuccin())).await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    /// The theme changed between attach and the message that turned following on. The client
    /// reads it once when following turns on rather than waiting for a change that already
    /// happened.
    #[tokio::test(start_paused = true)]
    async fn following_turned_on_sends_a_theme_change_made_since_attach() {
        let (home, _events, mut server, task) = following_ristretto();
        set_catppuccin(home.path());
        let asked = tokio::time::Instant::now();
        server
            .write_all(&encode(&ServerMsg::FollowColors(true)).unwrap())
            .await
            .unwrap();
        expect_soon(&mut server, &ClientMsg::Colors(catppuccin())).await;
        assert_eq!(
            tokio::time::Instant::now(),
            asked,
            "the theme is read when following turns on, not at the next poll"
        );
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn following_turned_on_sends_nothing_when_the_theme_is_the_one_attach_read() {
        let (_home, events, mut server, task) = following_ristretto();
        send_and_settle(&mut server, &ServerMsg::FollowColors(true)).await;
        expect_nothing_sent(&events, &mut server).await;
        drop(server);
        let (_, session) = task.await.unwrap();
        assert!(session.following);
    }

    /// The terminal draws Omarchy's background and foreground but its own colour in a palette
    /// slot, the way a Ghostty config that sets `palette` after the theme does. Attach sent the
    /// terminal's answers, and the theme has not changed, so following sends nothing: the file's
    /// palette wins only from the first change on.
    #[tokio::test(start_paused = true)]
    async fn following_turned_on_sends_nothing_when_the_theme_is_unchanged_since_attach() {
        let home = omarchy_home("ristretto", &[("colors.toml", RISTRETTO_COLORS_TOML)]);
        let mut answers = ristretto();
        answers.palette[4] = Some(Rgb {
            r: 0xff,
            g: 0x55,
            b: 0x55,
        });
        let follow = omarchy::Follow::start(home.path(), &answers).unwrap();
        let (events, mut server, task) = running_with(
            4,
            2,
            clipboard_fails,
            std::future::pending::<Stop>(),
            Some(follow),
            None,
        );
        send_and_settle(&mut server, &ServerMsg::FollowColors(true)).await;
        expect_nothing_sent(&events, &mut server).await;
        // A theme change is sent whole, the file's palette included.
        set_catppuccin(home.path());
        expect_soon(&mut server, &ClientMsg::Colors(catppuccin())).await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn an_omarchy_theme_change_sends_one_colours_message_within_a_poll() {
        let (home, events, mut server, task) = following_ristretto();
        send_and_settle(&mut server, &ServerMsg::FollowColors(true)).await;
        set_catppuccin(home.path());
        let changed = tokio::time::Instant::now();
        expect_soon(&mut server, &ClientMsg::Colors(catppuccin())).await;
        assert!(
            changed.elapsed() <= FOLLOW_POLL,
            "the change was sent {:?} after it was made",
            changed.elapsed()
        );
        expect_nothing_sent(&events, &mut server).await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    /// `omarchy-theme-set` with the theme already set replaces every file, so the stamp
    /// changes and the files are read, but the colours are the last read and nothing goes out.
    #[tokio::test(start_paused = true)]
    async fn a_theme_set_again_with_the_same_colours_sends_nothing() {
        let (home, events, mut server, task) = following_ristretto();
        send_and_settle(&mut server, &ServerMsg::FollowColors(true)).await;
        set_theme(
            home.path(),
            "ristretto",
            &[("colors.toml", RISTRETTO_COLORS_TOML)],
        );
        expect_nothing_sent(&events, &mut server).await;
        // Still watching: a real change after it is sent.
        set_catppuccin(home.path());
        expect_soon(&mut server, &ClientMsg::Colors(catppuccin())).await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    /// Off stops the poll and keeps the last read, so turning following on again sends only
    /// what differs from what the server was last told.
    #[tokio::test(start_paused = true)]
    async fn following_turned_off_stops_the_watch() {
        let (home, events, mut server, task) = following_ristretto();
        send_and_settle(&mut server, &ServerMsg::FollowColors(true)).await;
        send_and_settle(&mut server, &ServerMsg::FollowColors(false)).await;
        set_catppuccin(home.path());
        expect_nothing_sent(&events, &mut server).await;
        server
            .write_all(&encode(&ServerMsg::FollowColors(true)).unwrap())
            .await
            .unwrap();
        expect_soon(&mut server, &ClientMsg::Colors(catppuccin())).await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    /// A theme directory whose `colors.toml` is incomplete and which has no `ghostty.conf`
    /// cannot be read. Nothing is sent, the session goes on, and the next theme is followed.
    #[tokio::test(start_paused = true)]
    async fn an_unreadable_theme_file_sends_nothing_and_keeps_the_session() {
        let (home, events, mut server, task) = following_ristretto();
        send_and_settle(&mut server, &ServerMsg::FollowColors(true)).await;
        set_theme(
            home.path(),
            "broken",
            &[("colors.toml", "background = \"#1e1e2e\"\n")],
        );
        expect_nothing_sent(&events, &mut server).await;
        assert!(!task.is_finished(), "the session must keep going");
        set_catppuccin(home.path());
        expect_soon(&mut server, &ClientMsg::Colors(catppuccin())).await;
        drop(server);
        task.await.unwrap().0.unwrap();
    }

    /// Attach kept no `Follow`: the desktop is not Omarchy, or the terminal is not drawing
    /// Omarchy's theme. The server's word alone watches nothing.
    #[tokio::test(start_paused = true)]
    async fn a_session_with_no_follow_ignores_follow_colors_true() {
        let home = omarchy_home("ristretto", &[("colors.toml", RISTRETTO_COLORS_TOML)]);
        let (events, mut server, task) = running_with(
            4,
            2,
            clipboard_fails,
            std::future::pending::<Stop>(),
            None,
            None,
        );
        send_and_settle(&mut server, &ServerMsg::FollowColors(true)).await;
        set_catppuccin(home.path());
        expect_nothing_sent(&events, &mut server).await;
        drop(server);
        let (_, session) = task.await.unwrap();
        assert!(!session.following);
    }

    #[test]
    fn the_bell_writes_the_byte_that_rings_the_terminal() {
        let mut out = Vec::new();
        write_bell(&mut out).unwrap();
        assert_eq!(out, b"\x07");
    }
}
