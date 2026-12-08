//! The remote half of a link (decision 0069): what this server sends a domux on another machine
//! that opened a link to it with `link.open`. `socket::control` hands the connection to
//! `run`, which carries frames between the socket and the core; the core keeps each link's
//! state in `Served` and decides what goes out and when.

use crate::core::CoreMsg;
use crate::facts::FactRegistry;
use domux_core::facts::{FactKey, FACT_BRANCH, FACT_PR};
use domux_core::ids::{PaneId, TabId};
use domux_core::model::{Model, Rect};
use domux_core::remote::tree::{Tree, TreeAgent, TreePane, TreeProject, TreeTab, TreeWorkspace};
use domux_core::remote::wire::{
    encode, Decoded, FromLocal, FromRemote, LinkDecoder, LinkHello, LinkReply, LINK_VERSION,
};
use domux_core::theme::TerminalColors;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};

/// How many messages a link's writer may fall behind before the link is closed.
pub const SERVED_QUEUE: usize = 1024;

/// The shortest time between two trees on one link.
pub const TREE_INTERVAL: Duration = Duration::from_millis(100);

/// One served link, numbered by the core.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ServedId(pub u64);

/// What the core knows about one served link.
pub struct ServedLink {
    pub tx: mpsc::Sender<FromRemote>,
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
    pub watched: HashSet<PaneId>,
    pub stale: HashSet<PaneId>,
    pub colours: Option<TerminalColors>,
    pub areas: HashMap<TabId, Rect>,
}

/// A link's writer is gone or too far behind, so the link is closed.
struct Closed;

impl ServedLink {
    fn new(tx: mpsc::Sender<FromRemote>) -> ServedLink {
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
        }
    }

    /// Whether the link is live and its last tree is at least `TREE_INTERVAL` old.
    fn due(&self, now: Instant) -> bool {
        self.hello_seen
            && self
                .tree_at
                .is_none_or(|at| now.saturating_duration_since(at) >= TREE_INTERVAL)
    }

    fn send(&self, msg: FromRemote) -> Result<(), Closed> {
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
            self.send(FromRemote::Tree(sent))?;
            self.last_tree = doc.to_vec();
            self.tree_at = Some(now);
        }
        for reply in std::mem::take(&mut self.replies) {
            self.send(FromRemote::Reply(reply))?;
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
    pub fn open(&mut self, tx: mpsc::Sender<FromRemote>) -> ServedId {
        let id = ServedId(self.next);
        self.next += 1;
        let link = ServedLink::new(tx);
        if link.send(FromRemote::Hello(LinkHello::ours())).is_ok() {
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

/// This server's Navigator as the link's tree: its projects, workspaces, tabs and panes, each
/// workspace's branch and pull request, and its agent records.
pub fn tree(model: &Model, facts: &FactRegistry, holds: &HashSet<PaneId>, through: u64) -> Tree {
    let fact = |key: FactKey| facts.get(&key).cloned();
    let projects = model
        .projects
        .iter()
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
    let read = async {
        let mut decoder = LinkDecoder::default();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            while let Some(decoded) = decoder.next::<FromLocal>()? {
                // A message of a type this build does not know is skipped (`wire`).
                if let Decoded::Message(msg) = decoded {
                    core_tx.send(CoreMsg::ServedIn { link, msg }).await?;
                }
            }
            let n = reader.read(&mut buf).await?;
            if n == 0 {
                return anyhow::Ok(());
            }
            decoder.push(&buf[..n]);
        }
    };
    tokio::select! {
        written = write => written,
        read = read => read,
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
    fn sent(rx: &mut mpsc::Receiver<FromRemote>) -> Vec<FromRemote> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    fn kinds(msgs: &[FromRemote]) -> Vec<&'static str> {
        msgs.iter()
            .map(|m| match m {
                FromRemote::Hello(_) => "hello",
                FromRemote::Tree(_) => "tree",
                FromRemote::Reply(_) => "reply",
                _ => "other",
            })
            .collect()
    }

    /// A served link past its hello, with the first tree already sent at `at`.
    fn live(served: &mut Served, at: Instant) -> (ServedId, mpsc::Receiver<FromRemote>) {
        let (tx, mut rx) = mpsc::channel(SERVED_QUEUE);
        let id = served.open(tx);
        assert!(served.hello(id, &LinkHello::ours()));
        served.slot(&tree_with(1), at);
        assert_eq!(kinds(&sent(&mut rx)), ["hello", "tree"]);
        (id, rx)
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
        let FromRemote::Tree(tree) = &msgs[0] else {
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
        let [FromRemote::Tree(before)] = msgs.as_slice() else {
            panic!("expected one tree: {:?}", kinds(&msgs));
        };
        assert_eq!(before.through, 0);

        served.reply(id, reply(1));
        served.slot(&tree_with(3), t0 + TREE_INTERVAL * 2);
        let msgs = sent(&mut rx);
        assert_eq!(kinds(&msgs), ["tree", "reply"]);
        let FromRemote::Tree(after) = &msgs[0] else {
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
        let FromRemote::Tree(tree) = &msgs[0] else {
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
