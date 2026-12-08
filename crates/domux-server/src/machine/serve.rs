//! The machine's half of a link (decision 0069): what this server sends a domux on another machine
//! that opened a link to it with `link.open`. `socket::control` hands the connection to
//! `run`, which carries frames between the socket and the core; the core keeps each link's
//! state in `Served` and decides what goes out and when.

use crate::core::CoreMsg;
use crate::facts::FactRegistry;
use crate::pane::PaneRuntime;
use domux_core::facts::{FactKey, FACT_BRANCH, FACT_PR};
use domux_core::ids::{PaneId, TabId};
use domux_core::machine::tree::{Tree, TreeAgent, TreePane, TreeProject, TreeTab, TreeWorkspace};
use domux_core::machine::wire::{
    encode, Decoded, FocusDir, FocusRequest, FromLocal, FromMachine, LinkDecoder, LinkHello,
    LinkReply, KEEPALIVE_SILENCE, LINK_VERSION,
};
use domux_core::model::{Model, Rect};
use domux_core::theme::TerminalColors;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};

/// How many messages a link's writer may fall behind before the link is closed.
///
/// A pane's output stops short of that: it takes the queue only while more than an eighth of
/// it is free (`OUTPUT_RESERVE`), and output that finds less is dropped and its pane sent a
/// fresh screen once there is room. The rest is kept for the trees, the replies and the focus
/// requests, so a link closes only when even those fall that far behind: a writer that has
/// stopped, not one that is slow.
pub const SERVED_QUEUE: usize = 1024;

/// The part of a link's queue that a pane's output and screens leave free, as a divisor: an
/// eighth.
const OUTPUT_RESERVE: usize = 8;

/// The shortest time between two trees on one link.
pub const TREE_INTERVAL: Duration = Duration::from_millis(100);

/// One served link, numbered by the core. A higher number is a newer link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ServedId(pub u64);

/// What became of a pane's output or screen on a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    Sent,
    /// It was dropped, and the pane gets a fresh screen when the link has room.
    Stale,
}

/// What the core knows about one served link.
pub struct ServedLink {
    pub tx: mpsc::Sender<FromMachine>,
    /// Whether the local side's hello has arrived. Nothing but our own hello goes out before.
    pub hello_seen: bool,
    /// The highest sequence number of a call from this link whose reply is queued or sent,
    /// which the next tree carries as `through`. It moves when the reply is queued rather than
    /// when the call is dispatched, because a handler that defers its answer changes the model
    /// only when its job finishes: the tree in the reply's slot is the first that holds it.
    pub through: u64,
    /// The last tree sent, encoded with `through` at 0, so a tree that differs from it only in
    /// its call number is not sent again.
    pub last_tree: Vec<u8>,
    /// When the last tree went out.
    pub tree_at: Option<Instant>,
    /// Replies waiting for the next slot, oldest first. Each goes out after the tree that
    /// holds its change.
    pub replies: Vec<LinkReply>,
    /// The panes the other side shows, whose output goes out as it arrives.
    pub watched: HashSet<PaneId>,
    /// Watched panes whose output was dropped, each owed a fresh screen.
    pub stale: HashSet<PaneId>,
    /// The colours the other side's terminal answered with.
    pub colours: Option<TerminalColors>,
    /// The area each tab is laid out in on the other side.
    pub areas: HashMap<TabId, Rect>,
    /// When a person on the other side last acted on this link (input, a seen, a watch or a
    /// call), as `Model::next_activity` numbers it, so it orders against the clients here.
    pub active_seq: u64,
}

/// A link's writer is gone or too far behind, so the link is closed.
struct Closed;

impl ServedLink {
    fn new(tx: mpsc::Sender<FromMachine>) -> ServedLink {
        ServedLink {
            tx,
            hello_seen: false,
            through: 0,
            last_tree: Vec::new(),
            tree_at: None,
            replies: Vec::new(),
            watched: HashSet::new(),
            stale: HashSet::new(),
            colours: None,
            areas: HashMap::new(),
            active_seq: 0,
        }
    }

