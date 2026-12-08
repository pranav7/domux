//! Machine panes (decision 0069): a pane of a machine that an attached client shows is watched
//! over the link, drawn by this server's own emulator from the machine's screen and output, and
//! typed into over the link. Every machine here is another harness reached through
//! `FakeLinkSpawner`, so no test runs ssh.

mod support;

use domux_core::ids::{PaneId, WorkspaceId};
use domux_core::machine::LinkState;
use domux_core::model::agent::AgentKind;
use domux_core::model::{Focus, RegionKind};
use domux_server::testing::Harness;
use serde_json::json;
use std::time::Duration;

use support::machine::{
    eventually, linked, take_down, tried_again, wait_for_machine, wait_for_model, DEADLINE, HOST,
};

/// What the machine's pane shows before the laptop watches it, so a frame that holds it is a frame
/// drawn from the machine's screen.
const MARKER: &str = "ready on devbox";

/// The machine's one pane, as the laptop names it and as the machine does.
fn the_pane(local: &Harness, machine: &Harness) -> (PaneId, PaneId) {
    let there = machine.model().all_pane_ids()[0].clone();
    let here = local
        .model()
        .local_id(HOST, there.as_str())
        .expect("the copy holds the machine's pane");
    (PaneId(here), there)
}

fn workspace_of(h: &Harness, pane: &PaneId) -> WorkspaceId {
    h.model()
        .pane_location(pane)
        .expect("the pane is in the model")
        .workspace
}

/// The laptop's own workspace, which holds none of the machine's panes.
fn own_workspace(h: &Harness) -> WorkspaceId {
    h.model()
        .projects
        .iter()
        .find(|p| p.machine.is_none())
        .expect("a project of this machine")
        .workspaces[0]
        .id
        .clone()
}

async fn focus_workspace(h: &mut Harness, workspace: &WorkspaceId) {
    h.api("workspace.focus", json!({"workspace": workspace.as_str()}))
        .await
        .unwrap();
}

