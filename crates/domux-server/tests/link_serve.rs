//! The remote half of a link (decision 0069): `link.open` turns a control API connection into a
//! link, the server answers with its hello and then its tree, and a call over the link runs the
//! server's own handler and is answered after a tree that holds its change.

use domux_core::api::{ErrorCode, Response};
use domux_core::config::Config;
use domux_core::remote::tree::Tree;
use domux_core::remote::wire::{
    encode, Decoded, FromLocal, FromRemote, LinkCall, LinkDecoder, LinkHello, LINK_VERSION,
};
use domux_server::testing::Harness;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;

/// Every wait in this file is bounded, so a frame that never arrives fails with its name
/// rather than hanging the suite.
const DEADLINE: Duration = Duration::from_secs(5);

/// A link as the local side holds it: the connection after `link.open`, and a decoder for
/// what the remote sends.
struct Link {
    r: OwnedReadHalf,
    w: OwnedWriteHalf,
    decoder: LinkDecoder,
}

impl Link {
    /// Connects, opens a link and sends a hello naming `link` as its link version.
    async fn open(h: &Harness, link: u32) -> Link {
        let stream = UnixStream::connect(h.socket_path()).await.expect("connect");
        let (r, mut w) = stream.into_split();
        w.write_all(b"{\"id\":1,\"method\":\"link.open\",\"params\":{}}\n")
            .await
            .unwrap();
        let mut l = Link {
            r,
            w,
            decoder: LinkDecoder::default(),
        };
        l.send(FromLocal::Hello(LinkHello {
            link,
            ..LinkHello::ours()
        }))
        .await;
        l
    }

    /// Opens a link and reads past its hello and its first tree, which it answers.
    async fn live(h: &Harness) -> (Link, Tree) {
        let mut l = Link::open(h, LINK_VERSION).await;
        let FromRemote::Hello(_) = l.next().await else {
            panic!("the first frame was not a hello");
        };
        let FromRemote::Tree(tree) = l.next().await else {
            panic!("the second frame was not a tree");
        };
        (l, tree)
    }

    async fn send(&mut self, msg: FromLocal) {
        self.w.write_all(&encode(&msg).unwrap()).await.unwrap();
    }

    async fn call(&mut self, seq: u64, method: &str, params: Value) {
        self.send(FromLocal::Call(LinkCall {
            seq,
            method: method.to_string(),
            params,
        }))
        .await;
    }

    /// The next frame within `wait`, or `None` when the connection ended or nothing came.
    async fn within(&mut self, wait: Duration) -> Option<FromRemote> {
        let deadline = tokio::time::Instant::now() + wait;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match self
                .decoder
                .next::<FromRemote>()
                .expect("a frame that decodes")
            {
                Some(Decoded::Message(msg)) => return Some(msg),
                Some(Decoded::Unknown(kind)) => panic!("a frame of unknown type {kind:#x}"),
                None => {}
            }
            let read = tokio::time::timeout_at(deadline, self.r.read(&mut buf)).await;
            match read {
                Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return None,
                Ok(Ok(n)) => self.decoder.push(&buf[..n]),
            }
        }
    }

    async fn next(&mut self) -> FromRemote {
        self.within(DEADLINE)
            .await
            .expect("a frame arrived within the deadline")
    }

    /// Whether the remote closed the connection, reading past whatever it sent first.
    async fn closed(&mut self) -> bool {
        let deadline = tokio::time::Instant::now() + DEADLINE;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match tokio::time::timeout_at(deadline, self.r.read(&mut buf)).await {
                Ok(Ok(0)) | Ok(Err(_)) => return true,
                Ok(Ok(_)) => continue,
                Err(_) => return false,
            }
        }
    }
}

fn tab_count(tree: &Tree) -> usize {
    tree.projects
        .iter()
        .flat_map(|p| &p.workspaces)
        .map(|w| w.tabs.len())
        .sum()
}

#[tokio::test]
async fn a_link_answers_with_its_hello_and_then_the_tree() {
    let h = Harness::start(Config::default(), 80, 24).await;
    let mut link = Link::open(&h, LINK_VERSION).await;

    let FromRemote::Hello(hello) = link.next().await else {
        panic!("the first frame was not a hello");
    };
    assert_eq!(hello.link, LINK_VERSION);
    assert_eq!(hello.version, domux_core::VERSION);
    let FromRemote::Tree(tree) = link.next().await else {
        panic!("the second frame was not a tree");
    };
    let model = h.model();
    assert_eq!(tree.through, 0);
    assert_eq!(tree.projects.len(), 1);
    assert_eq!(tree.projects[0].id, model.projects[0].id.0);
    assert_eq!(tree.projects[0].workspaces[0].tabs.len(), 1);
    let pane = &tree.projects[0].workspaces[0].tabs[0].panes[0];
    assert_eq!(pane.id, model.all_pane_ids()[0].0);
}