    /// Whether the link is live and its last tree is at least `TREE_INTERVAL` old.
    fn due(&self, now: Instant) -> bool {
        self.hello_seen
            && self
                .tree_at
                .is_none_or(|at| now.saturating_duration_since(at) >= TREE_INTERVAL)
    }

    /// Whether a pane's output or screen may take the queue now: more than the reserve is free.
    fn has_room(&self) -> bool {
        self.tx.capacity() > self.tx.max_capacity() / OUTPUT_RESERVE
    }

    /// Sends a pane's output as it arrives, after the core has fed its own emulator. Output
    /// that finds no room is dropped and the pane is marked stale; so is the output of a pane
    /// already stale, which would otherwise land on a screen missing what came before it.
    pub fn send_output(&mut self, pane: &PaneId, bytes: &[u8]) -> Sent {
        if self.stale.contains(pane) {
            return Sent::Stale;
        }
        self.send_pane(
            pane,
            FromMachine::Output {
                pane: pane.0.clone(),
                bytes: bytes.to_vec(),
            },
        )
    }

    /// Sends a pane's screen, which replaces whatever the other side drew for it.
    pub fn send_screen(&mut self, pane: &PaneId, bytes: Vec<u8>) -> Sent {
        let sent = self.send_pane(
            pane,
            FromMachine::Screen {
                pane: pane.0.clone(),
                bytes,
            },
        );
        if sent == Sent::Sent {
            self.stale.remove(pane);
        }
        sent
    }

    fn send_pane(&mut self, pane: &PaneId, msg: FromMachine) -> Sent {
        if self.has_room() && self.tx.try_send(msg).is_ok() {
            return Sent::Sent;
        }
        self.stale.insert(pane.clone());
        Sent::Stale
    }

    /// Sends each stale pane a fresh screen while the link has room. `screen` encodes one,
    /// and is asked only for a pane that is sent.
    pub fn flush(&mut self, mut screen: impl FnMut(&PaneId) -> Vec<u8>) {
        let stale: Vec<PaneId> = self.stale.iter().cloned().collect();
        for pane in stale {
            if !self.has_room() || self.send_screen(&pane, screen(&pane)) == Sent::Stale {
                break;
            }
        }
    }

    fn send(&self, msg: FromMachine) -> Result<(), Closed> {
        self.tx.try_send(msg).map_err(|e| {
            if let mpsc::error::TrySendError::Full(_) = e {
                tracing::warn!("a link fell {SERVED_QUEUE} messages behind, so it is closed");
            }
            Closed
        })
    }

    /// The tree when `doc` differs from the last one sent, then every reply waiting for it.
    fn slot(&mut self, tree: &Tree, doc: &[u8], now: Instant) -> Result<(), Closed> {
        if doc != self.last_tree.as_slice() {
            let mut sent = tree.clone();
            sent.through = self.through;
            self.send(FromMachine::Tree(sent))?;
            self.last_tree = doc.to_vec();
            self.tree_at = Some(now);
        }
        for reply in std::mem::take(&mut self.replies) {
            self.send(FromMachine::Reply(reply))?;
        }
        Ok(())
    }
}

/// Every link served from this server, and what their trees say about passthrough keys.
#[derive(Default)]
pub struct Served {
    pub links: HashMap<ServedId, ServedLink>,
    /// The panes where a program holds the passthrough keys, read on the tick while a link is
    /// served (decision 0054).
    pub holds: HashSet<PaneId>,
    next: u64,
}

impl Served {
    /// A new link, which is sent this build's hello at once.
    pub fn open(&mut self, tx: mpsc::Sender<FromMachine>) -> ServedId {
        let id = ServedId(self.next);
        self.next += 1;
        let link = ServedLink::new(tx);
        if link.send(FromMachine::Hello(LinkHello::ours())).is_ok() {
            self.links.insert(id, link);
        }
        id
    }

    /// The local side's hello. A link version other than this build's closes the link, and
    /// the local side words the sentence. True when the link is live.
    pub fn hello(&mut self, id: ServedId, hello: &LinkHello) -> bool {
        if hello.link != LINK_VERSION {
            tracing::info!(
                "a link from domux {} with link version {} was closed, because this domux reads link version {LINK_VERSION}",
                hello.version,
                hello.link
            );
            self.links.remove(&id);
            return false;
        }
        match self.links.get_mut(&id) {
            Some(link) => {
                link.hello_seen = true;
                true
            }
            None => false,
        }
    }

