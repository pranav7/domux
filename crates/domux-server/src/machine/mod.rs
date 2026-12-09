//! The server's half of decision 0069: a machine reached over ssh joins the Navigator. The pure
//! half, the wire format and the tree, is `domux_core::machine`.
//!
//! `serve` is the machine's side of a link. The local side is here: `Links` is what the core
//! knows about each machine's link, and `run` is the task that carries one attempt's frames
//! between ssh and the core. `spawn` starts the attempts, and `pty` is the PTY of a machine
//! pane, whose writes and resizes go over the link.

pub mod pty;
pub mod serve;
pub mod spawn;

use crate::api::forward::FollowUp;
use crate::core::{CoreMsg, JobReply};
use chrono::{DateTime, Local};
use domux_core::api::ApiError;
use domux_core::ids::{ClientId, PaneId, TabId};
use domux_core::machine::tree::Tree;
use domux_core::machine::wire::{
    encode, frame_head, json_error_head, Frame, FromLocal, FromMachine, LinkCall, LinkDecoder,
    LinkHello, Seen, KEEPALIVE_INTERVAL,
};
use domux_core::machine::{printed_before_link, version_mismatch, LinkState};
use domux_core::names::{BIN_NAME, PRODUCT_NAME};
use domux_core::proto::ClientMsg;
use domux_term::Size;
use serde_json::Value;
use spawn::LinkTransport;
use std::collections::{HashMap, VecDeque};
use std::pin::Pin;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// How many messages the core may queue for one link's writer.
pub const LINK_QUEUE: usize = 1024;

/// The longest line of ssh's that a toast or `machine list` shows, in characters.
pub const LINE_LIMIT: usize = 300;

/// How long the end of a link waits for ssh to exit once the link has ended, before it kills
/// ssh, and then for ssh's last lines once it has exited. A ProxyCommand that outlives ssh can
/// hold its stderr open, and a link that waited on it would never say it had ended.
const END_WAIT: Duration = Duration::from_secs(2);

/// A connect a handler asked for. The core runs it once the handler returns, because the link
/// task, the spawner and the deferred reply are the core's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connect {
    pub host: String,
    /// An attempt the user asked for, which shows ssh's lines as toasts and leaves
    /// `BACKGROUND_ENV` out of ssh's environment.
    pub foreground: bool,
    /// The call is answered when this connect is live, or with the reason it is not.
    pub carries_reply: bool,
}

/// A call this server sent over a link, waiting for its reply (decision 0069).
pub struct PendingCall {
    /// The caller waiting on the answer. `None` for a key, which is told on its hint row, and
    /// for a focus or zoom the core sent on its own.
    pub reply: Option<JobReply>,
    /// The client the call acts for here: the one a follow-up moves and a failure is told to.
    pub client: Option<ClientId>,
    pub follow_up: FollowUp,
    /// The call moves where input lands: a pane or tab made or closed, a swap, a focus or a
    /// zoom. Input bound for this machine's panes waits behind it.
    pub moves_input: bool,
    /// The call is a focus or zoom the copy made before the machine did. A tree from before it
    /// would move the copy back, so trees wait behind it.
    pub ahead: bool,
}

/// Input that waits for a machine's answer, with the tab it was typed in. It goes to that tab's
/// focused pane when it is let go, whatever the client has done since.
pub struct HeldInput {
    pub client: ClientId,
    pub tab: TabId,
    pub msg: ClientMsg,
}

/// How long input waits behind a call before it is sent anyway.
pub const HOLD_LIMIT: Duration = Duration::from_secs(5);

/// How long a link has to stay live after its first tree for its end to be tried again at once.
/// A link that ends sooner, such as a machine that says hello and then fails, counts as a failed
/// attempt and waits `retry_delay`, so it is not tried on every tick.
pub const STAYED_LIVE: Duration = Duration::from_secs(30);

/// The refusal for a call to a machine whose link is not live, with the last line ssh printed.
pub fn not_connected(host: &str, last_line: Option<&str>) -> ApiError {
    ApiError::unavailable(match last_line {
        Some(line) => format!("{host} is not connected: {}", after_host(host, line)),
        None => format!("{host} is not connected"),
    })
}

/// `line` without the host in front of it, for a sentence that names the host already. A
/// ProxyCommand often starts its lines with the host, as `devbox: stopped`, and
/// `devbox could not be reached: devbox: stopped` would say it twice.
pub fn after_host<'a>(host: &str, line: &'a str) -> &'a str {
    let machine = host.rsplit('@').next().unwrap_or(host);
    [host, machine]
        .iter()
        .find_map(|name| line.strip_prefix(name)?.strip_prefix(':'))
        .map(str::trim_start)
        .filter(|rest| !rest.is_empty())
        .unwrap_or(line)
}

