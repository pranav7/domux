//! The local half of a link (decision 0069): `remote.add` connects to another machine's domux,
//! keeps a copy of its Navigator, and keeps the link up. Every remote here is another harness
//! reached through `FakeLinkSpawner`, so no test runs ssh.

use domux_core::api::{ErrorCode, RemoteInfo};
use domux_core::config::Config;
use domux_core::model::agent::AgentKind;
use domux_core::model::{Model, Project};
use domux_core::remote::wire::{encode, FromRemote, LinkHello, LINK_VERSION};
use domux_core::remote::{version_mismatch, LinkState};
use domux_server::testing::Harness;
use serde_json::json;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;

/// Every wait in this file is bounded, so a state that never arrives fails with its name.
const DEADLINE: Duration = Duration::from_secs(5);

const HOST: &str = "devbox";

async fn harness() -> Harness {
    Harness::start(Config::default(), 80, 24).await
}

async fn remotes(h: &mut Harness) -> Vec<RemoteInfo> {
    serde_json::from_value(h.api("remote.list", json!({})).await.unwrap()).unwrap()
}

async fn remote_info(h: &mut Harness) -> RemoteInfo {
    let mut all = remotes(h).await;
    assert_eq!(all.len(), 1, "one remote: {all:?}");
    all.remove(0)
}

