//! The local half of a link (decision 0069): `machine.add` connects to another machine's domux,
//! keeps a copy of its Navigator, and keeps the link up. Every machine here is another harness
//! reached through `FakeLinkSpawner`, so no test runs ssh.

mod support;

use domux_core::api::{ErrorCode, MachineInfo};
use domux_core::machine::wire::{encode, FromMachine, LinkHello, LINK_VERSION};
use domux_core::machine::{version_mismatch, LinkState};
use domux_core::model::agent::AgentKind;
use domux_core::model::{Model, Project};
use domux_server::testing::Harness;
use serde_json::json;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;

use support::machine::{
    copy, harness, linked, machine_info, machines, stay_live, take_down, tried_again,
    wait_for_machine, wait_for_model, DEADLINE, HOST,
};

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
async fn adding_a_machine_brings_its_projects_into_the_copy() {
    let (mut local, machine) = linked().await;

    let theirs = machine.model();
    let model = local.model();
    let copied = copy(&model);
    assert_eq!(copied.len(), theirs.projects.len());
    assert_eq!(copied[0].name, theirs.projects[0].name);
    let tabs = |p: &Project| p.workspaces.iter().map(|w| w.tabs.len()).sum::<usize>();
    assert_eq!(tabs(copied[0]), tabs(&theirs.projects[0]));
    let here = model.projects.iter().find(|p| p.machine.is_none()).unwrap();
    assert_ne!(copied[0].id, here.id, "the copy has ids of its own");

    let info = machine_info(&mut local).await;
    assert_eq!(info.host, HOST);
    assert_eq!(info.command, "domux");
    assert_eq!(info.state, LinkState::Live);
    assert_eq!(info.projects, 1);
}

