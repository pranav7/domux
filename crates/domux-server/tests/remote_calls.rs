//! Changing remote things (decision 0069): a call whose target is a remote's runs the remote's
//! handler, over the link, and the change comes back in the tree. Reads of the copy and the
//! laptop's own view stay on the laptop. Every remote here is another harness reached through
//! `FakeLinkSpawner`, so no test runs ssh.

mod support;

use domux_core::api::ErrorCode;
use domux_core::ids::{PaneId, ProjectId, TabId, WorkspaceId};
use domux_core::model::agent::AgentKind;
use domux_core::model::ProjectKind;
use domux_server::testing::Harness;
use serde_json::json;
use std::time::Duration;

use support::remote::{eventually, linked, take_down, wait_for_model, DEADLINE, HOST};

/// What the remote pane shows before the laptop watches it, so a frame that holds it is a frame
/// drawn from the remote's screen.
const MARKER: &str = "ready on devbox";

const STARTS: &str = r#"{"hook_event_name":"SessionStart","session_id":"r1"}"#;
const WAITS: &str = r#"{"hook_event_name":"Notification","session_id":"r1","notification_type":"permission_prompt","message":"m"}"#;

/// The local id of the object the remote calls `theirs`.
fn local_of(local: &Harness, theirs: &str) -> String {
    local
        .model()
        .local_id(HOST, theirs)
        .unwrap_or_else(|| panic!("the copy holds no object for {theirs}"))
}

/// The remote's first pane, as the laptop names it and as the remote does.
fn the_pane(local: &Harness, remote: &Harness) -> (PaneId, PaneId) {
    let there = remote.model().all_pane_ids()[0].clone();
    (PaneId(local_of(local, there.as_str())), there)
}

fn workspace_of(h: &Harness, pane: &PaneId) -> WorkspaceId {
    h.model()
        .pane_location(pane)
        .expect("the pane is in the model")
        .workspace
}

fn tab_of(h: &Harness, pane: &PaneId) -> TabId {
    h.model()
        .pane_location(pane)
        .expect("the pane is in the model")
        .tab
}

/// Prints `MARKER` in the remote pane, shows the pane on the laptop's client and waits until
/// the laptop draws the remote's screen.
async fn show(local: &mut Harness, remote: &mut Harness) -> (PaneId, PaneId) {
    let (here, there) = the_pane(local, remote);
    remote
        .feed_pane(there.clone(), format!("{MARKER}\r\n").as_bytes())
        .await;
    let workspace = workspace_of(local, &here);
    local
        .api("workspace.focus", json!({"workspace": workspace.as_str()}))
        .await
        .unwrap();
    let client = local.client.clone();
    local
        .wait_for(client, |f| f.contains(MARKER), DEADLINE)
        .await;
    (here, there)
}