/// The remote, once it says what the test is waiting for.
async fn wait_for_remote(
    h: &mut Harness,
    what: &str,
    pred: impl Fn(&RemoteInfo) -> bool,
) -> RemoteInfo {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        let info = remote_info(h).await;
        if pred(&info) {
            return info;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("{what} did not happen within {DEADLINE:?}; the remote is {info:?}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The model, once it says what the test is waiting for.
async fn wait_for_model(h: &mut Harness, what: &str, pred: impl Fn(&Model) -> bool) -> Model {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        // A round trip, so the snapshot is from after the batch that took the last message.
        h.api("server.info", json!({})).await.unwrap();
        let model = h.model();
        if pred(&model) {
            return model;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("{what} did not happen within {DEADLINE:?}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn copy(model: &Model) -> Vec<&Project> {
    model
        .projects
        .iter()
        .filter(|p| p.remote.as_deref() == Some(HOST))
        .collect()
}

/// A local harness linked to a remote one, with the copy filled in.
async fn linked() -> (Harness, Harness) {
    let remote = harness().await;
    let mut local = harness().await;
    local.link_to(&remote, HOST).await;
    wait_for_model(&mut local, "the copy", |m| !copy(m).is_empty()).await;
    (local, remote)
}

/// Sends a call on a connection of its own and does not wait for the answer, for a call that
/// is answered only once a link is live. The connection is returned so it stays open.
async fn call_without_waiting(h: &Harness, method: &str, params: serde_json::Value) -> UnixStream {
    let mut stream = UnixStream::connect(h.socket_path()).await.unwrap();
    let request = json!({"id": 1, "method": method, "params": params});
    stream
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    stream
}

#[tokio::test]
async fn adding_a_remote_brings_its_projects_into_the_copy() {
    let (mut local, remote) = linked().await;

    let theirs = remote.model();
    let model = local.model();
    let copied = copy(&model);
    assert_eq!(copied.len(), theirs.projects.len());
    assert_eq!(copied[0].name, theirs.projects[0].name);
    let tabs = |p: &Project| p.workspaces.iter().map(|w| w.tabs.len()).sum::<usize>();
    assert_eq!(tabs(copied[0]), tabs(&theirs.projects[0]));
    let here = model.projects.iter().find(|p| p.remote.is_none()).unwrap();
    assert_ne!(copied[0].id, here.id, "the copy has ids of its own");

    let info = remote_info(&mut local).await;
    assert_eq!(info.host, HOST);
    assert_eq!(info.command, "domux");
    assert_eq!(info.state, LinkState::Live);
    assert_eq!(info.projects, 1);
}

/// `domux remote add` prints the count from this answer, so the answer waits for the first
/// tree rather than coming at the hello, when the copy is still empty.
#[tokio::test]
async fn remote_add_answers_once_the_copy_holds_the_remote_s_projects() {
    let remote = harness().await;
    let mut local = harness().await;
    local.links.route(HOST, remote.socket_path().to_path_buf());

    let answer = local
        .api("remote.add", json!({"host": HOST}))
        .await
        .unwrap();

    let info: RemoteInfo = serde_json::from_value(answer).unwrap();
    assert_eq!(info.state, LinkState::Live);
    assert_eq!(info.projects, remote.model().projects.len());
    assert_eq!(copy(&local.model()).len(), info.projects);
    // A connect to the live link answers at once, with the same count.
    let again: RemoteInfo = serde_json::from_value(
        local
            .api("remote.connect", json!({"host": HOST}))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(again.projects, info.projects);
}

/// A remote that sends a tree this build cannot read sends the next one only after a change, so
/// a caller waiting for the first tree is refused rather than left waiting. The link stays up.
#[tokio::test]
async fn a_first_tree_that_cannot_be_read_refuses_the_connect_and_keeps_the_link() {
    let mut local = harness().await;
    let mut bytes = encode(&FromRemote::Hello(LinkHello::ours())).unwrap();
    let body = b"not a tree";
    bytes.extend_from_slice(&u32::try_from(body.len() + 1).unwrap().to_be_bytes());
    bytes.push(FromRemote::TREE_KIND);
    bytes.extend_from_slice(body);
    local.links.answer_frames(HOST, bytes);
    let sentence = "devbox sent its projects in a form this domux cannot read; run the same domux version on both machines";

    // The harness gives up on a call that is not answered within 5 s.
    let err = local
        .api("remote.add", json!({"host": HOST}))
        .await
        .unwrap_err();

    assert_eq!(err.code, ErrorCode::Unavailable);
    assert_eq!(err.message, sentence);
    assert_eq!(remote_info(&mut local).await.state, LinkState::Live);
    // A connect to the same link is refused at once, with the same sentence.
    let err = local
        .api("remote.connect", json!({"host": HOST}))
        .await
        .unwrap_err();
    assert_eq!(err.message, sentence);
}

#[tokio::test]
async fn a_remote_whose_link_fails_is_down_with_the_last_line_ssh_printed() {
    let mut local = harness().await;
    local.links.refuse(
        HOST,
        &[
            "Warning: no route",
            "ssh: connect to host devbox port 22: timed out",
        ],
    );

    let err = local
        .api("remote.add", json!({"host": HOST}))
        .await
        .unwrap_err();

    assert_eq!(err.code, ErrorCode::Unavailable);
    assert_eq!(
        err.message,
        "devbox could not be reached: ssh: connect to host devbox port 22: timed out"
    );
    let info = remote_info(&mut local).await;
    assert_eq!(info.state, LinkState::Down);
    assert_eq!(
        info.last_line.as_deref(),
        Some("ssh: connect to host devbox port 22: timed out")
    );
    assert_eq!(info.projects, 0);
}

#[tokio::test]
async fn a_failed_link_is_tried_again_after_two_seconds_then_four() {
    let mut local = harness().await;
    local
        .links
        .refuse(HOST, &["ssh: connect to host devbox: refused"]);
    local
        .api("remote.add", json!({"host": HOST}))
        .await
        .unwrap_err();
    assert_eq!(local.links.attempts().len(), 1);

    local.advance(Duration::from_secs(1));
    local.tick().await;
    assert_eq!(local.links.attempts().len(), 1, "tried again inside 2 s");

    local.advance(Duration::from_secs(1));
    local.tick().await;
    assert_eq!(local.links.attempts().len(), 2, "not tried again at 2 s");
    wait_for_remote(&mut local, "the second failure", |r| {
        r.state == LinkState::Down
    })
    .await;

    local.advance(Duration::from_secs(3));
    local.tick().await;
    assert_eq!(local.links.attempts().len(), 2, "tried again inside 4 s");

    local.advance(Duration::from_secs(1));
    local.tick().await;
    assert_eq!(local.links.attempts().len(), 3, "not tried again at 4 s");
}

#[tokio::test]
async fn background_attempts_say_so_and_foreground_ones_do_not() {
    let mut local = harness().await;
    local.links.refuse(HOST, &[]);
    local
        .api("remote.add", json!({"host": HOST}))
        .await
        .unwrap_err();
    local.advance(Duration::from_secs(2));
    local.tick().await;
    wait_for_remote(&mut local, "the retry", |r| r.state == LinkState::Down).await;
    local
        .api("remote.connect", json!({"host": HOST}))
        .await
        .unwrap_err();

    let host = || HOST.to_string();
    assert_eq!(
        local.links.attempts(),
        [(host(), false), (host(), true), (host(), false)]
    );
}

#[tokio::test]
async fn a_live_link_that_ends_is_tried_again_at_once() {
    let (mut local, mut remote) = linked().await;

    // An upgrade ends every link the remote serves and keeps its socket listening.
    remote.upgrade().await;

    // The clock never moves, so only a link tried again at once can come back.
    let deadline = tokio::time::Instant::now() + DEADLINE;
    while local.links.attempts().len() < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the link was not tried again"
        );
        local.tick().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    wait_for_remote(&mut local, "the link back", |r| r.state == LinkState::Live).await;
    assert_eq!(local.links.attempts()[1], (HOST.to_string(), true));
}

#[tokio::test]
async fn a_foreground_connect_shows_each_line_ssh_prints_as_a_toast() {
    let mut local = harness().await;
    local
        .links
        .hang(HOST, &["Starting the machine", "Waiting for its ssh"]);

    let _call = call_without_waiting(&local, "remote.add", json!({"host": HOST})).await;

    let client = local.client.clone();
    local
        .wait_for(
            client,
            |f| f.contains("devbox: Waiting for its ssh"),
            DEADLINE,
        )
        .await;
    let info = remote_info(&mut local).await;
    assert_eq!(info.state, LinkState::Connecting);
    assert_eq!(info.last_line.as_deref(), Some("Waiting for its ssh"));
}

#[tokio::test]
async fn a_background_failure_toasts_nothing() {
    let mut local = harness().await;
    local.links.refuse(HOST, &["Connection refused"]);
    local
        .api("remote.add", json!({"host": HOST}))
        .await
        .unwrap_err();
    let client = local.client.clone();
    local
        .wait_for(
            client.clone(),
            |f| f.contains("could not be reached"),
            DEADLINE,
        )
        .await;

    // Past the toast's six seconds, and past the retry's two.
    local.advance(Duration::from_secs(7));
    local.tick().await;
    assert_eq!(local.links.attempts().len(), 2);
    wait_for_remote(&mut local, "the background failure", |r| {
        r.state == LinkState::Down
    })
    .await;

    let frame = local.frame(client).await;
    assert!(
        !frame.contains("devbox"),
        "a toast for a background attempt:\n{frame}"
    );
    assert!(!frame.contains("Connection refused"), "{frame}");
    let info = remote_info(&mut local).await;
    assert_eq!(info.last_line.as_deref(), Some("Connection refused"));
}

#[tokio::test]
async fn remote_connect_answers_once_the_link_is_live() {
    let remote = harness().await;
    let mut local = harness().await;
    local
        .links
        .refuse(HOST, &["ssh: Could not resolve hostname devbox"]);
    local
        .api("remote.add", json!({"host": HOST}))
        .await
        .unwrap_err();
    local.links.route(HOST, remote.socket_path().to_path_buf());

    let info: RemoteInfo = serde_json::from_value(
        local
            .api("remote.connect", json!({"host": HOST}))
            .await
            .unwrap(),
    )
    .unwrap();

    assert_eq!(info.state, LinkState::Live);
    assert_eq!(info.last_line, None, "a live link has no reason to give");
    // A live link answers at once, with no new attempt.
    let attempts = local.links.attempts().len();
    let again: RemoteInfo = serde_json::from_value(
        local
            .api("remote.connect", json!({"host": HOST}))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(again.state, LinkState::Live);
    assert_eq!(local.links.attempts().len(), attempts);
}

#[tokio::test]
async fn adding_a_remote_twice_is_a_conflict_and_connects_nothing() {
    let (mut local, _remote) = linked().await;

    let err = local
        .api("remote.add", json!({"host": HOST}))
        .await
        .unwrap_err();

    assert_eq!(err.code, ErrorCode::Conflict);
    assert_eq!(err.message, "devbox is already a remote");
    assert_eq!(local.links.attempts().len(), 1);
    assert_eq!(remote_info(&mut local).await.state, LinkState::Live);
}

#[tokio::test]
async fn remote_connect_names_a_host_that_is_no_remote() {
    let mut local = harness().await;
    let err = local
        .api("remote.connect", json!({"host": HOST}))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    assert_eq!(
        err.message,
        "devbox is not a remote; add it with domux remote add devbox"
    );
    assert!(local.links.attempts().is_empty());
}

#[tokio::test]
async fn a_remote_with_a_newer_link_version_is_down_with_both_versions_named() {
    let mut local = harness().await;
    let hello = LinkHello {
        version: "9.9.9".to_string(),
        link: LINK_VERSION + 1,
        capabilities: Vec::new(),
    };
    local.links.answer_hello(HOST, hello.clone());

    let err = local
        .api("remote.add", json!({"host": HOST}))
        .await
        .unwrap_err();

    let sentence = version_mismatch(HOST, &hello).unwrap();
    assert!(
        sentence.contains("9.9.9") && sentence.contains(&format!("link version {LINK_VERSION}"))
    );
    assert_eq!(
        err.message,
        format!("devbox could not be reached: {sentence}")
    );
    let info = remote_info(&mut local).await;
    assert_eq!(info.state, LinkState::Down);
    assert_eq!(info.last_line, Some(sentence));
}

#[tokio::test]
async fn an_upgrade_drops_the_links_and_connects_them_again() {
    let (mut local, _remote) = linked().await;

    local.upgrade().await;

    local.tick().await;
    let info = wait_for_remote(&mut local, "the link back", |r| r.state == LinkState::Live).await;
    assert_eq!(info.projects, 1);
    let host = || HOST.to_string();
    assert_eq!(local.links.attempts(), [(host(), false), (host(), true)]);
}

#[tokio::test]
async fn an_upgrade_keeps_the_copy_and_spawns_nothing_for_it() {
    let (mut local, _remote) = linked().await;
    let before = local.model();
    let spawned = local.spawner.as_ref().unwrap().requests().len();

    local.upgrade().await;

    let after = local.model();
    // The ids and the layout: a pane's facts come from the tree, and the state file does not
    // keep them.
    let ids = |m: &Model| -> Vec<String> {
        copy(m)
            .iter()
            .flat_map(|p| {
                let mut ids = vec![p.id.to_string()];
                for w in &p.workspaces {
                    ids.push(w.id.to_string());
                    for t in &w.tabs {
                        ids.push(t.id.to_string());
                        ids.extend(t.layout.pane_ids().iter().map(|p| p.to_string()));
                    }
                }
                ids
            })
            .collect()
    };
    assert!(!ids(&before).is_empty());
    assert_eq!(
        ids(&after),
        ids(&before),
        "the copy came back from the state file"
    );
    assert_eq!(
        local.spawner.as_ref().unwrap().requests().len(),
        spawned,
        "a pane was spawned"
    );
    assert!(
        copy(&after)
            .iter()
            .flat_map(|p| &p.workspaces)
            .flat_map(|w| &w.tabs)
            .all(|t| t
                .layout
                .pane_ids()
                .iter()
                .all(|p| !local.pane_is_running(p))),
        "a pane of the copy has a runtime"
    );
}

#[tokio::test]
async fn removing_a_remote_takes_its_projects_off_the_copy() {
    let (mut local, _remote) = linked().await;

    local
        .api("remote.remove", json!({"host": HOST}))
        .await
        .unwrap();

    let model = local.model();
    assert!(copy(&model).is_empty());
    assert!(model.remotes.is_empty());
    assert!(model.remote(HOST).is_none());
    assert!(remotes(&mut local).await.is_empty());
    assert_eq!(model.projects.len(), 1, "the local project stays");
}

/// The client is on the remote's tab when the copy goes, so it moves to a tab the model holds,
/// as a client in a removed project does.
#[tokio::test]
async fn removing_a_remote_moves_a_client_off_its_tab() {
    let (mut local, _remote) = linked().await;
    let model = local.model();
    let remote_ws = copy(&model)[0].workspaces[0].id.clone();
    local
        .api("workspace.focus", json!({"workspace": remote_ws}))
        .await
        .unwrap();
    let client = local.client.clone();
    assert_eq!(local.model().client(&client).unwrap().workspace, remote_ws);

    local
        .api("remote.remove", json!({"host": HOST}))
        .await
        .unwrap();

    let model = local.model();
    let view = model.client(&client).unwrap();
    assert!(
        model.workspace(&view.workspace).is_some(),
        "the client's workspace went"
    );
    assert!(model.tab(&view.tab).is_some(), "the client's tab went");
}

/// The remote closed the tab the local client is on, and gave its workspace a new one. The
/// client moves to the tab that is there.
#[tokio::test]
async fn a_tree_that_drops_the_tab_a_client_is_on_moves_the_client() {
    let (mut local, mut remote) = linked().await;
    let model = local.model();
    let ws = copy(&model)[0].workspaces[0].clone();
    let old_tab = ws.tabs[0].id.clone();
    local
        .api("workspace.focus", json!({"workspace": ws.id}))
        .await
        .unwrap();
    let client = local.client.clone();
    assert_eq!(local.model().client(&client).unwrap().tab, old_tab);

    remote.api("tab.close", json!({})).await.unwrap();

    let model = wait_for_model(&mut local, "the new tab in the copy", |m| {
        m.workspace(&ws.id)
            .is_some_and(|w| !w.tabs.is_empty() && w.tabs.iter().all(|t| t.id != old_tab))
    })
    .await;
    let view = model.client(&client).unwrap();
    assert_eq!(view.workspace, ws.id);
    assert_eq!(view.tab, model.workspace(&ws.id).unwrap().tabs[0].id);
}

/// `agent.list` on this machine names the remote a record was copied from, and the remote's own
/// list keeps its shape: a record of its own machine carries no `remote` at all.
#[tokio::test]
async fn agent_list_on_the_laptop_names_the_remote_and_on_the_remote_does_not() {
    let (mut local, mut remote) = linked().await;
    let pane = remote.focused_pane(remote.client.clone());
    remote
        .report(
            pane,
            AgentKind::Claude,
            r#"{"hook_event_name":"SessionStart","session_id":"r1"}"#,
        )
        .await;
    wait_for_model(&mut local, "the remote's agent", |m| !m.agents.is_empty()).await;

    let here = local.api("agent.list", json!({})).await.unwrap();
    let there = remote.api("agent.list", json!({})).await.unwrap();

    assert_eq!(here["agents"].as_array().unwrap().len(), 1, "{here}");
    assert_eq!(here["agents"][0]["remote"], HOST, "{here}");
    assert_eq!(there["agents"].as_array().unwrap().len(), 1, "{there}");
    assert!(
        there["agents"][0].get("remote").is_none(),
        "the remote's own record has no remote key: {there}"
    );
    assert_eq!(
        here["agents"][0]["session_id"],
        there["agents"][0]["session_id"]
    );
}

/// Selecting a row of a remote whose link is down connects to it while the user watches: ssh
/// runs without the background variable, and what it prints shows as a toast.
#[tokio::test]
async fn selecting_a_down_remote_s_row_connects_in_the_foreground() {
    let (mut local, mut remote) = linked().await;
    let pane = remote.focused_pane(remote.client.clone());
    remote
        .report(
            pane,
            AgentKind::Claude,
            r#"{"hook_event_name":"SessionStart","session_id":"r1"}"#,
        )
        .await;
    let model = wait_for_model(&mut local, "the remote's agent", |m| !m.agents.is_empty()).await;
    let workspace = copy(&model)[0].workspaces[0].clone();
    let tab = workspace.tabs[0].id.clone();
    let agent = model.agents[0].id.clone();
    local.links.refuse(HOST, &["devbox is asleep"]);
    // An upgrade ends every link the remote serves, and the retry is refused.
    remote.upgrade().await;
    let deadline = tokio::time::Instant::now() + DEADLINE;
    while local.links.attempts().len() < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the link was not tried again"
        );
        local.tick().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    wait_for_remote(&mut local, "the link down", |r| r.state == LinkState::Down).await;

    let selections = [
        ("workspace.focus", json!({"workspace": workspace.id})),
        ("tab.select", json!({"tab": tab})),
        ("agent.focus", json!({"agent": agent})),
    ];
    for (method, params) in selections {
        let before = local.links.attempts().len();
        local.api(method, params).await.unwrap();
        let attempts = local.links.attempts();
        assert_eq!(attempts.len(), before + 1, "{method} connected nothing");
        assert_eq!(
            attempts.last(),
            Some(&(HOST.to_string(), false)),
            "{method} did not connect in the foreground"
        );
        wait_for_remote(&mut local, "the attempt failing", |r| {
            r.state == LinkState::Down
        })
        .await;
    }
    let client = local.client.clone();
    local
        .wait_for(
            client,
            |f| f.contains("could not be reached: devbox is asleep"),
            DEADLINE,
        )
        .await;
}

#[tokio::test]
async fn project_list_names_the_remote_of_a_remote_project() {
    let (mut local, _remote) = linked().await;

    let list = local.api("project.list", json!({})).await.unwrap();

    let projects = list.as_array().unwrap();
    assert_eq!(projects.len(), 2, "{list}");
    let remote: Vec<_> = projects.iter().filter(|p| p["remote"] == HOST).collect();
    assert_eq!(remote.len(), 1, "one project of devbox: {list}");
    let here: Vec<_> = projects
        .iter()
        .filter(|p| p.get("remote").is_none())
        .collect();
    assert_eq!(here.len(), 1, "one project of this machine: {list}");
}
