//! Changing things on a machine (decision 0069): a call whose target is a machine's runs the machine's
//! handler, over the link, and the change comes back in the tree. Reads of the copy and the
//! laptop's own view stay on the laptop. Every machine here is another harness reached through
//! `FakeLinkSpawner`, so no test runs ssh.

mod support;

use domux_core::api::ErrorCode;
use domux_core::ids::{PaneId, ProjectId, TabId, WorkspaceId};
use domux_core::machine::wire::{LinkHello, LINK_VERSION};
use domux_core::model::agent::AgentKind;
use domux_core::model::{Focus, Overlay, ProjectKind, RowTarget};
use domux_server::testing::Harness;
use serde_json::json;
use std::time::Duration;

use support::machine::{eventually, linked, take_down, wait_for_model, DEADLINE, HOST};

/// What the machine's pane shows before the laptop watches it, so a frame that holds it is a frame
/// drawn from the machine's screen.
const MARKER: &str = "ready on devbox";

const STARTS: &str = r#"{"hook_event_name":"SessionStart","session_id":"r1"}"#;
const WAITS: &str = r#"{"hook_event_name":"Notification","session_id":"r1","notification_type":"permission_prompt","message":"m"}"#;

/// The local id of the object the machine calls `theirs`.
fn local_of(local: &Harness, theirs: &str) -> String {
    local
        .model()
        .local_id(HOST, theirs)
        .unwrap_or_else(|| panic!("the copy holds no object for {theirs}"))
}