/// What the core knows about one machine's link.
pub struct LinkRuntime {
    pub state: LinkState,
    /// Whether the current attempt is one the user asked for.
    pub foreground: bool,
    /// The current attempt. A message from any other attempt is dropped.
    pub attempt: u64,
    /// Attempts that failed one after another since a link last stayed live for
    /// `STAYED_LIVE`. A link that ends sooner counts as one more.
    pub failures: u32,
    /// When the current attempt's first tree arrived, which is when the link started to be of
    /// use. `None` before it.
    pub live_since: Option<DateTime<Local>>,
    /// The last tree this attempt sent could not be read or applied, so `last_line` says so and
    /// the copy is the one before it.
    pub tree_unreadable: bool,
    /// A toast has said this attempt sent a tree that could not be read. It says so once per
    /// attempt, however many such trees follow.
    pub unreadable_said: bool,
    /// When the tick tries again, for a link that is down.
    pub next_at: Option<DateTime<Local>>,
    /// The last line ssh printed, or the reason the link ended.
    pub last_line: Option<String>,
    /// The current attempt printed a line that says why, rather than only ssh's sign-off
    /// (`ssh_sign_off`), so a sign-off after it does not take its place.
    pub said_why: bool,
    /// What the link task writes to ssh. Dropping it ends the attempt: the task kills ssh.
    pub tx: Option<mpsc::Sender<FromLocal>>,
    /// The link task, which owns ssh.
    pub child_task: Option<JoinHandle<()>>,
    /// The sequence number of the last call or seen sent on this link.
    pub seq: u64,
    /// The sequence number of the last focus, zoom or seen sent on this link: a change the copy
    /// made before the machine did. A tree whose `through` is below it is kept back.
    pub ahead: u64,
    /// What the current attempt's first tree did for the callers waiting on it.
    pub first_tree: FirstTree,
    /// The hello the machine said on the live attempt: its version and what it can do. A call
    /// it cannot run is refused before it is sent (decision 0072).
    pub hello: Option<LinkHello>,
    /// Calls answered once the attempt is live and has sent its first tree, or with the reason
    /// it could not be reached.
    pub waiters: Vec<JobReply>,
    /// The panes this link watches, by local id, at the size each was last given. Empty while
    /// the link is not live: the machine forgets its watches when the link ends.
    pub watched: HashMap<PaneId, Size>,
    /// The size of the area each shown tab is laid out in, by local id, as the machine was last
    /// told it.
    pub areas: HashMap<TabId, Size>,
    /// The calls sent on this attempt that the machine has not answered yet, by sequence number.
    pub calls: HashMap<u64, PendingCall>,
    /// Keys, pastes and pointer events bound for a pane of this machine, which wait while a call
    /// that moves where input lands is in flight, so they reach the pane the call leaves behind.
    /// They go in order once the last such reply arrives, or after `HOLD_LIMIT`.
    pub held: VecDeque<HeldInput>,
    /// When the oldest held input started waiting.
    pub held_since: Option<DateTime<Local>>,
    /// The focused and zoomed pane of each tab of this machine, by local id, as the machine last
    /// said or was last told. A tab of the copy that differs has been moved here, and the move is
    /// sent.
    pub focus: HashMap<TabId, (PaneId, Option<PaneId>)>,
    /// The newest tree that came before the machine had seen the last change the copy made ahead
    /// of it. The machine sends no tree when only its `through` moved, so this is applied once no
    /// focus or zoom is in flight.
    pub kept_tree: Option<Tree>,
}

impl LinkRuntime {
    fn new() -> LinkRuntime {
        LinkRuntime {
            state: LinkState::Down,
            foreground: false,
            attempt: 0,
            failures: 0,
            live_since: None,
            tree_unreadable: false,
            unreadable_said: false,
            next_at: None,
            last_line: None,
            said_why: false,
            tx: None,
            child_task: None,
            seq: 0,
            ahead: 0,
            first_tree: FirstTree::Waiting,
            hello: None,
            waiters: Vec::new(),
            watched: HashMap::new(),
            areas: HashMap::new(),
            calls: HashMap::new(),
            held: VecDeque::new(),
            held_since: None,
            focus: HashMap::new(),
            kept_tree: None,
        }
    }

    /// Sends a call to the machine's handler with the next sequence number, and keeps `pending`
    /// until its reply arrives. A link that is not live, or whose queue is full, hands
    /// `pending` back with the reason, boxed because a pending call is large.
    pub fn call(
        &mut self,
        host: &str,
        method: &str,
        params: Value,
        pending: PendingCall,
    ) -> Result<(), Box<(PendingCall, ApiError)>> {
        let Some(tx) = self.tx.as_ref().filter(|_| self.state == LinkState::Live) else {
            return Err(Box::new((
                pending,
                not_connected(host, self.last_line.as_deref()),
            )));
        };
        let seq = self.seq + 1;
        let call = FromLocal::Call(LinkCall {
            seq,
            method: method.to_string(),
            params,
        });
        if let Err(e) = tx.try_send(call) {
            tracing::warn!("a call to {host} could not be queued: {e}");
            return Err(Box::new((
                pending,
                not_connected(host, self.last_line.as_deref()),
            )));
        }
        self.seq = seq;
        if pending.ahead {
            self.ahead = seq;
        }
        self.calls.insert(seq, pending);
        Ok(())
    }

