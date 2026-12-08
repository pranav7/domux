//! The machine's half of a link (decision 0069): `link.open` turns a control API connection into a
//! link, the server answers with its hello and then its tree, and a call over the link runs the
//! server's own handler and is answered after a tree that holds its change.

mod support;

use domux_core::api::{ErrorCode, FocusResult, Response};
use domux_core::config::Config;
use domux_core::ids::PaneId;
use domux_core::machine::tree::Tree;
use domux_core::machine::wire::{
    encode, Decoded, FocusDir, FocusRequest, FromLocal, FromMachine, LinkCall, LinkDecoder,
    LinkHello, PaneSize, Seen, TabArea, Watch, LINK_VERSION,
};
use domux_core::model::agent::AgentKind;
use domux_core::model::layout::{solve, Rect};
use domux_core::model::Focus;
use domux_core::theme::TerminalColors;
use domux_server::testing::Harness;
use domux_server::Clock;
use domux_term::{Emulator, EmulatorConfig, GhosttyEmulator, Grid, Rgb, Size};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;

use support::machine::eventually;

/// Every wait in this file is bounded, so a frame that never arrives fails with its name
/// rather than hanging the suite.
const DEADLINE: Duration = Duration::from_secs(5);

/// A link as the local side holds it: the connection after `link.open`, and a decoder for
/// what the machine sends.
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
        let FromMachine::Hello(_) = l.next().await else {
            panic!("the first frame was not a hello");
        };
        let FromMachine::Tree(tree) = l.next().await else {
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
    async fn within(&mut self, wait: Duration) -> Option<FromMachine> {
        let deadline = tokio::time::Instant::now() + wait;
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match self
                .decoder
                .next::<FromMachine>()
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

    async fn next(&mut self) -> FromMachine {
        self.within(DEADLINE)
            .await
            .expect("a frame arrived within the deadline")
    }

    /// Whether the machine closed the connection, reading past whatever it sent first.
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

    let FromMachine::Hello(hello) = link.next().await else {
        panic!("the first frame was not a hello");
    };
    assert_eq!(hello.link, LINK_VERSION);
    assert_eq!(hello.version, domux_core::VERSION);
    let FromMachine::Tree(tree) = link.next().await else {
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

    let FromMachine::Tree(tree) = link.next().await else {
        panic!("the call was answered before a tree");
    };
    assert_eq!(tree.through, 1);
    assert_eq!(tab_count(&tree), 2);
    let FromMachine::Reply(reply) = link.next().await else {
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

    let FromMachine::Tree(tree) = link.next().await else {
        panic!("the call was answered before a tree");
    };
    assert_eq!(tree.projects.len(), 2);
    let FromMachine::Reply(reply) = link.next().await else {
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

    let FromMachine::Reply(reply) = link.next().await else {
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

    let FromMachine::Hello(_) = link.next().await else {
        panic!("the first frame was not a hello");
    };
    assert!(
        link.within(DEADLINE).await.is_none(),
        "a link of another version was sent something after the hello"
    );
    assert!(link.closed().await, "the link was left open");
}

#[tokio::test]
async fn a_change_on_the_machine_sends_a_new_tree_and_no_change_sends_none() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let (mut link, _) = Link::live(&h).await;

    h.api("tab.create", json!({})).await.unwrap();

    let FromMachine::Tree(tree) = link.next().await else {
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

/// The next frame that is not a tree: a tree goes out after any change, so a test about
/// panes reads past the trees its own steps cause.
impl Link {
    async fn next_not_tree(&mut self) -> FromMachine {
        loop {
            match self.next().await {
                FromMachine::Tree(_) => continue,
                other => return other,
            }
        }
    }

    /// The next tree, reading past anything else.
    async fn next_tree(&mut self) -> Tree {
        loop {
            if let FromMachine::Tree(tree) = self.next().await {
                return tree;
            }
        }
    }

    async fn watch(&mut self, pane: &PaneId, cols: u16, rows: u16) {
        self.send(FromLocal::Watch(Watch {
            pane: pane.0.clone(),
            cols,
            rows,
        }))
        .await;
    }
}

fn row_text(e: &mut GhosttyEmulator, row: u16) -> String {
    let mut grid = Grid::new(e.size());
    e.snapshot_grid(&mut grid);
    grid.row(row)
        .iter()
        .filter(|c| c.width > 0)
        .map(|c| c.text.as_str())
        .collect::<String>()
        .trim_end()
        .to_string()
}

fn fresh(size: Size) -> GhosttyEmulator {
    let black = Rgb { r: 0, g: 0, b: 0 };
    GhosttyEmulator::new(EmulatorConfig {
        size,
        scrollback_lines: 100,
        default_fg: black,
        default_bg: black,
    })
    .expect("ghostty emulator")
}

async fn server_last_input_at(h: &mut Harness) -> Value {
    h.api("server.info", json!({})).await.unwrap()["last_input_at"].clone()
}

#[tokio::test]
async fn watching_a_pane_sends_its_screen_then_its_output() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let pane = h.focused_pane(h.client.clone());
    h.feed_pane(pane.clone(), b"hello").await;
    let (mut link, _) = Link::live(&h).await;

    link.watch(&pane, 40, 10).await;

    let FromMachine::Screen {
        pane: screen_of,
        bytes,
    } = link.next_not_tree().await
    else {
        panic!("watching a pane sent something other than its screen first");
    };
    assert_eq!(screen_of, pane.0);
    let size = Size { cols: 40, rows: 10 };
    let mut copy = fresh(size);
    copy.feed(&bytes);
    assert_eq!(row_text(&mut copy, 0), "hello");

    h.feed_pane(pane.clone(), b"world").await;
    assert_eq!(
        link.next_not_tree().await,
        FromMachine::Output {
            pane: pane.0.clone(),
            bytes: b"world".to_vec(),
        }
    );
    assert_eq!(
        h.pane_size(&pane),
        size,
        "the attached client took the size back"
    );
}

#[tokio::test]
async fn unwatching_a_pane_stops_its_output() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let pane = h.focused_pane(h.client.clone());
    let (mut link, _) = Link::live(&h).await;
    link.watch(&pane, 40, 10).await;
    let FromMachine::Screen { .. } = link.next_not_tree().await else {
        panic!("no screen");
    };

    link.send(FromLocal::Unwatch {
        pane: pane.0.clone(),
    })
    .await;
    // The output reaches the core without passing the link, so a call's reply is what says
    // the unwatch arrived first.
    link.call(1, "server.info", json!({})).await;
    let FromMachine::Reply(_) = link.next_not_tree().await else {
        panic!("no reply");
    };
    h.feed_pane(pane.clone(), b"unseen output").await;
    // A watch after the output, so the link has an answer to wait for that proves the
    // output went past it first.
    link.watch(&pane, 40, 10).await;

    let FromMachine::Screen {
        pane: screen_of, ..
    } = link.next_not_tree().await
    else {
        panic!("the output of an unwatched pane was sent");
    };
    assert_eq!(screen_of, pane.0);
}

#[tokio::test]
async fn input_over_a_link_reaches_the_pane_and_sets_last_input_at() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let pane = h.focused_pane(h.client.clone());
    let (mut link, _) = Link::live(&h).await;
    assert_eq!(server_last_input_at(&mut h).await, Value::Null);

    link.send(FromLocal::Input {
        pane: pane.0.clone(),
        bytes: b"ls\r".to_vec(),
    })
    .await;

    eventually("the input did not reach the pane", || {
        h.pane_input(&pane).ends_with(b"ls\r")
    })
    .await;
    let want = h
        .clock
        .now()
        .with_timezone(&chrono::Utc)
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    assert_eq!(server_last_input_at(&mut h).await, json!(want));
}

const START_CODEX: &str = r#"{"hook_event_name":"SessionStart","session_id":"x1"}"#;
const CODEX_WAITS: &str = r#"{"hook_event_name":"PermissionRequest","session_id":"x1"}"#;

#[tokio::test]
async fn input_over_a_link_leaves_unseen_alone_and_seen_clears_it() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let pane = h.focused_pane(h.client.clone());
    h.report(pane.clone(), AgentKind::Codex, START_CODEX).await;
    h.report(pane.clone(), AgentKind::Codex, CODEX_WAITS).await;
    assert!(h.model().agents[0].unseen, "waiting set the dot");
    let (mut link, _) = Link::live(&h).await;

    link.send(FromLocal::Input {
        pane: pane.0.clone(),
        bytes: b"y".to_vec(),
    })
    .await;
    eventually("the input did not reach the pane", || {
        h.pane_input(&pane).ends_with(b"y")
    })
    .await;
    assert!(
        h.model().agents[0].unseen,
        "input over a link cleared the dot"
    );

    link.send(FromLocal::Seen(Seen {
        seq: 3,
        pane: pane.0.clone(),
    }))
    .await;

    let tree = link.next_tree().await;
    assert_eq!(tree.through, 3, "the tree does not say it holds the seen");
    assert!(!tree.agents[0].unseen, "the tree still has the dot");
    assert!(!h.model().agents[0].unseen, "seen did not clear the dot");
}

#[tokio::test]
async fn a_resize_over_a_link_holds_while_an_attached_screen_is_used() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let client = h.client.clone();
    let pane = h.focused_pane(client.clone());
    let attached = h.pane_size(&pane);
    let (mut link, _) = Link::live(&h).await;
    link.watch(&pane, 40, 10).await;
    let FromMachine::Screen { .. } = link.next_not_tree().await else {
        panic!("no screen");
    };

    let linked = Size { cols: 50, rows: 12 };
    link.send(FromLocal::Resize(PaneSize {
        pane: pane.0.clone(),
        cols: linked.cols,
        rows: linked.rows,
    }))
    .await;
    eventually("the resize did not reach the pane", || {
        h.pane_size(&pane) == linked
    })
    .await;
    h.resize(client.clone(), 100, 30).await;
    h.type_text(client.clone(), "x").await;
    h.frame(client.clone()).await;
    assert_eq!(
        h.pane_size(&pane),
        linked,
        "the attached client took the size back"
    );

    link.send(FromLocal::Unwatch {
        pane: pane.0.clone(),
    })
    .await;
    eventually("an unwatched pane kept the link's size", || {
        h.pane_size(&pane) != linked
    })
    .await;
    assert_ne!(
        h.pane_size(&pane),
        attached,
        "the client's new size was not taken"
    );
}

#[tokio::test]
async fn the_area_a_link_sends_is_the_area_pane_resize_measures() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let client = h.client.clone();
    let left = h.focused_pane(client.clone());
    h.api("pane.split", json!({"dir": "right"})).await.unwrap();
    let tab = h.current_tab(client.clone());
    h.detach(client).await;
    eventually("the client did not detach", || h.model().clients.is_empty()).await;
    // An odd width: the two boxes share a column, so the halves come out whole and a move
    // of 10 cells is 10 columns with nothing lost to rounding.
    let area = Rect {
        x: 0,
        y: 0,
        width: 199,
        height: 50,
    };
    let left_width = |h: &Harness| {
        let model = h.model();
        let tab = model.tab(&tab).expect("the tab");
        solve(&tab.layout, area, tab.zoomed.as_ref())
            .into_iter()
            .find(|(pane, _)| pane == &left)
            .map(|(_, rect)| rect.width)
            .expect("the left pane")
    };
    let before = left_width(&h);
    let (mut link, _) = Link::live(&h).await;

    link.send(FromLocal::Area(TabArea {
        tab: tab.0.clone(),
        cols: area.width,
        rows: area.height,
    }))
    .await;
    link.call(
        1,
        "pane.resize",
        json!({"pane": left.0, "dir": "right", "cells": 10}),
    )
    .await;

    let FromMachine::Reply(reply) = link.next_not_tree().await else {
        panic!("no reply");
    };
    assert!(reply.response.error.is_none(), "{:?}", reply.response);
    assert_eq!(left_width(&h), before + 10);
}