    /// Queues a call's reply for the link's next slot, and moves the link's `through` to the
    /// call, so the tree in that slot says it holds the call's result. A deferred call can
    /// finish after a later one, and `through` never moves back.
    pub fn reply(&mut self, id: ServedId, reply: LinkReply) {
        if let Some(link) = self.links.get_mut(&id) {
            link.through = link.through.max(reply.seq);
            link.replies.push(reply);
        }
    }

    /// The local view focused `pane` (`FromLocal::Seen`): the next tree carries `seq` as
    /// `through`, as it does for a call whose reply is queued.
    pub fn seen(&mut self, id: ServedId, seq: u64) {
        if let Some(link) = self.links.get_mut(&id) {
            link.through = link.through.max(seq);
        }
    }

    /// Every pane some link watches.
    pub fn watched(&self) -> HashSet<PaneId> {
        self.links
            .values()
            .flat_map(|link| link.watched.iter().cloned())
            .collect()
    }

    /// Every pane some link watches, with the newest `active_seq` among the links that watch it.
    pub fn watched_since(&self) -> HashMap<PaneId, u64> {
        let mut watched: HashMap<PaneId, u64> = HashMap::new();
        for link in self.links.values() {
            for pane in &link.watched {
                let seq = watched.entry(pane.clone()).or_default();
                *seq = (*seq).max(link.active_seq);
            }
        }
        watched
    }

    /// A person on the other side of `id` acted, as the `seq` the model gave it.
    pub fn active(&mut self, id: ServedId, seq: u64) {
        if let Some(link) = self.links.get_mut(&id) {
            link.active_seq = seq;
        }
    }

    /// The area each tab is laid out in on the other side, the newest link's where two send
    /// one for the same tab.
    pub fn areas(&self) -> HashMap<TabId, Rect> {
        let mut links: Vec<(&ServedId, &ServedLink)> = self.links.iter().collect();
        links.sort_by_key(|(id, _)| **id);
        links
            .into_iter()
            .flat_map(|(_, link)| link.areas.iter().map(|(tab, area)| (tab.clone(), *area)))
            .collect()
    }

    /// The colours the newest link that sent any reported.
    pub fn colours(&self) -> Option<TerminalColors> {
        self.links
            .iter()
            .filter_map(|(id, link)| link.colours.as_ref().map(|c| (id, c)))
            .max_by_key(|(id, _)| **id)
            .map(|(_, colours)| colours.clone())
    }

    /// A pane's output, to every link that watches it.
    pub fn output(&mut self, pane: &PaneId, bytes: &[u8]) {
        for link in self.links.values_mut() {
            if link.watched.contains(pane) {
                link.send_output(pane, bytes);
            }
        }
    }

    /// Sends the stale panes of every link a fresh screen while that link has room.
    pub fn flush(&mut self, mut screen: impl FnMut(&PaneId) -> Vec<u8>) {
        for link in self.links.values_mut() {
            link.flush(&mut screen);
        }
    }

    /// Sends each request to every link that watches its pane. A link that cannot take one is
    /// closed.
    pub fn focus_requests(&mut self, requests: &[(PaneId, FocusDir)]) {
        let mut closed = Vec::new();
        for (id, link) in self.links.iter() {
            for (pane, dir) in requests {
                let request = FocusRequest {
                    pane: pane.0.clone(),
                    dir: *dir,
                };
                if link.watched.contains(pane)
                    && link.send(FromMachine::FocusRequest(request)).is_err()
                {
                    closed.push(*id);
                    break;
                }
            }
        }
        for id in closed {
            self.links.remove(&id);
        }
    }

    /// Whether any link has a slot open at `now`, which is when the tree has to be built.
    pub fn due(&self, now: Instant) -> bool {
        self.links.values().any(|link| link.due(now))
    }