/// The machine's first pane, as the laptop names it and as the machine does.
fn the_pane(local: &Harness, machine: &Harness) -> (PaneId, PaneId) {
    let there = machine.model().all_pane_ids()[0].clone();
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

/// Prints `MARKER` in the machine's pane, shows the pane on the laptop's client and waits until
/// the laptop draws the machine's screen.
async fn show(local: &mut Harness, machine: &mut Harness) -> (PaneId, PaneId) {
    let (here, there) = the_pane(local, machine);
    machine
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

/// Waits until the machine's pane has been sent `bytes` among its input.
async fn wait_for_input(machine: &Harness, pane: &PaneId, bytes: &[u8]) {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        let input = machine.pane_input(pane);
        if input.windows(bytes.len()).any(|w| w == bytes) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the machine's pane was never sent {bytes:?}; it was sent {input:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Makes the machine's agent in `there` wait on a question, which turns its dot on, and waits
/// until the laptop's copy says so.
async fn a_waiting_agent(local: &mut Harness, machine: &mut Harness, there: &PaneId) {
    machine
        .report(there.clone(), AgentKind::Claude, STARTS)
        .await;
    machine
        .report(there.clone(), AgentKind::Claude, WAITS)
        .await;
    assert!(machine.model().agents[0].unseen, "the machine's dot is on");
    wait_for_model(local, "the machine's agent waiting, unseen", |m| {
        m.agents.iter().any(|a| a.unseen)
    })
    .await;
}

/// A call to the machine whose reply comes back over the link after everything the laptop sent
/// before it, so once it is answered the machine has handled all of that.
async fn round_trip(local: &mut Harness, pane: &PaneId) {
    local
        .api("pane.read", json!({"pane": pane.as_str()}))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_split_in_a_machine_tab_happens_on_the_machine_and_comes_back_in_the_tree() {
    let (mut local, machine) = linked().await;
    let (here, there) = the_pane(&local, &machine);
    let spawned = local.spawner.as_ref().unwrap().requests().len();

    let info = local
        .api("pane.split", json!({"pane": here.as_str(), "dir": "right"}))
        .await
        .unwrap();

    let theirs = machine.model().all_pane_ids();
    assert_eq!(theirs.len(), 2, "the machine split its pane: {theirs:?}");
    let new_there = theirs.into_iter().find(|p| *p != there).unwrap();
    let new_here = PaneId(info["id"].as_str().unwrap().to_string());
    let model = wait_for_model(&mut local, "the new pane in the copy", |m| {
        m.pane(&new_here).is_some()
    })
    .await;
    assert_eq!(
        model.local_id(HOST, new_there.as_str()).as_deref(),
        Some(new_here.as_str()),
        "the answer names the machine's new pane by its local id"
    );
    assert_eq!(info["tab"], tab_of(&local, &here).as_str());
    assert_eq!(
        local.spawner.as_ref().unwrap().requests().len(),
        spawned,
        "the laptop started a pane of its own"
    );
}

#[tokio::test]
async fn a_new_tab_in_a_machine_workspace_is_selected_for_the_client_that_made_it() {
    let (mut local, machine) = linked().await;
    let (here, _) = the_pane(&local, &machine);
    let workspace = workspace_of(&local, &here);
    local
        .api("workspace.focus", json!({"workspace": workspace.as_str()}))
        .await
        .unwrap();
    let client = local.client.clone();
    let machine_tab = machine.current_tab(machine.client.clone());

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
    let theirs = machine.model();
    let machine_workspace = theirs.workspace_of_tab(&machine_tab).unwrap();
    assert_eq!(machine_workspace.tabs.len(), 2, "the machine made the tab");
    assert_eq!(machine_workspace.tabs[1].name.as_deref(), Some("logs"));
    assert_eq!(
        machine.current_tab(machine.client.clone()),
        machine_tab,
        "a call over the link moved a client of the machine"
    );
}

/// The machine's handler resolves the tab by the id the laptop sends, with no view of its own.
#[tokio::test]
async fn renaming_a_machine_tab_renames_it_on_the_machine() {
    let (mut local, machine) = linked().await;
    let (here, _) = the_pane(&local, &machine);
    let workspace = workspace_of(&local, &here);
    local
        .api("workspace.focus", json!({"workspace": workspace.as_str()}))
        .await
        .unwrap();
    let tab = tab_of(&local, &here);
    let machine_tab = machine.current_tab(machine.client.clone());

    local
        .api("tab.rename", json!({"tab": tab.as_str(), "name": "build"}))
        .await
        .unwrap();

    assert_eq!(
        machine.model().tab(&machine_tab).unwrap().name.as_deref(),
        Some("build")
    );
    wait_for_model(&mut local, "the name in the copy", |m| {
        m.tab(&tab).and_then(|t| t.name.as_deref()) == Some("build")
    })
    .await;
}

#[tokio::test]
async fn moving_the_focus_in_a_machine_tab_moves_it_on_the_machine() {
    let (mut local, mut machine) = linked().await;
    let (_, left_there) = the_pane(&local, &machine);
    machine
        .api("pane.split", json!({"dir": "right"}))
        .await
        .unwrap();
    let tab_there = machine.current_tab(machine.client.clone());
    wait_for_model(&mut local, "the split in the copy", |m| {
        m.all_pane_ids().len() == 3
    })
    .await;
    show(&mut local, &mut machine).await;
    let left_here = PaneId(local_of(&local, left_there.as_str()));
    assert_ne!(local.focused_pane(local.client.clone()), left_here);

    let client = local.client.clone();
    local.key(client.clone(), "C-h").await;

    eventually("the machine's tab focused the left pane", || {
        machine.model().tab(&tab_there).map(|t| t.focused.clone()) == Some(left_there.clone())
    })
    .await;
    local.frame(client.clone()).await;
    assert_eq!(local.focused_pane(client), left_here);
}

#[tokio::test]
async fn keys_typed_while_a_call_is_in_flight_reach_the_pane_the_call_focused() {
    let (mut local, mut machine) = linked().await;
    let (_, left_there) = show(&mut local, &mut machine).await;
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
    eventually("the machine split its pane", || {
        right_there = machine
            .model()
            .all_pane_ids()
            .into_iter()
            .find(|p| *p != left_there);
        right_there.is_some()
    })
    .await;
    let right_there = right_there.unwrap();
    wait_for_input(&machine, &right_there, b"ab").await;
    let left = machine.pane_input(&left_there);
    assert!(
        !left.contains(&b'a') && !left.contains(&b'b'),
        "the left pane was sent {left:?}"
    );
}

#[tokio::test]
async fn a_call_to_a_down_machine_is_refused_naming_the_last_line() {
    let (mut local, mut machine) = linked().await;
    let (here, _) = the_pane(&local, &machine);
    take_down(&mut local, &mut machine, "Connection refused").await;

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
async fn pane_list_on_a_machine_tab_answers_from_the_copy_with_local_ids() {
    let (mut local, mut machine) = linked().await;
    machine
        .api("pane.split", json!({"dir": "right"}))
        .await
        .unwrap();
    wait_for_model(&mut local, "the split in the copy", |m| {
        m.all_pane_ids().len() == 3
    })
    .await;
    let (here, _) = the_pane(&local, &machine);
    let workspace = workspace_of(&local, &here);
    local
        .api("workspace.focus", json!({"workspace": workspace.as_str()}))
        .await
        .unwrap();
    // Down, so only the copy can answer.
    take_down(&mut local, &mut machine, "Connection refused").await;

    let listed = local.api("pane.list", json!({})).await.unwrap();

    let ids: Vec<String> = listed
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect();
    let expected: Vec<String> = machine
        .model()
        .tab(&machine.current_tab(machine.client.clone()))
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
async fn pane_read_of_a_machine_pane_reads_the_machine_screen() {
    let (mut local, mut machine) = linked().await;
    let (here, there) = the_pane(&local, &machine);
    machine.feed_pane(there, b"only on devbox\r\n").await;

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
async fn claiming_a_machine_pane_from_the_laptop_is_refused() {
    let (mut local, machine) = linked().await;
    let (here, _) = the_pane(&local, &machine);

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
async fn workspace_create_in_a_machine_project_runs_on_the_machine() {
    let (mut local, mut machine) = linked().await;
    machine.git_project("main").await;
    let theirs = machine.model();
    let git = theirs
        .projects
        .iter()
        .find(|p| matches!(p.kind, ProjectKind::Git { .. }))
        .expect("the machine's git project");
    let (root, there) = (git.root.clone(), git.id.clone());
    wait_for_model(&mut local, "the machine's git project in the copy", |m| {
        m.local_id(HOST, there.as_str()).is_some()
    })
    .await;
    let project = ProjectId(local_of(&local, there.as_str()));

    let created = local
        .api("workspace.create", json!({"project": project.as_str()}))
        .await
        .unwrap();

    assert_eq!(created["handle"], "untitled");
    assert_eq!(created["project"], project.as_str(), "{created}");
    assert_eq!(
        created["path"],
        root.to_str().unwrap(),
        "in the machine's project directory"
    );
    let theirs = machine.model();
    let machine_project = theirs.projects.iter().find(|p| p.root == root).unwrap();
    assert_eq!(
        machine_project.workspaces.len(),
        2,
        "the machine holds the workspace"
    );
    let id = WorkspaceId(created["id"].as_str().unwrap().to_string());
    assert_eq!(
        local_of(&local, machine_project.workspaces[1].id.as_str()),
        id.as_str(),
        "the answer names the workspace by its local id"
    );
    wait_for_model(&mut local, "the workspace in the copy", |m| {
        m.workspace(&id).is_some()
    })
    .await;
}

/// A key in a machine's project makes the workspace on the machine, and the hint row says so in
/// the words a key in a project of this machine does.
#[tokio::test]
async fn a_machine_workspace_create_from_a_key_says_what_a_local_one_says() {
    let (mut local, mut machine) = linked().await;
    machine.git_project("main").await;
    let main_there = machine
        .model()
        .projects
        .iter()
        .find(|p| matches!(p.kind, ProjectKind::Git { .. }))
        .expect("the machine's git project")
        .workspaces[0]
        .id
        .clone();
    wait_for_model(&mut local, "the machine's git project in the copy", |m| {
        m.local_id(HOST, main_there.as_str()).is_some()
    })
    .await;
    let main_here = local_of(&local, main_there.as_str());
    let client = local.client.clone();
    local.api("sidebar.show", json!({})).await.unwrap();

    // `n` on the row of the workspace the client is in: the Navigator's cursor starts there.
    local
        .api("workspace.focus", json!({"workspace": main_here}))
        .await
        .unwrap();
    local.key(client.clone(), "C-h").await;
    local.key(client.clone(), "n").await;
    let pill = |m: &domux_core::model::Model| {
        m.client(&client)
            .and_then(|v| v.pill.clone())
            .map(|p| (p.text, p.ok))
    };
    let model = wait_for_model(&mut local, "the machine's workspace in the copy", |m| {
        m.projects
            .iter()
            .any(|p| p.machine.is_some() && p.workspaces.len() == 2)
            && pill(m).is_some()
    })
    .await;
    let there = pill(&model);
    assert_eq!(
        there,
        Some(("Created untitled".to_string(), true)),
        "a key's call to the machine answers in the hint row"
    );

    local.git_project("main").await;
    let own_git = |p: &&domux_core::model::Project| {
        p.machine.is_none() && matches!(p.kind, ProjectKind::Git { .. })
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
    local.key(client.clone(), "n").await;
    let model = wait_for_model(&mut local, "the local workspace", |m| {
        m.projects
            .iter()
            .filter(own_git)
            .any(|p| p.workspaces.len() == 2)
    })
    .await;
    assert_eq!(pill(&model), there, "the two keys say different things");
}

#[tokio::test]
async fn focusing_a_machine_agent_s_pane_clears_unseen_on_the_machine() {
    let (mut local, mut machine) = linked().await;
    let (_, there) = the_pane(&local, &machine);
    a_waiting_agent(&mut local, &mut machine, &there).await;
    let agent = local.model().agents[0].id.clone();

    local
        .api(
            "agent.focus",
            json!({"agent": agent.as_str(), "client": local.client}),
        )
        .await
        .unwrap();

    eventually("the machine cleared its dot", || {
        !machine.model().agents[0].unseen
    })
    .await;
}

#[tokio::test]
async fn typing_in_a_machine_agent_s_pane_clears_unseen_on_the_machine() {
    let (mut local, mut machine) = linked().await;
    let (_, there) = show(&mut local, &mut machine).await;
    a_waiting_agent(&mut local, &mut machine, &there).await;

    let client = local.client.clone();
    local.type_text(client, "x").await;

    wait_for_input(&machine, &there, b"x").await;
    eventually("the machine cleared its dot", || {
        !machine.model().agents[0].unseen
    })
    .await;
}

#[tokio::test]
async fn a_key_release_after_leader_a_leaves_a_machine_dot_alone() {
    let (mut local, mut machine) = linked().await;
    let (here, there) = show(&mut local, &mut machine).await;
    a_waiting_agent(&mut local, &mut machine, &there).await;

    let client = local.client.clone();
    local.key(client.clone(), "C-s").await;
    local.key(client.clone(), "a").await;
    local.key_release(client.clone(), "a").await;
    round_trip(&mut local, &here).await;

    assert!(
        machine.model().agents[0].unseen,
        "the release took the machine's dot away"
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

/// A rename of a machine's project runs the machine's handler, and the new name comes back in
/// the tree (decision 0072).
#[tokio::test]
async fn renaming_a_machine_project_renames_it_on_the_machine_and_the_copy_follows() {
    let (mut local, machine) = linked().await;
    let there = machine.model().projects[0].id.clone();
    let project = ProjectId(local_of(&local, there.as_str()));

    local
        .api(
            "project.rename",
            json!({"project": project.as_str(), "name": "devbox-home"}),
        )
        .await
        .unwrap();

    assert_eq!(machine.model().project(&there).unwrap().name, "devbox-home");
    wait_for_model(&mut local, "the name in the copy", |m| {
        m.project(&project).is_some_and(|p| p.name == "devbox-home")
    })
    .await;
}

/// The machine let go of the project whose name box is open here. The box closes and the keys
/// go where Esc in the box sends them, rather than staying with a box that draws nothing
/// (decision 0072).
#[tokio::test]
async fn the_name_box_closes_when_the_machine_drops_its_project() {
    let (mut local, mut machine) = linked().await;
    let folder = machine.home().join("other");
    std::fs::create_dir_all(&folder).unwrap();
    let other = machine
        .api(
            "project.add",
            json!({"path": folder.canonicalize().unwrap().to_str().unwrap()}),
        )
        .await
        .unwrap();
    let there = other["project"].as_str().unwrap().to_string();
    wait_for_model(&mut local, "the second project in the copy", |m| {
        m.local_id(HOST, &there)
            .is_some_and(|id| m.project(&ProjectId(id)).is_some())
    })
    .await;
    let project = ProjectId(local_of(&local, &there));
    let workspace = local.model().project(&project).unwrap().workspaces[0]
        .id
        .clone();
    let client = local.client.clone();
    local.api("sidebar.show", json!({})).await.unwrap();
    local.key(client.clone(), "C-h").await;
    let cursor = |h: &Harness| {
        h.model()
            .client(&client)
            .and_then(|v| v.navigator_cursor.clone())
    };
    for _ in 0..10 {
        local.frame(client.clone()).await;
        if cursor(&local) == Some(RowTarget::Workspace(workspace.clone())) {
            break;
        }
        local.key(client.clone(), "j").await;
    }
    assert_eq!(
        cursor(&local),
        Some(RowTarget::Workspace(workspace)),
        "the cursor is on the machine's row"
    );
    local.key(client.clone(), "R").await;
    local
        .wait_for(
            client.clone(),
            |f| f.contains("Name project other"),
            DEADLINE,
        )
        .await;
    assert_eq!(
        local.model().client(&client).unwrap().overlay,
        Some(Overlay::NameProject(project.clone()))
    );

    machine
        .api("project.remove", json!({"project": there, "yes": true}))
        .await
        .unwrap();

    let model = wait_for_model(&mut local, "the project gone from the copy", |m| {
        m.project(&project).is_none()
    })
    .await;
    let view = model.client(&client).unwrap();
    assert_eq!(view.overlay, None, "the box is still open");
    let pane = model.tab(&view.tab).unwrap().focused.clone();
    assert_eq!(
        view.focus,
        Focus::Pane(pane),
        "the keys went where Esc in the box sends them"
    );
    let frame = local.frame(client.clone()).await;
    assert!(!frame.contains("Name project"), "{frame}");
}

/// A machine whose hello does not name `project.rename` is an older build that knows no such
/// method, so the call is refused here, in words that name the machine's version and the fix.
#[tokio::test]
async fn renaming_a_project_on_a_machine_without_the_capability_is_refused_naming_its_version() {
    let machine = support::machine::harness().await;
    let mut local = support::machine::harness().await;
    let older = LinkHello {
        version: "0.1.4".to_string(),
        link: LINK_VERSION,
        capabilities: Vec::new(),
    };
    local
        .links
        .route_saying(HOST, machine.socket_path().to_path_buf(), older);
    local
        .api("machine.add", json!({"host": HOST}))
        .await
        .unwrap();
    wait_for_model(&mut local, "the copy", |m| {
        !support::machine::copy(m).is_empty()
    })
    .await;
    let there = machine.model().projects[0].id.clone();
    let before = machine.model().projects[0].name.clone();
    let project = local_of(&local, there.as_str());

    let refused = local
        .api("project.rename", json!({"project": project, "name": "x"}))
        .await
        .expect_err("the machine cannot rename a project");

    assert_eq!(refused.code, ErrorCode::Unavailable);
    assert_eq!(
        refused.message,
        format!(
            "devbox runs domux 0.1.4, which cannot rename a project; install domux {} there",
            domux_core::VERSION
        )
    );
    assert_eq!(machine.model().projects[0].name, before);
}

/// A machine whose hello does not name `workspace.worktree` is an older build, so the call is
/// refused here in words that name its version (decision 0077).
#[tokio::test]
async fn a_worktree_on_a_machine_without_the_capability_is_refused_naming_its_version() {
    let machine = support::machine::harness().await;
    let mut local = support::machine::harness().await;
    let older = LinkHello {
        version: "0.1.5".to_string(),
        link: LINK_VERSION,
        capabilities: vec!["project.rename".to_string()],
    };
    local
        .links
        .route_saying(HOST, machine.socket_path().to_path_buf(), older);
    local
        .api("machine.add", json!({"host": HOST}))
        .await
        .unwrap();
    wait_for_model(&mut local, "the copy", |m| {
        !support::machine::copy(m).is_empty()
    })
    .await;
    let there = machine.model().projects[0].workspaces[0].id.clone();
    let workspace = local_of(&local, there.as_str());

    let refused = local
        .api(
            "workspace.worktree",
            json!({"workspace": workspace, "path": "/srv/app/.claude/worktrees/auth"}),
        )
        .await
        .expect_err("the machine cannot take on a worktree");

    assert_eq!(refused.code, ErrorCode::Unavailable);
    assert_eq!(
        refused.message,
        format!(
            "devbox runs domux 0.1.5, which cannot tie a workspace to a worktree; install domux {} there",
            domux_core::VERSION
        )
    );
}

/// `agent.rename` on a machine's agent runs on the machine, and the copy shows the name
/// (decision 0078).
#[tokio::test]
async fn naming_a_machines_agent_names_it_there_and_the_copy_follows() {
    let (mut local, mut machine) = linked().await;
    let there = machine.focused_pane(machine.client.clone());
    machine
        .report(
            there.clone(),
            domux_core::model::agent::AgentKind::Claude,
            r#"{"hook_event_name":"SessionStart","session_id":"r1"}"#,
        )
        .await;
    wait_for_model(&mut local, "the agent in the copy", |m| {
        !m.agents.is_empty()
    })
    .await;
    let here = local_of(&local, there.as_str());

    local
        .api(
            "agent.rename",
            json!({"pane": here, "name": "revert guides"}),
        )
        .await
        .expect("the machine names it");

    assert_eq!(
        machine.model().agents[0].name.as_deref(),
        Some("revert guides")
    );
    wait_for_model(&mut local, "the name in the copy", |m| {
        m.agents[0].name.as_deref() == Some("revert guides")
    })
    .await;
}

/// `workspace.worktree` on a machine's workspace runs on the machine, whose git lists the
/// worktree, and the copy follows (decision 0077).
#[tokio::test]
async fn a_worktree_for_a_machines_workspace_is_taken_on_by_the_machine() {
    let (mut local, mut machine) = linked().await;
    let root = machine.git_project("main").await;
    let made = machine
        .api("workspace.create", json!({"project": "audrey-app"}))
        .await
        .unwrap();
    let there = made["id"].as_str().unwrap().to_string();
    let worktree = root.join(".claude/worktrees/auth");
    domux_server::testing::worktree_add(&root, &worktree, "feat/auth", "origin/main").unwrap();
    let worktree = worktree.canonicalize().unwrap();
    wait_for_model(&mut local, "the machine's workspace in the copy", |m| {
        m.local_id(HOST, &there).is_some()
    })
    .await;
    let here = WorkspaceId(local_of(&local, &there));

    let took = local
        .api(
            "workspace.worktree",
            json!({"workspace": here.as_str(), "path": worktree}),
        )
        .await
        .expect("the machine takes it on");

    assert_eq!(took["id"], here.as_str(), "named in this machine's ids");
    let theirs = machine.model();
    let w = theirs.workspace(&WorkspaceId(there.clone())).unwrap();
    assert_eq!(w.path, worktree);
    assert_eq!(w.name.as_deref(), Some("feat/auth"));
    wait_for_model(&mut local, "the name in the copy", |m| {
        m.workspace(&here)
            .is_some_and(|w| w.name.as_deref() == Some("feat/auth"))
    })
    .await;
}

/// `project.add` with `machine` registers the folder on that machine, which reads `~` against
/// its own home, and the answer names the project in this machine's ids (decision 0072).
#[tokio::test]
async fn adding_a_project_on_a_machine_registers_it_there_and_the_copy_shows_it() {
    let (mut local, machine) = linked().await;
    let folder = machine.home().join("code/app");
    std::fs::create_dir_all(&folder).unwrap();

    let added = local
        .api(
            "project.add",
            json!({"path": "~/code/app", "machine": HOST}),
        )
        .await
        .unwrap();

    let root = folder.canonicalize().unwrap();
    let there = machine
        .model()
        .projects
        .iter()
        .find(|p| p.root == root)
        .map(|p| p.id.clone())
        .expect("the machine registered the folder");
    assert_eq!(added["project"], json!(local_of(&local, there.as_str())));
    assert_eq!(added["root"], json!(root));
    let project = ProjectId(local_of(&local, there.as_str()));
    let model = wait_for_model(&mut local, "the project in the copy", |m| {
        m.project(&project).is_some()
    })
    .await;
    let copy = model.project(&project).unwrap();
    assert_eq!(copy.machine.as_deref(), Some(HOST));
    assert_eq!(copy.name, "app");
    assert!(
        local
            .model()
            .projects
            .iter()
            .all(|p| p.machine.is_some() || p.root != root),
        "the folder was registered on the laptop too"
    );
}

/// A host this server has no machine for is told so, rather than sent anywhere.
#[tokio::test]
async fn adding_a_project_on_a_host_that_is_not_a_machine_is_refused() {
    let (mut local, _machine) = linked().await;

    let refused = local
        .api("project.add", json!({"path": "/tmp", "machine": "devbx"}))
        .await
        .expect_err("devbx is not a machine");

    assert_eq!(
        refused.message,
        "devbx is not a machine; add it with domux machine add devbx"
    );
}

/// A machine on 0.1.4 refuses a path that starts with `~` in words about its own rules, so the
/// call is refused here, naming its version. A full path works there, so it is sent.
#[tokio::test]
async fn adding_a_tilde_path_on_a_machine_without_the_capability_is_refused_but_a_full_path_is_not()
{
    let machine = support::machine::harness().await;
    let mut local = support::machine::harness().await;
    let older = LinkHello {
        version: "0.1.4".to_string(),
        link: LINK_VERSION,
        capabilities: vec![domux_core::machine::wire::PROJECT_RENAME.to_string()],
    };
    local
        .links
        .route_saying(HOST, machine.socket_path().to_path_buf(), older);
    local
        .api("machine.add", json!({"host": HOST}))
        .await
        .unwrap();
    wait_for_model(&mut local, "the copy", |m| {
        !support::machine::copy(m).is_empty()
    })
    .await;
    let folder = machine.home().join("app");
    std::fs::create_dir_all(&folder).unwrap();

    let refused = local
        .api("project.add", json!({"path": "~/app", "machine": HOST}))
        .await
        .expect_err("the machine cannot expand ~");
    assert_eq!(refused.code, ErrorCode::Unavailable);
    assert_eq!(
        refused.message,
        format!(
            "devbox runs domux 0.1.4, which cannot read a path under its home; give the full path, as devbox:/home/<you>/app, or install domux {} there",
            domux_core::VERSION
        )
    );
    assert_eq!(machine.model().projects.len(), 1);

    let full = folder.canonicalize().unwrap();
    local
        .api(
            "project.add",
            json!({"path": full.to_str().unwrap(), "machine": HOST}),
        )
        .await
        .unwrap();
    assert!(machine.model().projects.iter().any(|p| p.root == full));
}