#[tokio::test]
async fn colours_over_a_link_answer_a_colour_query_when_no_client_is_attached() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let client = h.client.clone();
    h.detach(client).await;
    eventually("the client did not detach", || h.model().clients.is_empty()).await;
    let (mut link, tree) = Link::live(&h).await;
    let workspace = tree.projects[0].workspaces[0].id.clone();

    link.send(FromLocal::Colours(TerminalColors {
        fg: None,
        bg: Some(Rgb {
            r: 0x11,
            g: 0x22,
            b: 0x33,
        }),
        palette: [None; 16],
    }))
    .await;
    link.call(1, "tab.create", json!({"workspace": workspace}))
        .await;
    let FromMachine::Reply(reply) = link.next_not_tree().await else {
        panic!("no reply");
    };
    assert!(reply.response.error.is_none(), "{:?}", reply.response);
    let model = h.model();
    let pane = model.projects[0].workspaces[0].tabs[1].focused.clone();

    h.feed_pane(pane.clone(), b"\x1b]11;?\x07").await;

    eventually(
        "the colour query was not answered with the link's colours",
        || String::from_utf8_lossy(&h.pane_input(&pane)).contains("rgb:1111/2222/3333"),
    )
    .await;
}

/// A focus move that comes over a link is the other machine moving its own view, so it is
/// never sent back to that machine as a focus request.
#[tokio::test]
async fn a_focus_move_over_a_link_is_never_sent_back_as_a_focus_request() {
    let h = Harness::start(Config::default(), 80, 24).await;
    let pane = h.focused_pane(h.client.clone());
    let (mut link, _) = Link::live(&h).await;
    link.watch(&pane, 40, 10).await;
    let FromMachine::Screen { .. } = link.next_not_tree().await else {
        panic!("no screen");
    };

    link.call(1, "focus.left", json!({"pane": pane.0})).await;

    let FromMachine::Reply(reply) = link.next_not_tree().await else {
        panic!("the call was answered with something other than its reply");
    };
    assert_eq!(reply.seq, 1);
    loop {
        match link.within(Duration::from_millis(300)).await {
            None => break,
            Some(FromMachine::Tree(_)) => continue,
            Some(other) => panic!("the move came back: {other:?}"),
        }
    }
}