/// `domux machine add` prints the count from this answer, so the answer waits for the first
/// tree rather than coming at the hello, when the copy is still empty.
#[tokio::test]
async fn machine_add_answers_once_the_copy_holds_the_machine_s_projects() {
    let machine = harness().await;
    let mut local = harness().await;
    local.links.route(HOST, machine.socket_path().to_path_buf());

    let answer = local
        .api("machine.add", json!({"host": HOST}))
        .await
        .unwrap();

    let info: MachineInfo = serde_json::from_value(answer).unwrap();
    assert_eq!(info.state, LinkState::Live);
    assert_eq!(info.projects, machine.model().projects.len());
    assert_eq!(copy(&local.model()).len(), info.projects);
    // A connect to the live link answers at once, with the same count.
    let again: MachineInfo = serde_json::from_value(
        local
            .api("machine.connect", json!({"host": HOST}))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(again.projects, info.projects);
}

/// A machine that sends a tree this build cannot read sends the next one only after a change, so
/// a caller waiting for the first tree is refused rather than left waiting. The link stays up.
#[tokio::test]
async fn a_first_tree_that_cannot_be_read_refuses_the_connect_and_keeps_the_link() {
    let mut local = harness().await;
    let mut bytes = encode(&FromMachine::Hello(LinkHello::ours())).unwrap();
    let body = b"not a tree";
    bytes.extend_from_slice(&u32::try_from(body.len() + 1).unwrap().to_be_bytes());
    bytes.push(FromMachine::TREE_KIND);
    bytes.extend_from_slice(body);
    local.links.answer_frames(HOST, bytes);
    let sentence = "devbox sent its projects in a form this domux cannot read; run the same domux version on both machines";

    // The harness gives up on a call that is not answered within 5 s.
    let err = local
        .api("machine.add", json!({"host": HOST}))
        .await
        .unwrap_err();

    assert_eq!(err.code, ErrorCode::Unavailable);
    assert_eq!(err.message, sentence);
    assert_eq!(machine_info(&mut local).await.state, LinkState::Live);
    // A connect to the same link is refused at once, with the same sentence.
    let err = local
        .api("machine.connect", json!({"host": HOST}))
        .await
        .unwrap_err();
    assert_eq!(err.message, sentence);
}

#[tokio::test]
async fn a_machine_whose_link_fails_is_down_with_the_last_line_ssh_printed() {
    let mut local = harness().await;
    local.links.refuse(
        HOST,
        &[
            "Warning: no route",
            "ssh: connect to host devbox port 22: timed out",
        ],
    );

    let err = local
        .api("machine.add", json!({"host": HOST}))
        .await
        .unwrap_err();

    assert_eq!(err.code, ErrorCode::Unavailable);
    assert_eq!(
        err.message,
        "devbox could not be reached: ssh: connect to host devbox port 22: timed out"
    );
    let info = machine_info(&mut local).await;
    assert_eq!(info.state, LinkState::Down);
    assert_eq!(
        info.last_line.as_deref(),
        Some("ssh: connect to host devbox port 22: timed out")
    );
    assert_eq!(info.projects, 0);
}

/// A ProxyCommand that fails prints why, and ssh then prints its sign-off. The reason is the
/// line the machine keeps, and the sentence does not name the host twice.
#[tokio::test]
async fn a_failed_link_keeps_the_proxy_s_reason_over_ssh_s_sign_off() {
    let mut local = harness().await;
    local.links.refuse(
        HOST,
        &[
            "devbox: AWS sign-in expired, run: aws sso login",
            "Connection closed by UNKNOWN port 65535",
        ],
    );

    let err = local
        .api("machine.add", json!({"host": HOST}))
        .await
        .unwrap_err();

    assert_eq!(
        err.message,
        "devbox could not be reached: AWS sign-in expired, run: aws sso login"
    );
    assert_eq!(
        machine_info(&mut local).await.last_line.as_deref(),
        Some("devbox: AWS sign-in expired, run: aws sso login")
    );
}

/// A sign-off with nothing before it is all ssh said, so it is still the reason.
#[tokio::test]
async fn a_failed_link_keeps_ssh_s_sign_off_when_nothing_said_why() {
    let mut local = harness().await;
    local
        .links
        .refuse(HOST, &["Connection closed by UNKNOWN port 65535"]);

    let err = local
        .api("machine.add", json!({"host": HOST}))
        .await
        .unwrap_err();

    assert_eq!(
        err.message,
        "devbox could not be reached: Connection closed by UNKNOWN port 65535"
    );
}

#[tokio::test]
async fn a_failed_link_is_tried_again_after_two_seconds_then_four() {
    let mut local = harness().await;
    local
        .links
        .refuse(HOST, &["ssh: connect to host devbox: refused"]);
    local
        .api("machine.add", json!({"host": HOST}))
        .await
        .unwrap_err();
    assert_eq!(local.links.attempts().len(), 1);

    local.advance(Duration::from_secs(1));
    local.tick().await;
    assert_eq!(local.links.attempts().len(), 1, "tried again inside 2 s");

    local.advance(Duration::from_secs(1));
    local.tick().await;
    assert_eq!(local.links.attempts().len(), 2, "not tried again at 2 s");
    wait_for_machine(&mut local, "the second failure", |r| {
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
        .api("machine.add", json!({"host": HOST}))
        .await
        .unwrap_err();
    local.advance(Duration::from_secs(2));
    local.tick().await;
    wait_for_machine(&mut local, "the retry", |r| r.state == LinkState::Down).await;
    local
        .api("machine.connect", json!({"host": HOST}))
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
    let (mut local, mut machine) = linked().await;
    stay_live(&local);

    // An upgrade ends every link the machine serves and keeps its socket listening.
    machine.upgrade().await;

    // The clock never moves, so only a link tried again at once can come back.
    tried_again(&mut local, 2).await;
    wait_for_machine(&mut local, "the link back", |r| r.state == LinkState::Live).await;
    assert_eq!(local.links.attempts()[1], (HOST.to_string(), true));
}

/// A link that ends before it has stayed live for `STAYED_LIVE` is a failed attempt: it waits
/// the 2 s a first failure waits rather than being tried on every tick.
#[tokio::test]
async fn a_live_link_that_ends_at_once_waits_before_it_is_tried_again() {
    let (mut local, mut machine) = linked().await;

    machine.upgrade().await;
    wait_for_machine(&mut local, "the link down", |r| r.state == LinkState::Down).await;
    for _ in 0..5 {
        local.tick().await;
    }
    assert_eq!(local.links.attempts().len(), 1, "tried again inside 2 s");

    local.advance(Duration::from_secs(2));
    tried_again(&mut local, 2).await;
    wait_for_machine(&mut local, "the link back", |r| r.state == LinkState::Live).await;
}

#[tokio::test]
async fn a_foreground_connect_shows_each_line_ssh_prints_as_a_toast() {
    let mut local = harness().await;
    local
        .links
        .hang(HOST, &["Starting the machine", "Waiting for its ssh"]);

    let _call = call_without_waiting(&local, "machine.add", json!({"host": HOST})).await;

    let client = local.client.clone();
    local
        .wait_for(
            client,
            |f| f.contains("devbox: Waiting for its ssh"),
            DEADLINE,
        )
        .await;
    let info = machine_info(&mut local).await;
    assert_eq!(info.state, LinkState::Connecting);
    assert_eq!(info.last_line.as_deref(), Some("Waiting for its ssh"));
}

/// A ProxyCommand that already says the host in front of its lines is not said twice
/// (decision 0072).
#[tokio::test]
async fn a_line_that_already_starts_with_the_host_is_shown_as_it_is() {
    let mut local = harness().await;
    local
        .links
        .hang(HOST, &["devbox: starting devbox-pranav (about a minute)"]);

    let _call = call_without_waiting(&local, "machine.add", json!({"host": HOST})).await;

    let client = local.client.clone();
    let frame = local
        .wait_for(client, |f| f.contains("starting devbox-pranav"), DEADLINE)
        .await;
    assert!(frame.contains("devbox: starting devbox-pranav"), "{frame}");
    assert!(
        !frame.contains("devbox: devbox:"),
        "the host twice:\n{frame}"
    );
}

#[tokio::test]
async fn a_background_failure_toasts_nothing() {
    let mut local = harness().await;
    local.links.refuse(HOST, &["Connection refused"]);
    local
        .api("machine.add", json!({"host": HOST}))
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
    wait_for_machine(&mut local, "the background failure", |r| {
        r.state == LinkState::Down
    })
    .await;

    let frame = local.frame(client).await;
    assert!(
        !frame.contains("devbox"),
        "a toast for a background attempt:\n{frame}"
    );
    assert!(!frame.contains("Connection refused"), "{frame}");
    let info = machine_info(&mut local).await;
    assert_eq!(info.last_line.as_deref(), Some("Connection refused"));
}

#[tokio::test]
async fn machine_connect_answers_once_the_link_is_live() {
    let machine = harness().await;
    let mut local = harness().await;
    local
        .links
        .refuse(HOST, &["ssh: Could not resolve hostname devbox"]);
    local
        .api("machine.add", json!({"host": HOST}))
        .await
        .unwrap_err();
    local.links.route(HOST, machine.socket_path().to_path_buf());

    let info: MachineInfo = serde_json::from_value(
        local
            .api("machine.connect", json!({"host": HOST}))
            .await
            .unwrap(),
    )
    .unwrap();

    assert_eq!(info.state, LinkState::Live);
    assert_eq!(info.last_line, None, "a live link has no reason to give");
    // A live link answers at once, with no new attempt.
    let attempts = local.links.attempts().len();
    let again: MachineInfo = serde_json::from_value(
        local
            .api("machine.connect", json!({"host": HOST}))
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(again.state, LinkState::Live);
    assert_eq!(local.links.attempts().len(), attempts);
}

#[tokio::test]
async fn adding_a_machine_twice_is_a_conflict_and_connects_nothing() {
    let (mut local, _machine) = linked().await;

    let err = local
        .api("machine.add", json!({"host": HOST}))
        .await
        .unwrap_err();

    assert_eq!(err.code, ErrorCode::Conflict);
    assert_eq!(err.message, "devbox is already a machine");
    assert_eq!(local.links.attempts().len(), 1);
    assert_eq!(machine_info(&mut local).await.state, LinkState::Live);
}

#[tokio::test]
async fn machine_connect_names_a_host_that_is_no_machine() {
    let mut local = harness().await;
    let err = local
        .api("machine.connect", json!({"host": HOST}))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    assert_eq!(
        err.message,
        "devbox is not a machine; add it with domux machine add devbox"
    );
    assert!(local.links.attempts().is_empty());
}

#[tokio::test]
async fn a_machine_with_a_newer_link_version_is_down_with_both_versions_named() {
    let mut local = harness().await;
    let hello = LinkHello {
        version: "9.9.9".to_string(),
        link: LINK_VERSION + 1,
        capabilities: Vec::new(),
    };
    local.links.answer_hello(HOST, hello.clone());

    let err = local
        .api("machine.add", json!({"host": HOST}))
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
    let info = machine_info(&mut local).await;
    assert_eq!(info.state, LinkState::Down);
    assert_eq!(info.last_line, Some(sentence));
}

#[tokio::test]
async fn an_upgrade_drops_the_links_and_connects_them_again() {
    let (mut local, _machine) = linked().await;

    local.upgrade().await;

    local.tick().await;
    let info = wait_for_machine(&mut local, "the link back", |r| r.state == LinkState::Live).await;
    assert_eq!(info.projects, 1);
    let host = || HOST.to_string();
    assert_eq!(local.links.attempts(), [(host(), false), (host(), true)]);
}

#[tokio::test]
async fn an_upgrade_keeps_the_copy_and_spawns_nothing_for_it() {
    let (mut local, _machine) = linked().await;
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
async fn removing_a_machine_takes_its_projects_off_the_copy() {
    let (mut local, _machine) = linked().await;

    local
        .api("machine.remove", json!({"host": HOST}))
        .await
        .unwrap();

    let model = local.model();
    assert!(copy(&model).is_empty());
    assert!(model.machines.is_empty());
    assert!(model.machine(HOST).is_none());
    assert!(machines(&mut local).await.is_empty());
    assert_eq!(model.projects.len(), 1, "the local project stays");
}

/// The client is on the machine's tab when the copy goes, so it moves to a tab the model holds,
/// as a client in a removed project does.
#[tokio::test]
async fn removing_a_machine_moves_a_client_off_its_tab() {
    let (mut local, _machine) = linked().await;
    let model = local.model();
    let machine_ws = copy(&model)[0].workspaces[0].id.clone();
    local
        .api("workspace.focus", json!({"workspace": machine_ws}))
        .await
        .unwrap();
    let client = local.client.clone();
    assert_eq!(local.model().client(&client).unwrap().workspace, machine_ws);

    local
        .api("machine.remove", json!({"host": HOST}))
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

/// The machine closed the tab the local client is on, and gave its workspace a new one. The
/// client moves to the tab that is there.
#[tokio::test]
async fn a_tree_that_drops_the_tab_a_client_is_on_moves_the_client() {
    let (mut local, mut machine) = linked().await;
    let model = local.model();
    let ws = copy(&model)[0].workspaces[0].clone();
    let old_tab = ws.tabs[0].id.clone();
    local
        .api("workspace.focus", json!({"workspace": ws.id}))
        .await
        .unwrap();
    let client = local.client.clone();
    assert_eq!(local.model().client(&client).unwrap().tab, old_tab);

    machine.api("tab.close", json!({})).await.unwrap();

    let model = wait_for_model(&mut local, "the new tab in the copy", |m| {
        m.workspace(&ws.id)
            .is_some_and(|w| !w.tabs.is_empty() && w.tabs.iter().all(|t| t.id != old_tab))
    })
    .await;
    let view = model.client(&client).unwrap();
    assert_eq!(view.workspace, ws.id);
    assert_eq!(view.tab, model.workspace(&ws.id).unwrap().tabs[0].id);
}

/// `agent.list` on this machine names the machine a record was copied from, and the machine's own
/// list keeps its shape: a record of its own machine carries no `machine` at all.
#[tokio::test]
async fn agent_list_on_the_laptop_names_the_machine_and_on_the_machine_does_not() {
    let (mut local, mut machine) = linked().await;
    let pane = machine.focused_pane(machine.client.clone());
    machine
        .report(
            pane,
            AgentKind::Claude,
            r#"{"hook_event_name":"SessionStart","session_id":"r1"}"#,
        )
        .await;
    wait_for_model(&mut local, "the machine's agent", |m| !m.agents.is_empty()).await;

    let here = local.api("agent.list", json!({})).await.unwrap();
    let there = machine.api("agent.list", json!({})).await.unwrap();

    assert_eq!(here["agents"].as_array().unwrap().len(), 1, "{here}");
    assert_eq!(here["agents"][0]["machine"], HOST, "{here}");
    assert_eq!(there["agents"].as_array().unwrap().len(), 1, "{there}");
    assert!(
        there["agents"][0].get("machine").is_none(),
        "the machine's own record has no machine key: {there}"
    );
    assert_eq!(
        here["agents"][0]["session_id"],
        there["agents"][0]["session_id"]
    );
}

/// Selecting a row of a machine whose link is down connects to it while the user watches: ssh
/// runs without the background variable, and what it prints shows as a toast.
#[tokio::test]
async fn selecting_a_down_machine_s_row_connects_in_the_foreground() {
    let (mut local, mut machine) = linked().await;
    let pane = machine.focused_pane(machine.client.clone());
    machine
        .report(
            pane,
            AgentKind::Claude,
            r#"{"hook_event_name":"SessionStart","session_id":"r1"}"#,
        )
        .await;
    let model = wait_for_model(&mut local, "the machine's agent", |m| !m.agents.is_empty()).await;
    let workspace = copy(&model)[0].workspaces[0].clone();
    let tab = workspace.tabs[0].id.clone();
    let agent = model.agents[0].id.clone();
    take_down(&mut local, &mut machine, "devbox is asleep").await;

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
        wait_for_machine(&mut local, "the attempt failing", |r| {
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
async fn project_list_names_the_machine_of_a_machine_project() {
    let (mut local, _machine) = linked().await;

    let list = local.api("project.list", json!({})).await.unwrap();

    let projects = list.as_array().unwrap();
    assert_eq!(projects.len(), 2, "{list}");
    let machine: Vec<_> = projects.iter().filter(|p| p["machine"] == HOST).collect();
    assert_eq!(machine.len(), 1, "one project of devbox: {list}");
    let here: Vec<_> = projects
        .iter()
        .filter(|p| p.get("machine").is_none())
        .collect();
    assert_eq!(here.len(), 1, "one project of this machine: {list}");
}