#[tokio::test]
async fn a_call_over_a_link_arrives_after_a_tree_that_holds_its_change() {
    let h = Harness::start(Config::default(), 80, 24).await;
    let (mut link, tree) = Link::live(&h).await;
    let workspace = tree.projects[0].workspaces[0].id.clone();

    link.call(1, "tab.create", json!({"workspace": workspace}))
        .await;

    let FromRemote::Tree(tree) = link.next().await else {
        panic!("the call was answered before a tree");
    };
    assert_eq!(tree.through, 1);
    assert_eq!(tab_count(&tree), 2);
    let FromRemote::Reply(reply) = link.next().await else {
        panic!("the tree was not followed by the reply");
    };
    assert_eq!(reply.seq, 1);
    assert!(reply.response.error.is_none(), "{:?}", reply.response);
    assert!(reply.response.result.is_some());
}

#[tokio::test]
async fn a_deferred_reply_over_a_link_still_arrives_after_its_tree() {
    let h = Harness::start(Config::default(), 80, 24).await;
    let (mut link, _) = Link::live(&h).await;
    let folder = tempfile::tempdir().unwrap();

    // `project.add` reads the folder off the core task, so its answer comes back later.
    link.call(1, "project.add", json!({"path": folder.path()}))
        .await;

    let FromRemote::Tree(tree) = link.next().await else {
        panic!("the call was answered before a tree");
    };
    assert_eq!(tree.projects.len(), 2);
    let FromRemote::Reply(reply) = link.next().await else {
        panic!("the tree was not followed by the reply");
    };
    assert_eq!(reply.seq, 1);
    assert!(reply.response.error.is_none(), "{:?}", reply.response);
}

#[tokio::test]
async fn a_call_over_a_link_never_answers_for_an_attached_client() {
    let h = Harness::start(Config::default(), 80, 24).await;
    let (mut link, _) = Link::live(&h).await;

    link.call(1, "tab.create", json!({})).await;

    let FromRemote::Reply(reply) = link.next().await else {
        panic!("a call that changed nothing was answered with something other than its reply");
    };
    let Response { error, .. } = reply.response;
    assert_eq!(error.expect("an error").code, ErrorCode::NotFound);
    let model = h.model();
    assert_eq!(model.projects[0].workspaces[0].tabs.len(), 1);
}

#[tokio::test]
async fn a_link_whose_hello_names_another_link_version_is_closed() {
    let h = Harness::start(Config::default(), 80, 24).await;
    let mut link = Link::open(&h, LINK_VERSION + 1).await;

    let FromRemote::Hello(_) = link.next().await else {
        panic!("the first frame was not a hello");
    };
    assert!(
        link.within(DEADLINE).await.is_none(),
        "a link of another version was sent something after the hello"
    );
    assert!(link.closed().await, "the link was left open");
}

#[tokio::test]
async fn a_change_on_the_remote_sends_a_new_tree_and_no_change_sends_none() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let (mut link, _) = Link::live(&h).await;

    h.api("tab.create", json!({})).await.unwrap();

    let FromRemote::Tree(tree) = link.next().await else {
        panic!("a change sent something other than a tree");
    };
    assert_eq!(tab_count(&tree), 2);
    assert_eq!(tree.through, 0, "no call came over this link");
    let quiet = link.within(Duration::from_millis(300)).await;
    assert!(quiet.is_none(), "a frame with no change: {quiet:?}");
}

/// The tick reads the passthrough claims only while a link exists, so the first tree cannot
/// wait for the next tick to say which panes hold their keys.
#[tokio::test]
async fn the_first_tree_says_which_panes_hold_their_keys() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let pane = h.focused_pane(h.client.clone());
    let group = h.set_foreground_for(&pane, Some("nvim")).await;
    h.inspector.set_group(std::process::id(), group);
    h.api("pane.claim_passthrough", json!({"pane": pane.to_string()}))
        .await
        .unwrap();

    let (_, tree) = Link::live(&h).await;

    let held = &tree.projects[0].workspaces[0].tabs[0].panes[0];
    assert_eq!(held.id, pane.0);
    assert!(
        held.holds_keys,
        "the first tree said nothing holds the keys"
    );
}

#[tokio::test]
async fn a_link_does_not_hold_up_an_upgrade() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let (mut link, _) = Link::live(&h).await;

    tokio::time::timeout(Duration::from_secs(8), h.upgrade())
        .await
        .expect("the upgrade did not wait out its drain for the link");

    assert!(link.closed().await, "the upgrade left the link open");
}