/// Waits until the remote pane has been sent `bytes` among its input.
async fn wait_for_input(remote: &Harness, pane: &PaneId, bytes: &[u8]) {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        let input = remote.pane_input(pane);
        if input.windows(bytes.len()).any(|w| w == bytes) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the remote pane was never sent {bytes:?}; it was sent {input:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Makes the remote's agent in `there` wait on a question, which turns its dot on, and waits
/// until the laptop's copy says so.
async fn a_waiting_agent(local: &mut Harness, remote: &mut Harness, there: &PaneId) {
    remote
        .report(there.clone(), AgentKind::Claude, STARTS)
        .await;
    remote.report(there.clone(), AgentKind::Claude, WAITS).await;
    assert!(remote.model().agents[0].unseen, "the remote's dot is on");
    wait_for_model(local, "the remote's agent waiting, unseen", |m| {
        m.agents.iter().any(|a| a.unseen)
    })
    .await;
}

/// A call to the remote whose reply comes back over the link after everything the laptop sent
/// before it, so once it is answered the remote has handled all of that.
async fn round_trip(local: &mut Harness, pane: &PaneId) {
    local
        .api("pane.read", json!({"pane": pane.as_str()}))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_split_in_a_remote_tab_happens_on_the_remote_and_comes_back_in_the_tree() {
    let (mut local, remote) = linked().await;
    let (here, there) = the_pane(&local, &remote);
    let spawned = local.spawner.as_ref().unwrap().requests().len();

    let info = local
        .api("pane.split", json!({"pane": here.as_str(), "dir": "right"}))
        .await
        .unwrap();

    let theirs = remote.model().all_pane_ids();
    assert_eq!(theirs.len(), 2, "the remote split its pane: {theirs:?}");
    let new_there = theirs.into_iter().find(|p| *p != there).unwrap();
    let new_here = PaneId(info["id"].as_str().unwrap().to_string());
    let model = wait_for_model(&mut local, "the new pane in the copy", |m| {
        m.pane(&new_here).is_some()
    })
    .await;
    assert_eq!(
        model.local_id(HOST, new_there.as_str()).as_deref(),
        Some(new_here.as_str()),
        "the answer names the remote's new pane by its local id"
    );
    assert_eq!(info["tab"], tab_of(&local, &here).as_str());
    assert_eq!(
        local.spawner.as_ref().unwrap().requests().len(),
        spawned,
        "the laptop started a pane of its own"
    );
}

#[tokio::test]
async fn a_new_tab_in_a_remote_workspace_is_selected_for_the_client_that_made_it() {
    let (mut local, remote) = linked().await;
    let (here, _) = the_pane(&local, &remote);
    let workspace = workspace_of(&local, &here);
    local
        .api("workspace.focus", json!({"workspace": workspace.as_str()}))
        .await
        .unwrap();
    let client = local.client.clone();
    let remote_tab = remote.current_tab(remote.client.clone());

    let info = local
        .api("tab.create", json!({"client": client, "name": "logs"}))
        .await
        .unwrap();

    let tab = TabId(info["id"].as_str().unwrap().to_string());
    assert_eq!(info["name"], "logs");
    let model = wait_for_model(&mut local, "the client on the new tab", |m| {
        m.client(&client).map(|v| v.tab.clone()) == Some(tab.clone())
    })
    .await;
    assert_eq!(model.workspace(&workspace).unwrap().tabs.len(), 2);
    let theirs = remote.model();
    let remote_workspace = theirs.workspace_of_tab(&remote_tab).unwrap();
    assert_eq!(remote_workspace.tabs.len(), 2, "the remote made the tab");
    assert_eq!(remote_workspace.tabs[1].name.as_deref(), Some("logs"));
    assert_eq!(
        remote.current_tab(remote.client.clone()),
        remote_tab,
        "a call over the link moved a client of the remote"
    );
}

/// The remote's handler resolves the tab by the id the laptop sends, with no view of its own.
#[tokio::test]
async fn renaming_a_remote_tab_renames_it_on_the_remote() {
    let (mut local, remote) = linked().await;
    let (here, _) = the_pane(&local, &remote);
    let workspace = workspace_of(&local, &here);
    local
        .api("workspace.focus", json!({"workspace": workspace.as_str()}))
        .await
        .unwrap();
    let tab = tab_of(&local, &here);
    let remote_tab = remote.current_tab(remote.client.clone());

    local
        .api("tab.rename", json!({"tab": tab.as_str(), "name": "build"}))
        .await
        .unwrap();

    assert_eq!(
        remote.model().tab(&remote_tab).unwrap().name.as_deref(),
        Some("build")
    );
    wait_for_model(&mut local, "the name in the copy", |m| {
        m.tab(&tab).and_then(|t| t.name.as_deref()) == Some("build")
    })
    .await;
}

#[tokio::test]
async fn moving_the_focus_in_a_remote_tab_moves_it_on_the_remote() {
    let (mut local, mut remote) = linked().await;
    let (_, left_there) = the_pane(&local, &remote);
    remote
        .api("pane.split", json!({"dir": "right"}))
        .await
        .unwrap();
    let tab_there = remote.current_tab(remote.client.clone());
    wait_for_model(&mut local, "the split in the copy", |m| {
        m.all_pane_ids().len() == 3
    })
    .await;
    show(&mut local, &mut remote).await;
    let left_here = PaneId(local_of(&local, left_there.as_str()));
    assert_ne!(local.focused_pane(local.client.clone()), left_here);

    let client = local.client.clone();
    local.key(client.clone(), "C-h").await;

    eventually("the remote's tab focused the left pane", || {
        remote.model().tab(&tab_there).map(|t| t.focused.clone()) == Some(left_there.clone())
    })
    .await;
    local.frame(client.clone()).await;
    assert_eq!(local.focused_pane(client), left_here);
}

#[tokio::test]
async fn keys_typed_while_a_call_is_in_flight_reach_the_pane_the_call_focused() {
    let (mut local, mut remote) = linked().await;
    let (_, left_there) = show(&mut local, &mut remote).await;
    let client = local.client.clone();

    // One burst: split right, left, right again, then text. The split moves where input lands,
    // so the text waits for its answer and finds the pane it made; the focus keys are domux's
    // and never wait.
    local.key(client.clone(), "C-s").await;
    local.key(client.clone(), "\\").await;
    local.key(client.clone(), "C-h").await;
    local.key(client.clone(), "C-l").await;
    local.type_text(client, "ab").await;

    let mut right_there = None;
    eventually("the remote split its pane", || {
        right_there = remote
            .model()
            .all_pane_ids()
            .into_iter()
            .find(|p| *p != left_there);
        right_there.is_some()
    })
    .await;
    let right_there = right_there.unwrap();
    wait_for_input(&remote, &right_there, b"ab").await;
    let left = remote.pane_input(&left_there);
    assert!(
        !left.contains(&b'a') && !left.contains(&b'b'),
        "the left pane was sent {left:?}"
    );
}

#[tokio::test]
async fn a_call_to_a_down_remote_is_refused_naming_the_last_line() {
    let (mut local, mut remote) = linked().await;
    let (here, _) = the_pane(&local, &remote);
    take_down(&mut local, &mut remote, "Connection refused").await;

    let err = local
        .api("pane.split", json!({"pane": here.as_str(), "dir": "right"}))
        .await
        .unwrap_err();

    assert_eq!(err.code, ErrorCode::Unavailable);
    assert_eq!(err.message, "devbox is not connected: Connection refused");
    assert_eq!(
        local.model().all_pane_ids().len(),
        2,
        "the copy split on its own"
    );
}

#[tokio::test]
async fn pane_list_on_a_remote_tab_answers_from_the_copy_with_local_ids() {
    let (mut local, mut remote) = linked().await;
    remote
        .api("pane.split", json!({"dir": "right"}))
        .await
        .unwrap();
    wait_for_model(&mut local, "the split in the copy", |m| {
        m.all_pane_ids().len() == 3
    })
    .await;
    let (here, _) = the_pane(&local, &remote);
    let workspace = workspace_of(&local, &here);
    local
        .api("workspace.focus", json!({"workspace": workspace.as_str()}))
        .await
        .unwrap();
    // Down, so only the copy can answer.
    take_down(&mut local, &mut remote, "Connection refused").await;

    let listed = local.api("pane.list", json!({})).await.unwrap();

    let ids: Vec<String> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect();
    let expected: Vec<String> = remote
        .model()
        .tab(&remote.current_tab(remote.client.clone()))
        .unwrap()
        .layout
        .pane_ids()
        .iter()
        .map(|p| local_of(&local, p.as_str()))
        .collect();
    assert_eq!(ids, expected);
    let tab = tab_of(&local, &here);
    assert!(
        listed
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["tab"] == tab.as_str()),
        "{listed}"
    );
}

#[tokio::test]
async fn pane_read_of_a_remote_pane_reads_the_remote_screen() {
    let (mut local, mut remote) = linked().await;
    let (here, there) = the_pane(&local, &remote);
    remote.feed_pane(there, b"only on devbox\r\n").await;

    let read = local
        .api("pane.read", json!({"pane": here.as_str()}))
        .await
        .unwrap();

    assert!(
        read["text"].as_str().unwrap().contains("only on devbox"),
        "{read}"
    );
    assert!(
        !local.pane_is_running(&here),
        "the laptop has a screen of its own for the pane"
    );
}

#[tokio::test]
async fn claiming_a_remote_pane_from_the_laptop_is_refused() {
    let (mut local, remote) = linked().await;
    let (here, _) = the_pane(&local, &remote);

    for method in ["pane.claim_passthrough", "pane.release_passthrough"] {
        let err = local
            .api(method, json!({"pane": here.as_str()}))
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::Refused, "{method}");
        assert_eq!(
            err.message,
            format!("pane {here} is on devbox; a program there claims its keys on devbox"),
            "{method}"
        );
    }
}

#[tokio::test]
async fn workspace_create_in_a_remote_project_runs_on_the_remote() {
    let (mut local, mut remote) = linked().await;
    remote.git_project("main").await;
    let theirs = remote.model();
    let git = theirs
        .projects
        .iter()
        .find(|p| matches!(p.kind, ProjectKind::Git { .. }))
        .expect("the remote's git project");
    let (root, there) = (git.root.clone(), git.id.clone());
    wait_for_model(&mut local, "the remote's git project in the copy", |m| {
        m.local_id(HOST, there.as_str()).is_some()
    })
    .await;
    let project = ProjectId(local_of(&local, there.as_str()));

    let created = local
        .api("workspace.create", json!({"project": project.as_str()}))
        .await
        .unwrap();

    assert_eq!(created["handle"], "workspace-1");
    assert_eq!(created["project"], project.as_str(), "{created}");
    let path = std::path::PathBuf::from(created["path"].as_str().unwrap());
    assert!(path.is_dir(), "the remote made the worktree at {path:?}");
    let theirs = remote.model();
    let remote_project = theirs.projects.iter().find(|p| p.root == root).unwrap();
    assert_eq!(
        remote_project.workspaces.len(),
        2,
        "the remote holds the slot"
    );
    let id = WorkspaceId(created["id"].as_str().unwrap().to_string());
    assert_eq!(
        local_of(&local, remote_project.workspaces[1].id.as_str()),
        id.as_str(),
        "the answer names the slot by its local id"
    );
    wait_for_model(&mut local, "the slot in the copy", |m| {
        m.workspace(&id).is_some()
    })
    .await;
}

/// A key in a remote project makes the slot on the remote, and the hint row says so in the words
/// a key in a project of this machine does.
#[tokio::test]
async fn a_remote_workspace_create_from_a_key_says_what_a_local_one_says() {
    let (mut local, mut remote) = linked().await;
    remote.git_project("main").await;
    let main_there = remote
        .model()
        .projects
        .iter()
        .find(|p| matches!(p.kind, ProjectKind::Git { .. }))
        .expect("the remote's git project")
        .workspaces[0]
        .id
        .clone();
    wait_for_model(&mut local, "the remote's git project in the copy", |m| {
        m.local_id(HOST, main_there.as_str()).is_some()
    })
    .await;
    let main_here = local_of(&local, main_there.as_str());
    let client = local.client.clone();
    local.api("sidebar.show", json!({})).await.unwrap();

    // `c` on the row of the workspace the client is in: the Navigator's cursor starts there.
    local
        .api("workspace.focus", json!({"workspace": main_here}))
        .await
        .unwrap();
    local.key(client.clone(), "C-h").await;
    local.key(client.clone(), "c").await;
    let pill = |m: &domux_core::model::Model| {
        m.client(&client)
            .and_then(|v| v.pill.clone())
            .map(|p| (p.text, p.ok))
    };
    let model = wait_for_model(&mut local, "the remote's slot in the copy", |m| {
        m.projects
            .iter()
            .any(|p| p.remote.is_some() && p.workspaces.len() == 2)
            && pill(m).is_some()
    })
    .await;
    let there = pill(&model);
    assert_eq!(
        there,
        Some(("Created workspace-1".to_string(), true)),
        "a key's call to the remote answers in the hint row"
    );

    local.git_project("main").await;
    let own_git = |p: &&domux_core::model::Project| {
        p.remote.is_none() && matches!(p.kind, ProjectKind::Git { .. })
    };
    let main = local
        .model()
        .projects
        .iter()
        .find(own_git)
        .expect("the local git project")
        .workspaces[0]
        .id
        .clone();
    local
        .api("workspace.focus", json!({"workspace": main.as_str()}))
        .await
        .unwrap();
    local.key(client.clone(), "C-h").await;
    local.key(client.clone(), "c").await;
    let model = wait_for_model(&mut local, "the local slot", |m| {
        m.projects
            .iter()
            .filter(own_git)
            .any(|p| p.workspaces.len() == 2)
    })
    .await;
    assert_eq!(pill(&model), there, "the two keys say different things");
}

#[tokio::test]
async fn focusing_a_remote_agent_s_pane_clears_unseen_on_the_remote() {
    let (mut local, mut remote) = linked().await;
    let (_, there) = the_pane(&local, &remote);
    a_waiting_agent(&mut local, &mut remote, &there).await;
    let agent = local.model().agents[0].id.clone();

    local
        .api(
            "agent.focus",
            json!({"agent": agent.as_str(), "client": local.client}),
        )
        .await
        .unwrap();

    eventually("the remote cleared its dot", || {
        !remote.model().agents[0].unseen
    })
    .await;
}

#[tokio::test]
async fn typing_in_a_remote_agent_s_pane_clears_unseen_on_the_remote() {
    let (mut local, mut remote) = linked().await;
    let (_, there) = show(&mut local, &mut remote).await;
    a_waiting_agent(&mut local, &mut remote, &there).await;

    let client = local.client.clone();
    local.type_text(client, "x").await;

    wait_for_input(&remote, &there, b"x").await;
    eventually("the remote cleared its dot", || {
        !remote.model().agents[0].unseen
    })
    .await;
}

#[tokio::test]
async fn a_key_release_after_leader_a_leaves_a_remote_dot_alone() {
    let (mut local, mut remote) = linked().await;
    let (here, there) = show(&mut local, &mut remote).await;
    a_waiting_agent(&mut local, &mut remote, &there).await;

    let client = local.client.clone();
    local.key(client.clone(), "C-s").await;
    local.key(client.clone(), "a").await;
    local.key_release(client.clone(), "a").await;
    round_trip(&mut local, &here).await;

    assert!(
        remote.model().agents[0].unseen,
        "the release took the remote's dot away"
    );
    let model = wait_for_model(&mut local, "the agents overlay", |m| {
        m.client(&client).is_some_and(|v| v.overlay.is_some())
    })
    .await;
    assert!(
        model.agents[0].unseen,
        "the release took the laptop's dot away"
    );
}