    /// Tells the machine that the view here focused `pane`, named in the machine's ids, with the
    /// next sequence number.
    pub fn seen(&mut self, host: &str, pane: String) {
        let Some(tx) = self.tx.as_ref().filter(|_| self.state == LinkState::Live) else {
            return;
        };
        let seq = self.seq + 1;
        match tx.try_send(FromLocal::Seen(Seen { seq, pane })) {
            Ok(()) => {
                self.seq = seq;
                self.ahead = seq;
            }
            Err(e) => tracing::warn!("a seen for {host} could not be queued: {e}"),
        }
    }

    /// A tree from the machine: answered unless it is from before a change the copy made ahead of
    /// the machine, which it would undo; such a tree is kept, and the tree the machine sends
    /// before the reply replaces it. A tree from before any other call is applied: that call's
    /// change is simply not in it yet.
    pub fn take_tree(&mut self, tree: Tree) -> Option<Tree> {
        if tree.through < self.ahead {
            self.kept_tree = Some(tree);
            return None;
        }
        self.kept_tree = None;
        Some(tree)
    }

    /// The tree kept back, once no focus or zoom is in flight. The machine skips a tree that would
    /// differ from the last only in its `through`, so the newest tree it sent is the one that
    /// holds every call it has answered.
    pub fn settled_tree(&mut self) -> Option<Tree> {
        match self.calls.values().any(|call| call.ahead) {
            true => None,
            false => self.kept_tree.take(),
        }
    }

    /// Whether input bound for this machine's panes waits now.
    pub fn holds_input(&self) -> bool {
        self.calls.values().any(|call| call.moves_input)
    }

    /// Whether the held input has waited longer than `HOLD_LIMIT`.
    pub fn hold_expired(&self, now: DateTime<Local>) -> bool {
        self.held_since.is_some_and(|since| {
            now.signed_duration_since(since)
                .to_std()
                .is_ok_and(|waited| waited > HOLD_LIMIT)
        })
    }

    /// The held input, in order, to be run now. With `give_up`, the calls in flight hold no
    /// more input either: the machine is too slow to wait for.
    pub fn release(&mut self, give_up: bool) -> VecDeque<HeldInput> {
        if give_up {
            for call in self.calls.values_mut() {
                call.moves_input = false;
            }
        }
        self.held_since = None;
        std::mem::take(&mut self.held)
    }

    /// Every call in flight, which will not be answered now, and whether input was held behind
    /// them. The held input is dropped.
    pub fn abandon_calls(&mut self) -> (Vec<PendingCall>, bool) {
        let dropped = !self.held.is_empty();
        self.release(true);
        let calls = self.calls.drain().map(|(_, call)| call).collect();
        (calls, dropped)
    }

    /// Starts this attempt's calls from nothing: the machine numbers what it has seen per link.
    pub fn start_calls(&mut self) {
        self.seq = 0;
        self.ahead = 0;
        self.kept_tree = None;
        self.focus.clear();
    }

    /// Ends the attempt in flight, if there is one: the task sees its queue close, kills ssh
    /// and waits for it. Answers the link task, so a caller that has to know ssh is gone can
    /// wait for it.
    pub fn end_attempt(&mut self) -> Option<JoinHandle<()>> {
        self.tx = None;
        self.child_task.take()
    }

    /// Answers every waiter with `error`.
    pub fn refuse_waiters(&mut self, error: &ApiError) {
        for waiter in self.waiters.drain(..) {
            let _ = waiter
                .tx
                .send(domux_core::api::Response::err(waiter.id, error.clone()));
        }
    }
}

/// Every machine's link, by host. A machine with no entry has not been tried since this server
/// started, and reads as down.
#[derive(Default)]
pub struct Links {
    pub runtimes: HashMap<String, LinkRuntime>,
    next_attempt: u64,
}

impl Links {
    pub fn state(&self, host: &str) -> LinkState {
        self.runtimes
            .get(host)
            .map_or(LinkState::Down, |runtime| runtime.state)
    }

    /// Every machine's state, by host, for a frame: a machine with no entry has not been tried.
    pub fn states(&self) -> HashMap<String, LinkState> {
        self.runtimes
            .iter()
            .map(|(host, runtime)| (host.clone(), runtime.state))
            .collect()
    }

    pub fn last_line(&self, host: &str) -> Option<&str> {
        self.runtimes.get(host)?.last_line.as_deref()
    }

    /// The refusal for a call that needs `capability` on `host`, when the hello `host` said on
    /// its live link does not name it. `doing` says what the call does, as in "rename a
    /// project". A link that is not live has no hello to go by, and is refused elsewhere.
    pub fn lacks(&self, host: &str, capability: &str, doing: &str) -> Option<ApiError> {
        self.lacks_unless(host, capability, doing, None)
    }