/// Prints `MARKER` in the machine's pane, shows the pane on the laptop's client and waits until
/// the laptop draws the machine's screen.
async fn show(local: &mut Harness, machine: &mut Harness) -> (PaneId, PaneId) {
    let (here, there) = the_pane(local, machine);
    machine
        .feed_pane(there.clone(), format!("{MARKER}\r\n").as_bytes())
        .await;
    let workspace = workspace_of(local, &here);
    focus_workspace(local, &workspace).await;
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

#[tokio::test]
async fn a_machine_pane_on_screen_shows_what_the_machine_pane_shows() {
    let (mut local, mut machine) = linked().await;

    let (here, there) = show(&mut local, &mut machine).await;
    assert!(local.pane_is_running(&here), "the shown pane has a runtime");

    machine.feed_pane(there, b"and then some more").await;
    let client = local.client.clone();
    local
        .wait_for(client, |f| f.contains("and then some more"), DEADLINE)
        .await;
}

#[tokio::test]
async fn a_key_in_a_machine_pane_reaches_the_machine_pane() {
    let (mut local, mut machine) = linked().await;
    let (_, there) = show(&mut local, &mut machine).await;

    let client = local.client.clone();
    local.type_text(client.clone(), "ls").await;
    local.key(client, "Enter").await;

    wait_for_input(&machine, &there, b"ls\r").await;
    assert_eq!(machine.pane_input(&there), b"ls\r".to_vec());
}

#[tokio::test]
async fn a_machine_pane_answers_nothing_itself() {
    let (mut local, mut machine) = linked().await;
    let (_, there) = show(&mut local, &mut machine).await;

    // A device attributes query, which the machine's emulator answers into the pane.
    machine.feed_pane(there.clone(), b"\x1b[casked").await;
    let client = local.client.clone();
    local
        .wait_for(client.clone(), |f| f.contains("asked"), DEADLINE)
        .await;
    // The link carries the laptop's input in order, so an answer from the laptop's emulator
    // would reach the pane before this key does.
    local.type_text(client, "z").await;
    wait_for_input(&machine, &there, b"z").await;

    let input = machine.pane_input(&there);
    let answers = input.windows(3).filter(|w| *w == b"\x1b[?").count();
    assert_eq!(answers, 1, "one answer, the machine's: {input:?}");
    assert!(input.ends_with(b"cz"), "{input:?}");
}

#[tokio::test]
async fn a_pane_nobody_shows_is_not_watched() {
    let (mut local, mut machine) = linked().await;
    let (here, there) = the_pane(&local, &machine);
    local.frame(local.client.clone()).await;
    assert!(
        !local.pane_is_running(&here),
        "a pane on a tab nobody shows has a runtime"
    );

    show(&mut local, &mut machine).await;
    assert!(local.pane_is_running(&here));
    // While the link watches the pane, the laptop gives it its size, and the machine's own
    // client does not take it back.
    let laptop = local.pane_size(&here);
    let machine_client = machine.client.clone();
    machine.resize(machine_client.clone(), 120, 40).await;
    machine.frame(machine_client).await;
    assert_eq!(
        machine.pane_size(&there),
        laptop,
        "the machine took the pane"
    );

    let own = own_workspace(&local);
    focus_workspace(&mut local, &own).await;
    local.frame(local.client.clone()).await;
    assert!(
        !local.pane_is_running(&here),
        "a pane nobody shows any more kept its runtime"
    );
    // The machine stopped watching it, so its own client sizes it again.
    eventually("the machine still watches the pane", || {
        machine.pane_size(&there).cols > laptop.cols
    })
    .await;
}

#[tokio::test]
async fn showing_a_pane_again_starts_from_a_fresh_screen() {
    let (mut local, mut machine) = linked().await;
    let (here, there) = show(&mut local, &mut machine).await;
    let own = own_workspace(&local);
    focus_workspace(&mut local, &own).await;
    local.frame(local.client.clone()).await;
    assert!(!local.pane_is_running(&here));

    // The machine's pane clears its screen while nobody on the laptop shows it.
    machine
        .feed_pane(there, b"\x1b[2J\x1b[Hwhile you were away")
        .await;
    let workspace = workspace_of(&local, &here);
    focus_workspace(&mut local, &workspace).await;

    let client = local.client.clone();
    let frame = local
        .wait_for(client, |f| f.contains("while you were away"), DEADLINE)
        .await;
    assert!(
        !frame.contains(MARKER),
        "the old screen was kept under the new one:\n{frame}"
    );
}

#[tokio::test]
async fn a_resized_screen_resizes_the_machine_pane() {
    let (mut local, mut machine) = linked().await;
    let (here, there) = show(&mut local, &mut machine).await;
    let before = local.pane_size(&here);
    eventually("the machine's pane took the laptop's size", || {
        machine.pane_size(&there) == before
    })
    .await;

    let client = local.client.clone();
    local.resize(client.clone(), 100, 30).await;
    local.frame(client).await;
    let after = local.pane_size(&here);
    assert_ne!(after, before, "the resize changed the pane's screen");

    eventually("the machine's pane took the laptop's new size", || {
        machine.pane_size(&there) == after
    })
    .await;
}

#[tokio::test]
async fn input_to_a_down_machine_is_refused_with_a_toast() {
    let (mut local, mut machine) = linked().await;
    let (_, there) = show(&mut local, &mut machine).await;
    take_down(&mut local, &mut machine, "Connection refused").await;

    let client = local.client.clone();
    local.type_text(client.clone(), "x").await;

    let frame = local
        .wait_for(
            client,
            |f| f.contains("devbox is not connected") && f.contains("Connection refused"),
            DEADLINE,
        )
        .await;
    assert!(
        frame.contains(MARKER),
        "a down machine's pane keeps its last screen:\n{frame}"
    );
    assert!(
        !machine.pane_input(&there).contains(&b'x'),
        "the key reached the machine"
    );
}

#[tokio::test]
async fn a_link_that_comes_back_watches_the_pane_again_from_a_fresh_screen() {
    let (mut local, mut machine) = linked().await;
    let (_, there) = show(&mut local, &mut machine).await;
    take_down(&mut local, &mut machine, "Connection refused").await;
    machine
        .feed_pane(there, b"\x1b[2J\x1b[Hafter the drop")
        .await;

    local.links.route(HOST, machine.socket_path().to_path_buf());
    // Past the wait after one failure.
    local.advance(Duration::from_secs(3));
    let attempts = local.links.attempts().len();
    tried_again(&mut local, attempts + 1).await;
    wait_for_machine(&mut local, "the link back", |r| r.state == LinkState::Live).await;

    let client = local.client.clone();
    let frame = local
        .wait_for(client, |f| f.contains("after the drop"), DEADLINE)
        .await;
    assert!(
        !frame.contains(MARKER),
        "the last screen was kept under the fresh one:\n{frame}"
    );
}

#[tokio::test]
async fn a_machine_pane_s_foreground_command_passes_its_keys_through() {
    let (mut local, mut machine) = linked().await;
    let (here, there) = the_pane(&local, &machine);
    machine.set_foreground_for(&there, Some("fzf")).await;
    machine.tick().await;
    wait_for_model(&mut local, "the tree named fzf", |m| {
        m.pane(&here).and_then(|p| p.command.as_deref()) == Some("fzf")
    })
    .await;
    show(&mut local, &mut machine).await;

    let client = local.client.clone();
    local.key(client.clone(), "C-l").await;

    wait_for_input(&machine, &there, b"\x0c").await;
    local.frame(client.clone()).await;
    assert_eq!(local.focused_pane(client), here, "domux kept nothing");
}

#[tokio::test]
async fn a_claim_on_the_machine_holds_the_keys_on_the_laptop() {
    let (mut local, mut machine) = linked().await;
    let (here, there) = the_pane(&local, &machine);
    let group = machine.set_foreground_for(&there, Some("nvim")).await;
    machine.inspector.set_group(std::process::id(), group);
    machine
        .api("pane.claim_passthrough", json!({"pane": there.as_str()}))
        .await
        .unwrap();
    machine.tick().await;
    wait_for_model(&mut local, "the tree said the pane holds its keys", |m| {
        m.pane(&here).is_some_and(|p| p.holds_keys)
    })
    .await;
    show(&mut local, &mut machine).await;
    local.api("sidebar.show", json!({})).await.unwrap();

    let client = local.client.clone();
    local.key(client.clone(), "C-h").await;

    wait_for_input(&machine, &there, b"\x08").await;
    let model = local.model();
    assert_eq!(
        model.client(&client).map(|v| v.focus.clone()),
        Some(Focus::Pane(here)),
        "C-h went to the claimant, not to domux"
    );
}

#[tokio::test]
async fn a_focus_request_from_a_machine_program_moves_the_laptop_s_focus() {
    let (mut local, mut machine) = linked().await;
    let (_, there) = the_pane(&local, &machine);
    // The program that asks is the one that claimed the keys (decision 0054).
    let group = machine.set_foreground_for(&there, Some("nvim")).await;
    machine.inspector.set_group(std::process::id(), group);
    machine
        .api("pane.claim_passthrough", json!({"pane": there.as_str()}))
        .await
        .unwrap();
    show(&mut local, &mut machine).await;
    local.api("sidebar.show", json!({})).await.unwrap();
    let client = local.client.clone();

    // At the left edge of the machine's only pane, so the laptop's focus moves into the
    // sidebar.
    machine
        .api("focus.left", json!({"pane": there.as_str()}))
        .await
        .unwrap();

    wait_for_model(&mut local, "the laptop's focus moved", |m| {
        m.client(&client).map(|v| v.focus.clone())
            == Some(Focus::Region(RegionKind::SidebarProjects))
    })
    .await;
    let theirs = machine.model();
    assert_eq!(
        theirs.client(&machine.client).map(|v| v.focus.clone()),
        Some(Focus::Pane(there)),
        "the machine moved its own focus"
    );
}

#[tokio::test]
async fn a_bell_in_a_machine_pane_rings_on_the_laptop() {
    let (mut local, mut machine) = linked().await;
    let (_, there) = show(&mut local, &mut machine).await;
    let client = local.client.clone();
    assert_eq!(local.bells(client.clone()).await, 0);

    machine.feed_pane(there, b"\x07").await;

    let deadline = tokio::time::Instant::now() + DEADLINE;
    while local.bells(client.clone()).await == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the bell did not ring on the laptop"
        );
    }
    assert_eq!(local.bells(client).await, 1);
}