    /// Gives every link whose slot is open at `now` the tree, when it changed, and then the
    /// replies waiting for it. `tree` is built with `through` at 0; each link's own goes in as
    /// it is sent. A link that cannot take them is closed.
    pub fn slot(&mut self, tree: &Tree, now: Instant) {
        let doc = match serde_json::to_vec(tree) {
            Ok(doc) => doc,
            Err(e) => {
                tracing::error!("the tree could not be encoded: {e}");
                return;
            }
        };
        let closed: Vec<ServedId> = self
            .links
            .iter_mut()
            .filter(|(_, link)| link.due(now))
            .filter_map(|(id, link)| link.slot(tree, &doc, now).err().map(|Closed| *id))
            .collect();
        for id in closed {
            self.links.remove(&id);
        }
    }
}

/// A pane's screen as Ghostty's VT formatter writes it, or nothing for a pane with no runtime.
pub fn screen(runtime: Option<&PaneRuntime>) -> Vec<u8> {
    let Some(runtime) = runtime else {
        return Vec::new();
    };
    runtime.emulator.encode_screen().unwrap_or_else(|e| {
        tracing::warn!(pane = %runtime.id, "the screen could not be encoded: {e}");
        Vec::new()
    })
}

/// This server's Navigator as the link's tree: its projects, workspaces, tabs and panes, each
/// workspace's branch and pull request, and its agent records. Only its own: the copy of a
/// machine of this server is that machine's to serve, so a server that is a machine of one server
/// and has machines of its own never passes a copy on.
pub fn tree(model: &Model, facts: &FactRegistry, holds: &HashSet<PaneId>, through: u64) -> Tree {
    let fact = |key: FactKey| facts.get(&key).cloned();
    let projects = model
        .projects
        .iter()
        .filter(|p| p.machine.is_none())
        .map(|p| TreeProject {
            id: p.id.0.clone(),
            name: p.name.clone(),
            root: p.root.clone(),
            kind: p.kind.clone(),
            workspaces: p
                .workspaces
                .iter()
                .map(|w| TreeWorkspace {
                    id: w.id.0.clone(),
                    handle: w.handle,
                    name: w.name.clone(),
                    path: w.path.clone(),
                    tabs: w
                        .tabs
                        .iter()
                        .map(|t| TreeTab {
                            id: t.id.0.clone(),
                            name: t.name.clone(),
                            layout: t.layout.clone(),
                            focused: t.focused.0.clone(),
                            zoomed: t.zoomed.as_ref().map(|p| p.0.clone()),
                            last_focused: t.last_focused.as_ref().map(|p| p.0.clone()),
                            panes: t
                                .layout
                                .panes()
                                .into_iter()
                                .map(|pane| TreePane {
                                    id: pane.id.0.clone(),
                                    command: pane.command.clone(),
                                    title: pane.title.clone(),
                                    holds_keys: holds.contains(&pane.id),
                                })
                                .collect(),
                        })
                        .collect(),
                    last_tab: w.last_tab.as_ref().map(|t| t.0.clone()),
                    branch: fact(FactKey::workspace(&w.id, FACT_BRANCH)),
                    pr: fact(FactKey::workspace(&w.id, FACT_PR)),
                })
                .collect(),
        })
        .collect();
    let agents = model
        .agents
        .iter()
        .filter(|a| a.machine.is_none())
        .map(|a| TreeAgent {
            id: a.id.0.clone(),
            kind: a.kind,
            name: a.name.clone(),
            session_id: a.session_id.clone(),
            cwd: a.cwd.clone(),
            pane: a.pane.as_ref().map(|p| p.0.clone()),
            state: a.state,
            reason: a.reason.clone(),
            recap: a.recap.clone(),
            started_at: a.started_at.clone(),
            last_activity_at: a.last_activity_at.clone(),
            unseen: a.unseen,
            workspace: a.workspace.0.clone(),
            branch: fact(FactKey::agent(&a.id, FACT_BRANCH)),
            pr: fact(FactKey::agent(&a.id, FACT_PR)),
        })
        .collect();
    Tree {
        through,
        projects,
        agents,
    }
}

/// Tells the core a link has ended however its connection ends, a panic included.
struct Gone {
    core_tx: mpsc::Sender<CoreMsg>,
    link: ServedId,
}