#[tokio::test]
async fn a_focus_request_goes_to_the_link_that_watches_the_pane() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let pane = h.focused_pane(h.client.clone());
    let (mut link, _) = Link::live(&h).await;
    link.watch(&pane, 40, 10).await;
    let FromMachine::Screen { .. } = link.next_not_tree().await else {
        panic!("no screen");
    };

    let answer = h.api("focus.left", json!({"pane": pane.0})).await.unwrap();

    let answer: FocusResult = serde_json::from_value(answer).unwrap();
    assert_eq!(answer.focus, Focus::Pane(pane.clone()));
    assert_eq!(
        link.next_not_tree().await,
        FromMachine::FocusRequest(FocusRequest {
            pane: pane.0.clone(),
            dir: FocusDir::Left,
        })
    );
}

/// A program asks to move the focus out of a pane both this machine and a link show. The
/// person who typed last is the one using the program: here, after the link's last input, so
/// the move is made here and the link is not asked.
#[tokio::test]
async fn a_focus_request_moves_the_focus_here_when_a_client_here_acted_after_the_link() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let client = h.client.clone();
    let left = h.focused_pane(client.clone());
    h.api("pane.split", json!({"dir": "right"})).await.unwrap();
    let right = h.focused_pane(client.clone());
    assert_ne!(left, right);
    let (mut link, _) = Link::live(&h).await;
    link.watch(&right, 40, 10).await;
    let FromMachine::Screen { .. } = link.next_not_tree().await else {
        panic!("no screen");
    };
    link.send(FromLocal::Input {
        pane: right.0.clone(),
        bytes: b"x".to_vec(),
    })
    .await;
    eventually("the link's input reached the pane", || {
        h.pane_input(&right).ends_with(b"x")
    })
    .await;

    h.type_text(client.clone(), "y").await;
    let answer = h.api("focus.left", json!({"pane": right.0})).await.unwrap();

    let answer: FocusResult = serde_json::from_value(answer).unwrap();
    assert_eq!(answer.focus, Focus::Pane(left.clone()));
    assert_eq!(h.focused_pane(client), left);
    loop {
        match link.within(Duration::from_millis(300)).await {
            None => break,
            Some(FromMachine::Tree(_)) => continue,
            Some(other) => panic!("the link was asked to move: {other:?}"),
        }
    }
}