    /// `lacks`, with a way round that works on the machine as it is, such as "give the full
    /// path", said before the install.
    pub fn lacks_unless(
        &self,
        host: &str,
        capability: &str,
        doing: &str,
        instead: Option<&str>,
    ) -> Option<ApiError> {
        let runtime = self.runtimes.get(host)?;
        let hello = runtime
            .hello
            .as_ref()
            .filter(|_| runtime.state == LinkState::Live)?;
        let instead = instead.map(|it| format!("{it}, or ")).unwrap_or_default();
        (!hello.can(capability)).then(|| {
            ApiError::unavailable(format!(
                "{host} runs {PRODUCT_NAME} {}, which cannot {doing}; {instead}install {PRODUCT_NAME} {} there",
                hello.version,
                domux_core::VERSION
            ))
        })
    }

    /// The runtime of `host`, made when there is none.
    pub fn runtime(&mut self, host: &str) -> &mut LinkRuntime {
        self.runtimes
            .entry(host.to_string())
            .or_insert_with(LinkRuntime::new)
    }

    /// The runtime of `host` while `attempt` is its current attempt.
    pub fn current(&mut self, host: &str, attempt: u64) -> Option<&mut LinkRuntime> {
        self.runtimes
            .get_mut(host)
            .filter(|runtime| runtime.attempt == attempt)
    }

    /// A number no attempt has had.
    pub fn next_attempt(&mut self) -> u64 {
        self.next_attempt += 1;
        self.next_attempt
    }
}

/// The sentence that ends a link to a machine whose server answered `link.open` with an error
/// line: a domux from before the link.
pub fn knows_no_link(host: &str) -> String {
    let ours = domux_core::VERSION;
    format!(
        "{host} has a {PRODUCT_NAME} that does not know the link; run {BIN_NAME} machine add {host} to install {PRODUCT_NAME} {ours} there"
    )
}

/// The sentence that refuses a caller when a machine's first tree could not be read. The link
/// stays up, and the next tree this build can read replaces the copy.
pub fn unreadable_tree(host: &str) -> String {
    format!(
        "{host} sent its projects in a form this {PRODUCT_NAME} cannot read; run the same {PRODUCT_NAME} version on both machines"
    )
}

/// What an attempt's first tree did for the callers waiting on the connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstTree {
    /// No tree yet, so a caller waits for one.
    Waiting,
    /// A tree arrived, so the copy holds the machine's projects and a caller is answered at once.
    Read,
    /// The first tree could not be read, so a caller is refused with `unreadable_tree`.
    Unreadable,
}

/// How one attempt ended, as the link task sees it.
enum Outcome {
    /// The core dropped the link, so nobody is told.
    Dropped,
    /// The link ended, with the sentence that says why when this side ended it.
    Ended(Option<String>),
}