impl Drop for Gone {
    fn drop(&mut self) {
        // `Drop` cannot await, and the core may be behind: the same reasoning as
        // `socket::ClientCleanup`.
        let core_tx = self.core_tx.clone();
        let link = self.link;
        tokio::spawn(async move {
            let _ = core_tx.send(CoreMsg::ServedGone { link }).await;
        });
    }
}

/// Serves one link on a connection that asked for it with `link.open`, until either side
/// ends it. `reader` keeps whatever it already read past the request line.
pub async fn run(
    mut reader: BufReader<OwnedReadHalf>,
    mut writer: OwnedWriteHalf,
    core_tx: mpsc::Sender<CoreMsg>,
) -> anyhow::Result<()> {
    let (tx, mut rx) = mpsc::channel(SERVED_QUEUE);
    let (reply, opened) = oneshot::channel();
    core_tx.send(CoreMsg::ServedOpened { tx, reply }).await?;
    let link = opened.await?;
    let _gone = Gone {
        core_tx: core_tx.clone(),
        link,
    };
    // Ends when the core drops the link, which closes the channel, or when a write fails.
    // Dropping the write half then ends the connection for the other side.
    let write = async move {
        while let Some(msg) = rx.recv().await {
            writer.write_all(&encode(&msg)?).await?;
        }
        anyhow::Ok(())
    };
    tokio::select! {
        written = write => written,
        read = read_link(&mut reader, link, &core_tx) => read,
    }
}