#[tokio::test]
async fn a_clipboard_write_in_a_machine_pane_reaches_the_laptop_s_client() {
    let (mut local, mut machine) = linked().await;
    let (_, there) = show(&mut local, &mut machine).await;
    let client = local.client.clone();

    machine
        .feed_pane(there, b"\x1b]52;c;ZnJvbSBkZXZib3g=\x07")
        .await;

    let deadline = tokio::time::Instant::now() + DEADLINE;
    while local.pane_clipboard(client.clone()).await.is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the clipboard write did not reach the laptop"
        );
    }
    assert_eq!(
        local.pane_clipboard(client).await,
        vec!["from devbox".to_string()]
    );
}

#[tokio::test]
async fn a_machine_pane_s_screen_writes_no_clipboard() {
    let (mut local, mut machine) = linked().await;
    let (here, there) = the_pane(&local, &machine);

    // Written before the laptop watches the pane, so it reaches the laptop only in the screen.
    machine
        .feed_pane(there.clone(), b"\x1b]52;c;c3RhbGU=\x07")
        .await;
    show(&mut local, &mut machine).await;
    assert!(local.pane_is_running(&here));

    let client = local.client.clone();
    assert!(
        local.pane_clipboard(client).await.is_empty(),
        "a replayed screen is not a new copy"
    );
}