/// Carries one attempt: writes this build's hello, reads ssh's stderr into `LinkLine`s and
/// the machine's frames into `LinkOpened` and `LinkIn`, and writes what the core queues on
/// `rx`. At the end it waits for ssh and sends `LinkEnded`. A link the core dropped, by
/// closing `rx`, kills ssh and sends nothing.
pub async fn run(
    host: String,
    attempt: u64,
    transport: LinkTransport,
    rx: mpsc::Receiver<FromLocal>,
    core_tx: mpsc::Sender<CoreMsg>,
) {
    let LinkTransport {
        reader,
        writer,
        stderr,
        mut child,
    } = transport;
    let lines = forward_lines(stderr, &host, attempt, &core_tx);
    let link = carry(&host, attempt, reader, writer, rx, &core_tx);
    tokio::pin!(lines, link);
    let mut lines_done = false;
    let outcome = loop {
        tokio::select! {
            outcome = &mut link => break outcome,
            () = &mut lines, if !lines_done => lines_done = true,
        }
    };
    let reason = match outcome {
        Outcome::Dropped => {
            if let Some(child) = child.as_mut() {
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
            return;
        }
        Outcome::Ended(reason) => reason,
    };
    if let Some(child) = child.as_mut() {
        // A link this side ended still has ssh running. One the machine ended has an ssh on its
        // way out, which gets a moment before it is killed too.
        if reason.is_some() {
            let _ = child.start_kill();
        }
        if tokio::time::timeout(END_WAIT, child.wait()).await.is_err() {
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }
    if !lines_done {
        let _ = tokio::time::timeout(END_WAIT, &mut lines).await;
    }
    let _ = core_tx
        .send(CoreMsg::LinkEnded {
            host: host.clone(),
            attempt,
            reason,
        })
        .await;
}

/// Sends each line ssh prints to the core: trimmed, with no control characters, cut at
/// `LINE_LIMIT`, and none when it is blank.
async fn forward_lines(
    stderr: Option<Pin<Box<dyn AsyncRead + Send>>>,
    host: &str,
    attempt: u64,
    core_tx: &mpsc::Sender<CoreMsg>,
) {
    let Some(stderr) = stderr else {
        return;
    };
    let mut stderr = BufReader::new(stderr);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match stderr.read_until(b'\n', &mut buf).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let Some(line) = clean_line(&buf) else {
            continue;
        };
        let sent = core_tx
            .send(CoreMsg::LinkLine {
                host: host.to_string(),
                attempt,
                line,
            })
            .await;
        if sent.is_err() {
            return;
        }
    }
}

/// One line of ssh's as a toast shows it, or `None` for a blank one.
fn clean_line(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    let line: String = without_escapes(&text)
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(LINE_LIMIT)
        .collect();
    (!line.is_empty()).then_some(line)
}

/// `text` with every escape sequence taken out whole: a CSI sequence up to its final byte, an
/// OSC sequence up to its BEL or string terminator, and any other escape up to its final
/// byte. A ProxyCommand that colours its output must not leave `[1m` in a
/// toast.
fn without_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            // CSI: parameter and intermediate bytes, then one final byte in @ to ~.
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            // OSC: up to BEL, or ESC \\.
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            // Any other escape: intermediate bytes, then one final byte.
            Some(c) if (' '..='/').contains(&c) => {
                for c in chars.by_ref() {
                    if !(' '..='/').contains(&c) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Writes and reads frames until either side ends the link.
async fn carry(
    host: &str,
    attempt: u64,
    reader: Pin<Box<dyn AsyncRead + Send>>,
    mut writer: Pin<Box<dyn AsyncWrite + Send>>,
    mut rx: mpsc::Receiver<FromLocal>,
    core_tx: &mpsc::Sender<CoreMsg>,
) -> Outcome {
    let write = async move {
        let hello = encode(&FromLocal::Hello(LinkHello::ours())).map_err(std::io::Error::other)?;
        writer.write_all(&hello).await?;
        writer.flush().await?;
        // The machine closes a link that has gone quiet for `KEEPALIVE_SILENCE`, so a link
        // whose laptop vanished does not stay open there.
        let start = tokio::time::Instant::now() + KEEPALIVE_INTERVAL;
        let mut keepalive = tokio::time::interval_at(start, KEEPALIVE_INTERVAL);
        loop {
            let msg = tokio::select! {
                msg = rx.recv() => match msg {
                    Some(msg) => msg,
                    None => break,
                },
                _ = keepalive.tick() => FromLocal::Keepalive,
            };
            match encode(&msg) {
                Ok(frame) => {
                    writer.write_all(&frame).await?;
                    writer.flush().await?;
                }
                Err(e) => tracing::warn!("a message to the machine could not be encoded: {e}"),
            }
        }
        std::io::Result::Ok(())
    };
    let read = read_frames(host, attempt, reader, core_tx);
    tokio::select! {
        written = write => match written {
            Ok(()) => Outcome::Dropped,
            // ssh is gone, and its reader ends with it.
            Err(e) => {
                tracing::debug!("the link to {host} could not be written: {e}");
                Outcome::Ended(None)
            }
        },
        reason = read => Outcome::Ended(reason),
    }
}

/// Reads the machine's frames: a hello first, then the rest, each sent to the core. Answers the
/// sentence that ends the link when this side ends it, and `None` when the machine did.
async fn read_frames(
    host: &str,
    attempt: u64,
    mut reader: Pin<Box<dyn AsyncRead + Send>>,
    core_tx: &mpsc::Sender<CoreMsg>,
) -> Option<String> {
    let mut decoder = LinkDecoder::default();
    let mut buf = vec![0u8; 64 * 1024];
    let mut opened = false;
    let mut first = true;
    loop {
        loop {
            let (kind, body) = match decoder.next_frame() {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(e) => {
                    return Some(format!(
                        "{host} sent a link this {PRODUCT_NAME} cannot read: {e}"
                    ))
                }
            };
            let msg = match FromMachine::from_frame(kind, &body) {
                Ok(Some(msg)) => msg,
                // A type this build does not know (`wire`).
                Ok(None) => continue,
                // The copy stays as the last tree left it, and the next tree replaces it.
                Err(e) if kind == FromMachine::TREE_KIND => {
                    tracing::warn!(
                        "a tree from {host} could not be read, so the copy is kept: {e}"
                    );
                    // Every one is reported: the copy stops following the machine, and the
                    // user is told why.
                    if opened {
                        let unreadable = CoreMsg::LinkTreeUnreadable {
                            host: host.to_string(),
                            attempt,
                        };
                        if core_tx.send(unreadable).await.is_err() {
                            return None;
                        }
                    }
                    continue;
                }
                Err(e) => {
                    return Some(format!(
                        "{host} sent a link this {PRODUCT_NAME} cannot read: {e}"
                    ))
                }
            };
            let to_core = match (opened, msg) {
                (false, FromMachine::Hello(hello)) => {
                    if let Some(sentence) = version_mismatch(host, &hello) {
                        return Some(sentence);
                    }
                    opened = true;
                    CoreMsg::LinkOpened {
                        host: host.to_string(),
                        attempt,
                        hello,
                    }
                }
                (false, _) => {
                    return Some(format!("{host} did not start the link with a hello"));
                }
                (true, msg) => CoreMsg::LinkIn {
                    host: host.to_string(),
                    attempt,
                    msg,
                },
            };
            if core_tx.send(to_core).await.is_err() {
                return None;
            }
        }
        let n = match reader.read(&mut buf).await {
            Ok(0) => return None,
            Ok(n) => n,
            Err(e) => {
                tracing::debug!("the link from {host} could not be read: {e}");
                return None;
            }
        };
        if first && json_error_head(buf[0]) {
            return Some(knows_no_link(host));
        }
        if first && !frame_head(buf[0]) {
            return Some(printed_before_link(host, &buf[..n]));
        }
        first = false;
        decoder.push(&buf[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domux_core::machine::tree::Tree;
    use domux_core::machine::wire::{Decoded, LINK_VERSION};

    /// A transport whose reader gives `stdout` and whose stderr gives `stderr`, and the far
    /// end of its writer.
    fn transport(stdout: Vec<u8>, stderr: &str) -> (LinkTransport, tokio::io::DuplexStream) {
        let (writer, far) = tokio::io::duplex(64 * 1024);
        let transport = LinkTransport {
            reader: Box::pin(std::io::Cursor::new(stdout)),
            writer: Box::pin(writer),
            stderr: Some(Box::pin(std::io::Cursor::new(stderr.as_bytes().to_vec()))),
            child: None,
        };
        (transport, far)
    }

    /// Runs one attempt to its end and answers everything it told the core.
    async fn messages(transport: LinkTransport) -> Vec<CoreMsg> {
        let (core_tx, mut core_rx) = mpsc::channel(64);
        let (_tx, rx) = mpsc::channel(8);
        run("devbox".to_string(), 3, transport, rx, core_tx).await;
        std::iter::from_fn(|| core_rx.try_recv().ok()).collect()
    }

    fn frame(msg: &FromMachine) -> Vec<u8> {
        encode(msg).unwrap()
    }

    fn ended(msgs: &[CoreMsg]) -> Option<String> {
        match msgs.last() {
            Some(CoreMsg::LinkEnded {
                host,
                attempt: 3,
                reason,
            }) if host == "devbox" => reason.clone(),
            _ => panic!("the attempt did not end with LinkEnded"),
        }
    }

    #[tokio::test]
    async fn the_link_task_says_its_hello_first() {
        let (writer, mut far) = tokio::io::duplex(64 * 1024);
        // The machine says nothing until the test has read what the task wrote.
        let (reader, stdout) = tokio::io::duplex(64);
        let transport = LinkTransport {
            reader: Box::pin(reader),
            writer: Box::pin(writer),
            stderr: None,
            child: None,
        };
        let (core_tx, _core_rx) = mpsc::channel(64);
        let (_tx, rx) = mpsc::channel(8);
        let task = tokio::spawn(run("devbox".to_string(), 3, transport, rx, core_tx));

        let mut decoder = LinkDecoder::default();
        let mut buf = vec![0u8; 1024];
        let first = loop {
            if let Some(decoded) = decoder.next::<FromLocal>().unwrap() {
                break decoded;
            }
            let n = tokio::time::timeout(Duration::from_secs(5), far.read(&mut buf))
                .await
                .expect("the task wrote within the deadline")
                .unwrap();
            assert!(n > 0, "the task wrote nothing");
            decoder.push(&buf[..n]);
        };

        assert_eq!(first, Decoded::Message(FromLocal::Hello(LinkHello::ours())));
        drop(stdout);
        task.await.unwrap();
    }

    /// The machine closes a link that has gone quiet, so the link task speaks every
    /// `KEEPALIVE_INTERVAL` even when the core has nothing to send.
    #[tokio::test(start_paused = true)]
    async fn the_link_task_sends_a_keepalive_while_the_core_says_nothing() {
        let (writer, mut far) = tokio::io::duplex(64 * 1024);
        let (reader, _stdout) = tokio::io::duplex(64);
        let transport = LinkTransport {
            reader: Box::pin(reader),
            writer: Box::pin(writer),
            stderr: None,
            child: None,
        };
        let (core_tx, _core_rx) = mpsc::channel(64);
        let (_tx, rx) = mpsc::channel(8);
        let _task = tokio::spawn(run("devbox".to_string(), 3, transport, rx, core_tx));

        let mut decoder = LinkDecoder::default();
        let mut buf = vec![0u8; 1024];
        let mut read = Vec::new();
        let started = tokio::time::Instant::now();
        while read.len() < 2 {
            if let Some(Decoded::Message(msg)) = decoder.next::<FromLocal>().unwrap() {
                read.push((msg, started.elapsed()));
                continue;
            }
            let n = far.read(&mut buf).await.unwrap();
            assert!(n > 0, "the task ended");
            decoder.push(&buf[..n]);
        }

        assert_eq!(read[0].0, FromLocal::Hello(LinkHello::ours()));
        assert_eq!(read[1].0, FromLocal::Keepalive);
        assert_eq!(read[1].1, KEEPALIVE_INTERVAL);
    }

    #[tokio::test]
    async fn the_lines_ssh_prints_reach_the_core_trimmed_and_cut() {
        let long = "x".repeat(LINE_LIMIT + 50);
        let stderr = format!(
            "  Starting devbox\r\n\n   \nwaiting \u{1b}[1;32mnow\u{1b}[0m\n\u{1b}]0;title\u{7}ready \u{1b}]8;;https://x\u{1b}\\link\u{1b}(B\n{long}\n"
        );
        let (transport, _far) = transport(Vec::new(), &stderr);
        let msgs = messages(transport).await;
        let lines: Vec<&str> = msgs
            .iter()
            .filter_map(|m| match m {
                CoreMsg::LinkLine { line, .. } => Some(line.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            lines,
            [
                "Starting devbox",
                "waiting now",
                "ready link",
                "x".repeat(LINE_LIMIT).as_str()
            ]
        );
        assert_eq!(ended(&msgs), None, "the machine ended it, so no sentence");
    }

    #[tokio::test]
    async fn an_error_line_where_a_hello_belongs_says_the_machine_knows_no_link() {
        let (transport, _far) = transport(b"{\"error\":{}}\n".to_vec(), "");
        let msgs = messages(transport).await;
        assert_eq!(
            ended(&msgs).unwrap(),
            format!(
                "devbox has a domux that does not know the link; run domux machine add devbox to install domux {} there",
                domux_core::VERSION
            )
        );
    }

    /// Every tree that does not read is reported and skipped, and the trees around it still
    /// reach the core.
    #[tokio::test]
    async fn a_tree_that_does_not_read_is_skipped_and_the_link_goes_on() {
        let good = Tree {
            through: 2,
            ..Tree::default()
        };
        let bad = |stdout: &mut Vec<u8>| {
            stdout.extend_from_slice(&3u32.to_be_bytes());
            stdout.extend_from_slice(&[FromMachine::TREE_KIND, b'{', b'x']);
        };
        let mut stdout = frame(&FromMachine::Hello(LinkHello::ours()));
        bad(&mut stdout);
        stdout.extend(frame(&FromMachine::Tree(good.clone())));
        bad(&mut stdout);
        let (transport, _far) = transport(stdout, "");

        let msgs = messages(transport).await;

        assert!(
            matches!(&msgs[0], CoreMsg::LinkOpened { hello, .. } if hello.link == LINK_VERSION)
        );
        assert!(
            matches!(&msgs[1], CoreMsg::LinkTreeUnreadable { host, attempt: 3 } if host == "devbox"),
            "the first tree did not read, and the core heard of it"
        );
        assert!(
            matches!(&msgs[2], CoreMsg::LinkIn { msg: FromMachine::Tree(tree), .. } if *tree == good),
            "the good tree after the bad one reached the core"
        );
        assert!(
            matches!(&msgs[3], CoreMsg::LinkTreeUnreadable { host, attempt: 3 } if host == "devbox"),
            "the second bad tree was reported too"
        );
        assert_eq!(msgs.len(), 5);
        assert_eq!(ended(&msgs), None);
    }

    #[tokio::test]
    async fn text_where_the_link_belongs_names_a_shell_startup_file() {
        let mut stdout = b"Welcome to devbox\n".to_vec();
        stdout.extend(frame(&FromMachine::Hello(LinkHello::ours())));
        let (transport, _far) = transport(stdout, "");
        let msgs = messages(transport).await;
        assert_eq!(
            ended(&msgs).unwrap(),
            printed_before_link("devbox", b"Welcome to devbox")
        );
        assert_eq!(msgs.len(), 1, "nothing but the end reached the core");
    }

    #[tokio::test]
    async fn a_first_frame_that_is_no_hello_ends_the_link() {
        let (transport, _far) = transport(frame(&FromMachine::Tree(Tree::default())), "");
        let msgs = messages(transport).await;
        assert_eq!(
            ended(&msgs).unwrap(),
            "devbox did not start the link with a hello"
        );
    }

    #[tokio::test]
    async fn a_link_the_core_drops_ends_without_a_word() {
        let (core_tx, mut core_rx) = mpsc::channel(64);
        let (tx, rx) = mpsc::channel(8);
        // The far end stays open, so the reader never ends on its own.
        let (reader, _far) = tokio::io::duplex(64);
        let transport = LinkTransport {
            reader: Box::pin(reader),
            writer: Box::pin(tokio::io::sink()),
            stderr: None,
            child: None,
        };
        let task = tokio::spawn(run("devbox".to_string(), 3, transport, rx, core_tx));
        drop(tx);
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the task ended")
            .unwrap();
        assert!(core_rx.try_recv().is_err(), "the core was told something");
    }

    /// A live runtime whose link writes to the receiver answered.
    fn live() -> (LinkRuntime, mpsc::Receiver<FromLocal>) {
        let (tx, rx) = mpsc::channel(8);
        let mut runtime = LinkRuntime::new();
        runtime.state = LinkState::Live;
        runtime.tx = Some(tx);
        (runtime, rx)
    }

    /// A call that moves input and nothing else, such as a split.
    fn pending() -> PendingCall {
        PendingCall {
            reply: None,
            client: None,
            follow_up: FollowUp::None,
            moves_input: true,
            ahead: false,
        }
    }

    /// A focus the copy made before the machine.
    fn focus() -> PendingCall {
        PendingCall {
            ahead: true,
            ..pending()
        }
    }

    fn tree(through: u64) -> Tree {
        Tree {
            through,
            ..Tree::default()
        }
    }

    /// A focus the copy made first would be undone by a tree from before the machine made it.
    #[test]
    fn a_tree_older_than_the_last_focus_is_not_applied() {
        let (mut runtime, mut rx) = live();
        runtime
            .call("devbox", "pane.focus", Value::Null, focus())
            .map_err(|refused| refused.1)
            .unwrap();
        assert!(matches!(
            rx.try_recv(),
            Ok(FromLocal::Call(LinkCall { seq: 1, .. }))
        ));

        assert_eq!(
            runtime.take_tree(tree(0)),
            None,
            "a tree from before the focus"
        );
        assert_eq!(
            runtime.settled_tree(),
            None,
            "kept while the focus is in flight"
        );
        assert_eq!(runtime.take_tree(tree(1)), Some(tree(1)));
        runtime.calls.clear();
        assert_eq!(
            runtime.settled_tree(),
            None,
            "the tree that held the focus replaced the one kept"
        );
    }

    /// A split changes nothing in the copy until its tree comes, so a tree from before it is
    /// still news: an agent row keeps updating while a slow call runs.
    #[test]
    fn a_tree_older_than_a_call_the_copy_did_not_make_first_is_applied() {
        let (mut runtime, _rx) = live();
        runtime
            .call("devbox", "workspace.create", Value::Null, pending())
            .map_err(|refused| refused.1)
            .unwrap();

        assert_eq!(runtime.take_tree(tree(0)), Some(tree(0)));
    }

    #[test]
    fn a_seen_keeps_back_the_trees_from_before_it() {
        let (mut runtime, _rx) = live();
        runtime.seen("devbox", "p_0001".into());

        assert_eq!(runtime.take_tree(tree(0)), None);
        assert_eq!(runtime.take_tree(tree(1)), Some(tree(1)));
    }

    /// The machine sends no tree for a focus that changed nothing, so the tree kept back is the
    /// newest there is once the reply has come.
    #[test]
    fn a_kept_tree_is_applied_once_no_focus_is_in_flight() {
        let (mut runtime, _rx) = live();
        runtime
            .call("devbox", "pane.focus", Value::Null, focus())
            .map_err(|refused| refused.1)
            .unwrap();
        runtime
            .call("devbox", "workspace.create", Value::Null, pending())
            .map_err(|refused| refused.1)
            .unwrap();
        assert_eq!(runtime.take_tree(tree(0)), None);

        runtime.calls.remove(&1);

        assert_eq!(
            runtime.settled_tree(),
            Some(tree(0)),
            "a slow call that is no focus keeps nothing back"
        );
        assert_eq!(runtime.settled_tree(), None);
    }

    #[test]
    fn input_waits_only_behind_a_call_that_moves_it() {
        let (mut runtime, _rx) = live();
        let slow = PendingCall {
            moves_input: false,
            ..pending()
        };
        runtime
            .call("devbox", "workspace.create", Value::Null, slow)
            .map_err(|refused| refused.1)
            .unwrap();
        assert!(!runtime.holds_input());

        runtime
            .call("devbox", "pane.split", Value::Null, pending())
            .map_err(|refused| refused.1)
            .unwrap();
        assert!(runtime.holds_input());

        runtime.release(true);
        assert!(
            !runtime.holds_input(),
            "a call given up on holds no more input"
        );
    }

    #[test]
    fn after_host_drops_the_host_a_line_starts_with() {
        assert_eq!(after_host("devbox", "devbox: stopped"), "stopped");
        assert_eq!(after_host("you@devbox", "devbox: stopped"), "stopped");
        assert_eq!(after_host("you@devbox", "you@devbox: stopped"), "stopped");
        assert_eq!(
            after_host("devbox", "devboxes: stopped"),
            "devboxes: stopped"
        );
        assert_eq!(after_host("devbox", "devbox:"), "devbox:");
        assert_eq!(
            after_host("devbox", "Connection closed by UNKNOWN port 65535"),
            "Connection closed by UNKNOWN port 65535"
        );
    }

    #[test]
    fn a_call_to_a_link_that_is_not_live_is_refused_with_the_last_line() {
        let mut runtime = LinkRuntime::new();
        runtime.last_line = Some("devbox is asleep".into());
        let refused = runtime.call("devbox", "pane.split", Value::Null, pending());
        let Err(refused) = refused else {
            panic!("a call went to a link that is down");
        };
        assert_eq!(
            refused.1.message,
            "devbox is not connected: devbox is asleep"
        );
        assert!(runtime.calls.is_empty());
        assert_eq!(runtime.seq, 0);
    }

    #[test]
    fn a_machine_nobody_tried_reads_as_down() {
        let links = Links::default();
        assert_eq!(links.state("devbox"), LinkState::Down);
        assert_eq!(links.last_line("devbox"), None);
    }
}