/// Reads the other side's frames and hands each to the core, until the other side ends the
/// link, or, once it has sent a keepalive, goes `KEEPALIVE_SILENCE` without a frame: an ssh
/// whose laptop slept or vanished can leave the connection open here for good.
async fn read_link(
    reader: &mut (impl AsyncRead + Unpin),
    link: ServedId,
    core_tx: &mpsc::Sender<CoreMsg>,
) -> anyhow::Result<()> {
    let mut decoder = LinkDecoder::default();
    let mut buf = vec![0u8; 64 * 1024];
    let mut keeps_alive = false;
    loop {
        while let Some(decoded) = decoder.next::<FromLocal>()? {
            match decoded {
                Decoded::Message(FromLocal::Keepalive) => keeps_alive = true,
                Decoded::Message(msg) => core_tx.send(CoreMsg::ServedIn { link, msg }).await?,
                // A message of a type this build does not know is skipped (`wire`).
                Decoded::Unknown(_) => {}
            }
        }
        let n = match keeps_alive {
            true => match tokio::time::timeout(KEEPALIVE_SILENCE, reader.read(&mut buf)).await {
                Ok(read) => read?,
                Err(_) => {
                    tracing::info!(
                        "a link sent nothing for {} seconds, so it is closed",
                        KEEPALIVE_SILENCE.as_secs()
                    );
                    return Ok(());
                }
            },
            false => reader.read(&mut buf).await?,
        };
        if n == 0 {
            return Ok(());
        }
        decoder.push(&buf[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domux_core::api::Response;
    use domux_core::facts::Fact;
    use serde_json::json;
    use std::path::PathBuf;

    fn tree_with(tabs: usize) -> Tree {
        let mut model = Model::new(7);
        let (_, workspace, _) = model.add_folder_project(PathBuf::from("/work")).unwrap();
        for _ in 0..tabs {
            model
                .create_tab(&workspace, PathBuf::from("/work"))
                .unwrap();
        }
        tree(&model, &FactRegistry::new(), &HashSet::new(), 0)
    }

    fn reply(seq: u64) -> LinkReply {
        LinkReply {
            seq,
            response: Response::ok(json!(seq), json!({"ok": true})),
        }
    }

    /// Everything the link has been given so far.
    fn sent(rx: &mut mpsc::Receiver<FromMachine>) -> Vec<FromMachine> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    fn kinds(msgs: &[FromMachine]) -> Vec<&'static str> {
        msgs.iter()
            .map(|m| match m {
                FromMachine::Hello(_) => "hello",
                FromMachine::Tree(_) => "tree",
                FromMachine::Reply(_) => "reply",
                _ => "other",
            })
            .collect()
    }

    /// A served link past its hello, with the first tree already sent at `at`.
    fn live(served: &mut Served, at: Instant) -> (ServedId, mpsc::Receiver<FromMachine>) {
        let (tx, mut rx) = mpsc::channel(SERVED_QUEUE);
        let id = served.open(tx);
        assert!(served.hello(id, &LinkHello::ours()));
        served.slot(&tree_with(1), at);
        assert_eq!(kinds(&sent(&mut rx)), ["hello", "tree"]);
        (id, rx)
    }

    /// A link that has sent a keepalive and then nothing for `KEEPALIVE_SILENCE` has lost its
    /// other end: the reader ends, and the link with it.
    #[tokio::test(start_paused = true)]
    async fn a_link_that_keeps_alive_and_then_goes_quiet_is_closed() {
        let (mut reader, mut far) = tokio::io::duplex(1024);
        let (core_tx, _core_rx) = mpsc::channel(8);
        far.write_all(&encode(&FromLocal::Keepalive).unwrap())
            .await
            .unwrap();
        let started = tokio::time::Instant::now();

        read_link(&mut reader, ServedId(0), &core_tx).await.unwrap();

        assert_eq!(started.elapsed(), KEEPALIVE_SILENCE);
        drop(far);
    }

    /// A link from a build that sends no keepalive is never timed out: its silence says
    /// nothing about its other end.
    #[tokio::test(start_paused = true)]
    async fn a_link_that_never_kept_alive_is_not_timed_out() {
        let (mut reader, mut far) = tokio::io::duplex(1024);
        let (core_tx, mut core_rx) = mpsc::channel(8);
        far.write_all(&encode(&FromLocal::Hello(LinkHello::ours())).unwrap())
            .await
            .unwrap();

        let read = tokio::time::timeout(
            KEEPALIVE_SILENCE * 3,
            read_link(&mut reader, ServedId(0), &core_tx),
        )
        .await;

        assert!(read.is_err(), "the link was closed");
        assert!(matches!(
            core_rx.try_recv(),
            Ok(CoreMsg::ServedIn {
                msg: FromLocal::Hello(_),
                ..
            })
        ));
        drop(far);
    }

    #[test]
    fn a_link_is_sent_nothing_but_its_hello_before_the_other_side_says_hello() {
        let mut served = Served::default();
        let (tx, mut rx) = mpsc::channel(SERVED_QUEUE);
        let id = served.open(tx);
        let now = Instant::now();
        assert!(!served.due(now));
        served.reply(id, reply(1));
        served.slot(&tree_with(1), now);
        assert_eq!(kinds(&sent(&mut rx)), ["hello"]);
    }

    #[test]
    fn a_tree_that_did_not_change_is_not_sent_again() {
        let mut served = Served::default();
        let t0 = Instant::now();
        let (_, mut rx) = live(&mut served, t0);
        served.slot(&tree_with(1), t0 + Duration::from_secs(1));
        assert!(sent(&mut rx).is_empty());
    }

    #[test]
    fn a_changed_tree_waits_until_the_interval_has_passed() {
        let mut served = Served::default();
        let t0 = Instant::now();
        let (_, mut rx) = live(&mut served, t0);
        let changed = tree_with(2);
        assert!(!served.due(t0 + Duration::from_millis(50)));
        served.slot(&changed, t0 + Duration::from_millis(50));
        assert!(sent(&mut rx).is_empty(), "a second tree inside 100 ms");
        served.slot(&changed, t0 + TREE_INTERVAL);
        assert_eq!(kinds(&sent(&mut rx)), ["tree"]);
    }

    #[test]
    fn a_reply_waits_for_the_slot_and_follows_the_tree_that_holds_its_change() {
        let mut served = Served::default();
        let t0 = Instant::now();
        let (id, mut rx) = live(&mut served, t0);
        served.reply(id, reply(4));
        let changed = tree_with(2);
        served.slot(&changed, t0 + Duration::from_millis(10));
        assert!(
            sent(&mut rx).is_empty(),
            "the reply went out before its slot"
        );

        served.slot(&changed, t0 + TREE_INTERVAL);

        let msgs = sent(&mut rx);
        assert_eq!(kinds(&msgs), ["tree", "reply"]);
        let FromMachine::Tree(tree) = &msgs[0] else {
            unreachable!()
        };
        assert_eq!(tree.through, 4);
    }

    #[test]
    fn a_tree_that_differs_only_in_its_call_number_is_not_sent_but_the_reply_is() {
        let mut served = Served::default();
        let t0 = Instant::now();
        let (id, mut rx) = live(&mut served, t0);
        served.reply(id, reply(9));
        served.slot(&tree_with(1), t0 + TREE_INTERVAL);
        assert_eq!(kinds(&sent(&mut rx)), ["reply"]);
    }

    /// A deferred call has been dispatched and its job is still running when something else
    /// changes the tree: that tree does not hold the call's result, so it does not claim it.
    #[test]
    fn a_tree_sent_before_a_deferred_reply_does_not_claim_its_call() {
        let mut served = Served::default();
        let t0 = Instant::now();
        let (id, mut rx) = live(&mut served, t0);

        served.slot(&tree_with(2), t0 + TREE_INTERVAL);
        let msgs = sent(&mut rx);
        let [FromMachine::Tree(before)] = msgs.as_slice() else {
            panic!("expected one tree: {:?}", kinds(&msgs));
        };
        assert_eq!(before.through, 0);

        served.reply(id, reply(1));
        served.slot(&tree_with(3), t0 + TREE_INTERVAL * 2);
        let msgs = sent(&mut rx);
        assert_eq!(kinds(&msgs), ["tree", "reply"]);
        let FromMachine::Tree(after) = &msgs[0] else {
            unreachable!()
        };
        assert_eq!(after.through, 1);
    }

    #[test]
    fn a_reply_from_an_earlier_call_does_not_move_through_back() {
        let mut served = Served::default();
        let t0 = Instant::now();
        let (id, mut rx) = live(&mut served, t0);
        served.reply(id, reply(2));
        served.reply(id, reply(1));
        served.slot(&tree_with(2), t0 + TREE_INTERVAL);
        let msgs = sent(&mut rx);
        assert_eq!(kinds(&msgs), ["tree", "reply", "reply"]);
        let FromMachine::Tree(tree) = &msgs[0] else {
            unreachable!()
        };
        assert_eq!(tree.through, 2);
    }

    #[test]
    fn a_hello_in_another_link_version_closes_the_link() {
        let mut served = Served::default();
        let (tx, _rx) = mpsc::channel(SERVED_QUEUE);
        let id = served.open(tx);
        let newer = LinkHello {
            link: LINK_VERSION + 1,
            ..LinkHello::ours()
        };
        assert!(!served.hello(id, &newer));
        assert!(served.links.is_empty());
    }

    #[test]
    fn a_link_that_falls_behind_is_closed() {
        let mut served = Served::default();
        // Room for the hello and nothing else.
        let (tx, _rx) = mpsc::channel(1);
        let id = served.open(tx);
        assert!(served.hello(id, &LinkHello::ours()));
        served.slot(&tree_with(1), Instant::now());
        assert!(served.links.is_empty());
    }

    #[test]
    fn a_link_that_cannot_keep_up_gets_a_fresh_screen_instead_of_lost_output() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut link = ServedLink::new(tx);
        let pane = PaneId("p_0001".into());
        link.watched.insert(pane.clone());

        assert_eq!(link.send_output(&pane, b"one"), Sent::Sent);
        assert_eq!(link.send_output(&pane, b"two"), Sent::Stale);
        assert!(link.stale.contains(&pane));
        let output = |bytes: &[u8]| FromMachine::Output {
            pane: pane.0.clone(),
            bytes: bytes.to_vec(),
        };
        assert_eq!(sent(&mut rx), [output(b"one")]);
        // There is room again, but the output of a stale pane would land on a screen that
        // is missing what came before it, so it waits for the fresh screen.
        assert_eq!(link.send_output(&pane, b"three"), Sent::Stale);
        assert!(sent(&mut rx).is_empty());

        link.flush(|asked| {
            assert_eq!(asked, &pane);
            b"screen".to_vec()
        });

        let screen = FromMachine::Screen {
            pane: pane.0.clone(),
            bytes: b"screen".to_vec(),
        };
        assert_eq!(sent(&mut rx), [screen]);
        assert!(link.stale.is_empty());
        assert_eq!(link.send_output(&pane, b"four"), Sent::Sent);
        assert_eq!(sent(&mut rx), [output(b"four")]);
    }

    /// Output that cannot go is dropped before it fills the queue, so the tree and the replies
    /// still have room and the link is not closed for it.
    #[test]
    fn output_leaves_room_for_the_tree() {
        let mut served = Served::default();
        let t0 = Instant::now();
        let (id, mut rx) = live(&mut served, t0);
        let pane = PaneId("p_0001".into());
        let link = served.links.get_mut(&id).unwrap();
        link.watched.insert(pane.clone());
        let mut sent_outputs = 0;
        while link.send_output(&pane, b"x") == Sent::Sent {
            sent_outputs += 1;
        }
        assert!(sent_outputs > 0);
        assert!(link.tx.capacity() > 0, "output filled the queue");

        served.reply(id, reply(1));
        served.slot(&tree_with(2), t0 + TREE_INTERVAL);

        assert!(served.links.contains_key(&id), "the link was closed");
        let msgs = sent(&mut rx);
        assert_eq!(msgs.len(), sent_outputs + 2);
        assert_eq!(kinds(&msgs[sent_outputs..]), ["tree", "reply"]);
    }

    #[test]
    fn the_tree_leaves_out_the_copy_of_a_machine() {
        let mut model = Model::new(7);
        model.add_folder_project(PathBuf::from("/work")).unwrap();
        model.add_machine("devbox", "domux").unwrap();
        let theirs: Tree = serde_json::from_value(json!({
            "projects": [{
                "id": "pr_0001",
                "name": "api",
                "workspaces": [{
                    "id": "w_0001",
                    "handle": "main",
                    "tabs": [{
                        "id": "t_0001",
                        "layout": {"node": "leaf", "kind": "terminal", "id": "p_0001", "cwd": "/api"},
                        "focused": "p_0001",
                    }],
                }],
            }],
            "agents": [{"id": "a_0001", "kind": "claude", "workspace": "w_0001"}],
        }))
        .unwrap();
        model.apply_tree("devbox", &theirs).unwrap();
        assert_eq!(model.projects.len(), 2);
        assert_eq!(model.agents.len(), 1);

        let served = tree(&model, &FactRegistry::new(), &HashSet::new(), 0);

        let names: Vec<&str> = served.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["work"]);
        assert!(served.agents.is_empty(), "{:?}", served.agents);
    }

    #[test]
    fn the_tree_carries_the_held_keys_the_facts_and_the_call_number() {
        let mut model = Model::new(7);
        let (_, workspace, _) = model.add_folder_project(PathBuf::from("/work")).unwrap();
        let (_, held, _) = model
            .create_tab(&workspace, PathBuf::from("/work"))
            .unwrap();
        let (_, free, _) = model
            .create_tab(&workspace, PathBuf::from("/work"))
            .unwrap();
        let mut facts = FactRegistry::new();
        let branch = Fact::new(
            "main",
            None,
            "2026-12-08T09:14:03Z",
            Duration::from_secs(60),
        );
        facts.set(
            FactKey::workspace(&workspace, FACT_BRANCH),
            Some(branch.clone()),
        );

        let tree = tree(&model, &facts, &HashSet::from([held.clone()]), 3);

        assert_eq!(tree.through, 3);
        let ws = &tree.projects[0].workspaces[0];
        assert_eq!(ws.id, workspace.0);
        assert_eq!(ws.branch, Some(branch));
        assert_eq!(ws.pr, None);
        let panes: Vec<(&str, bool)> = ws
            .tabs
            .iter()
            .flat_map(|t| &t.panes)
            .map(|p| (p.id.as_str(), p.holds_keys))
            .collect();
        assert_eq!(panes, [(held.as_str(), true), (free.as_str(), false)]);
    }
}