#[tokio::test]
async fn a_shown_tab_s_area_reaches_the_machine() {
    let (mut local, mut machine) = linked().await;
    let (_, left_there) = the_pane(&local, &machine);
    machine
        .api("pane.split", json!({"dir": "right"}))
        .await
        .unwrap();
    // With no client of its own, the machine lays the tab out in the area the link sent.
    let machine_client = machine.client.clone();
    machine.detach(machine_client).await;
    eventually("the machine's client did not detach", || {
        machine.model().clients.is_empty()
    })
    .await;
    wait_for_model(&mut local, "the split in the copy", |m| {
        m.all_pane_ids().len() == 3
    })
    .await;
    let left_here = PaneId(local.model().local_id(HOST, left_there.as_str()).unwrap());
    // Twice as wide as the 80 columns the machine would assume for a tab nobody shows.
    let client = local.client.clone();
    local.resize(client, 160, 40).await;
    show(&mut local, &mut machine).await;
    let before = local.pane_size(&left_here).cols;

    machine
        .api(
            "pane.resize",
            json!({"pane": left_there.as_str(), "dir": "right", "cells": 10}),
        )
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + DEADLINE;
    let grown = loop {
        local.frame(local.client.clone()).await;
        let now = local.pane_size(&left_here).cols;
        if now != before {
            break now - before;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the resize never reached the laptop"
        );
    };
    assert!(
        (9..=11).contains(&grown),
        "10 cells on the machine are {grown} columns on the laptop"
    );
}

#[tokio::test]
async fn a_pane_that_leaves_the_screen_leaves_copy_mode() {
    let (mut local, mut machine) = linked().await;
    let (here, _) = show(&mut local, &mut machine).await;
    local.api("pane.copy_mode", json!({})).await.unwrap();
    local.frame(local.client.clone()).await;
    assert!(local.model().pane(&here).unwrap().copy_mode);

    let own = own_workspace(&local);
    focus_workspace(&mut local, &own).await;
    local.frame(local.client.clone()).await;

    assert!(!local.pane_is_running(&here));
    assert!(
        !local.model().pane(&here).unwrap().copy_mode,
        "the model says copy mode for a pane with no screen"
    );
}

#[tokio::test]
async fn refused_input_leaves_unseen_alone() {
    let (mut local, mut machine) = linked().await;
    let (_, there) = show(&mut local, &mut machine).await;
    machine
        .report(
            there.clone(),
            AgentKind::Claude,
            r#"{"hook_event_name":"SessionStart","session_id":"r1"}"#,
        )
        .await;
    machine
        .report(
            there,
            AgentKind::Claude,
            r#"{"hook_event_name":"Notification","session_id":"r1","notification_type":"permission_prompt","message":"m"}"#,
        )
        .await;
    wait_for_model(&mut local, "the machine's agent waiting, unseen", |m| {
        m.agents.iter().any(|a| a.unseen)
    })
    .await;
    take_down(&mut local, &mut machine, "Connection refused").await;

    let client = local.client.clone();
    local.type_text(client.clone(), "x").await;
    local.paste(client.clone(), "y").await;
    local
        .wait_for(client, |f| f.contains("devbox is not connected"), DEADLINE)
        .await;

    assert!(
        local.model().agents.iter().all(|a| a.unseen),
        "input that never reached the pane cleared unseen"
    );
}

#[tokio::test]
async fn an_upgrade_with_a_machine_pane_on_screen_hands_over_and_watches_it_again() {
    let (mut local, mut machine) = linked().await;
    let (here, there) = show(&mut local, &mut machine).await;
    let spawned = local.spawner.as_ref().unwrap().requests().len();
    let attempts = local.links.attempts().len();

    local.upgrade().await;

    assert_eq!(
        local.spawner.as_ref().unwrap().requests().len(),
        spawned,
        "the upgrade started a pane"
    );
    // The new server connects again on its own.
    tried_again(&mut local, attempts + 1).await;
    wait_for_machine(&mut local, "the link back", |r| r.state == LinkState::Live).await;
    machine
        .feed_pane(there, b"\x1b[2J\x1b[Hafter the upgrade")
        .await;
    let client = local.client.clone();
    local
        .wait_for(client, |f| f.contains("after the upgrade"), DEADLINE)
        .await;
    assert!(local.pane_is_running(&here));
}
