//! Remote panes (decision 0069): a pane of a remote that an attached client shows is watched
//! over the link, drawn by this server's own emulator from the remote's screen and output, and
//! typed into over the link. Every remote here is another harness reached through
//! `FakeLinkSpawner`, so no test runs ssh.

mod support;

use domux_core::ids::{PaneId, WorkspaceId};
use domux_core::model::agent::AgentKind;
use domux_core::model::{Focus, RegionKind};
use domux_core::remote::LinkState;
use domux_server::testing::Harness;
use serde_json::json;
use std::time::Duration;

use support::remote::{
    eventually, linked, take_down, tried_again, wait_for_model, wait_for_remote, DEADLINE, HOST,
};

/// What the remote pane shows before the laptop watches it, so a frame that holds it is a frame
/// drawn from the remote's screen.
const MARKER: &str = "ready on devbox";

/// The remote's one pane, as the laptop names it and as the remote does.
fn the_pane(local: &Harness, remote: &Harness) -> (PaneId, PaneId) {
    let there = remote.model().all_pane_ids()[0].clone();
    let here = local
        .model()
        .local_id(HOST, there.as_str())
        .expect("the copy holds the remote's pane");
    (PaneId(here), there)
}

fn workspace_of(h: &Harness, pane: &PaneId) -> WorkspaceId {
    h.model()
        .pane_location(pane)
        .expect("the pane is in the model")
        .workspace
}

/// The laptop's own workspace, which holds none of the remote's panes.
fn own_workspace(h: &Harness) -> WorkspaceId {
    h.model()
        .projects
        .iter()
        .find(|p| p.remote.is_none())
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

/// Prints `MARKER` in the remote pane, shows the pane on the laptop's client and waits until
/// the laptop draws the remote's screen.
async fn show(local: &mut Harness, remote: &mut Harness) -> (PaneId, PaneId) {
    let (here, there) = the_pane(local, remote);
    remote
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

#[tokio::test]
async fn a_remote_pane_on_screen_shows_what_the_remote_pane_shows() {
    let (mut local, mut remote) = linked().await;

    let (here, there) = show(&mut local, &mut remote).await;
    assert!(local.pane_is_running(&here), "the shown pane has a runtime");

    remote.feed_pane(there, b"and then some more").await;
    let client = local.client.clone();
    local
        .wait_for(client, |f| f.contains("and then some more"), DEADLINE)
        .await;
}

#[tokio::test]
async fn a_key_in_a_remote_pane_reaches_the_remote_pane() {
    let (mut local, mut remote) = linked().await;
    let (_, there) = show(&mut local, &mut remote).await;

    let client = local.client.clone();
    local.type_text(client.clone(), "ls").await;
    local.key(client, "Enter").await;

    wait_for_input(&remote, &there, b"ls\r").await;
    assert_eq!(remote.pane_input(&there), b"ls\r".to_vec());
}

#[tokio::test]
async fn a_remote_pane_answers_nothing_itself() {
    let (mut local, mut remote) = linked().await;
    let (_, there) = show(&mut local, &mut remote).await;

    // A device attributes query, which the remote's emulator answers into the pane.
    remote.feed_pane(there.clone(), b"\x1b[casked").await;
    let client = local.client.clone();
    local
        .wait_for(client.clone(), |f| f.contains("asked"), DEADLINE)
        .await;
    // The link carries the laptop's input in order, so an answer from the laptop's emulator
    // would reach the pane before this key does.
    local.type_text(client, "z").await;
    wait_for_input(&remote, &there, b"z").await;

    let input = remote.pane_input(&there);
    let answers = input.windows(3).filter(|w| *w == b"\x1b[?").count();
    assert_eq!(answers, 1, "one answer, the remote's: {input:?}");
    assert!(input.ends_with(b"cz"), "{input:?}");
}

#[tokio::test]
async fn a_pane_nobody_shows_is_not_watched() {
    let (mut local, mut remote) = linked().await;
    let (here, there) = the_pane(&local, &remote);
    local.frame(local.client.clone()).await;
    assert!(
        !local.pane_is_running(&here),
        "a pane on a tab nobody shows has a runtime"
    );

    show(&mut local, &mut remote).await;
    assert!(local.pane_is_running(&here));
    // While the link watches the pane, the laptop gives it its size, and the remote's own
    // client does not take it back.
    let laptop = local.pane_size(&here);
    let remote_client = remote.client.clone();
    remote.resize(remote_client.clone(), 120, 40).await;
    remote.frame(remote_client).await;
    assert_eq!(remote.pane_size(&there), laptop, "the remote took the pane");

    let own = own_workspace(&local);
    focus_workspace(&mut local, &own).await;
    local.frame(local.client.clone()).await;
    assert!(
        !local.pane_is_running(&here),
        "a pane nobody shows any more kept its runtime"
    );
    // The remote stopped watching it, so its own client sizes it again.
    eventually("the remote still watches the pane", || {
        remote.pane_size(&there).cols > laptop.cols
    })
    .await;
}

#[tokio::test]
async fn showing_a_pane_again_starts_from_a_fresh_screen() {
    let (mut local, mut remote) = linked().await;
    let (here, there) = show(&mut local, &mut remote).await;
    let own = own_workspace(&local);
    focus_workspace(&mut local, &own).await;
    local.frame(local.client.clone()).await;
    assert!(!local.pane_is_running(&here));

    // The remote pane clears its screen while nobody on the laptop shows it.
    remote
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
async fn a_resized_screen_resizes_the_remote_pane() {
    let (mut local, mut remote) = linked().await;
    let (here, there) = show(&mut local, &mut remote).await;
    let before = local.pane_size(&here);
    eventually("the remote pane took the laptop's size", || {
        remote.pane_size(&there) == before
    })
    .await;

    let client = local.client.clone();
    local.resize(client.clone(), 100, 30).await;
    local.frame(client).await;
    let after = local.pane_size(&here);
    assert_ne!(after, before, "the resize changed the pane's screen");

    eventually("the remote pane took the laptop's new size", || {
        remote.pane_size(&there) == after
    })
    .await;
}

#[tokio::test]
async fn input_to_a_down_remote_is_refused_with_a_toast() {
    let (mut local, mut remote) = linked().await;
    let (_, there) = show(&mut local, &mut remote).await;
    take_down(&mut local, &mut remote, "Connection refused").await;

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
        "a down remote's pane keeps its last screen:\n{frame}"
    );
    assert!(
        !remote.pane_input(&there).contains(&b'x'),
        "the key reached the remote"
    );
}

#[tokio::test]
async fn a_link_that_comes_back_watches_the_pane_again_from_a_fresh_screen() {
    let (mut local, mut remote) = linked().await;
    let (_, there) = show(&mut local, &mut remote).await;
    take_down(&mut local, &mut remote, "Connection refused").await;
    remote
        .feed_pane(there, b"\x1b[2J\x1b[Hafter the drop")
        .await;

    local.links.route(HOST, remote.socket_path().to_path_buf());
    // Past the wait after one failure.
    local.advance(Duration::from_secs(3));
    let attempts = local.links.attempts().len();
    tried_again(&mut local, attempts + 1).await;
    wait_for_remote(&mut local, "the link back", |r| r.state == LinkState::Live).await;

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
async fn a_remote_pane_s_foreground_command_passes_its_keys_through() {
    let (mut local, mut remote) = linked().await;
    let (here, there) = the_pane(&local, &remote);
    remote.set_foreground_for(&there, Some("fzf")).await;
    remote.tick().await;
    wait_for_model(&mut local, "the tree named fzf", |m| {
        m.pane(&here).and_then(|p| p.command.as_deref()) == Some("fzf")
    })
    .await;
    show(&mut local, &mut remote).await;

    let client = local.client.clone();
    local.key(client.clone(), "C-l").await;

    wait_for_input(&remote, &there, b"\x0c").await;
    local.frame(client.clone()).await;
    assert_eq!(local.focused_pane(client), here, "domux kept nothing");
}

#[tokio::test]
async fn a_claim_on_the_remote_holds_the_keys_on_the_laptop() {
    let (mut local, mut remote) = linked().await;
    let (here, there) = the_pane(&local, &remote);
    let group = remote.set_foreground_for(&there, Some("nvim")).await;
    remote.inspector.set_group(std::process::id(), group);
    remote
        .api("pane.claim_passthrough", json!({"pane": there.as_str()}))
        .await
        .unwrap();
    remote.tick().await;
    wait_for_model(&mut local, "the tree said the pane holds its keys", |m| {
        m.pane(&here).is_some_and(|p| p.holds_keys)
    })
    .await;
    show(&mut local, &mut remote).await;
    local.api("sidebar.show", json!({})).await.unwrap();

    let client = local.client.clone();
    local.key(client.clone(), "C-h").await;

    wait_for_input(&remote, &there, b"\x08").await;
    let model = local.model();
    assert_eq!(
        model.client(&client).map(|v| v.focus.clone()),
        Some(Focus::Pane(here)),
        "C-h went to the claimant, not to domux"
    );
}

#[tokio::test]
async fn a_focus_request_from_a_remote_program_moves_the_laptop_s_focus() {
    let (mut local, mut remote) = linked().await;
    let (_, there) = the_pane(&local, &remote);
    // The program that asks is the one that claimed the keys (decision 0054).
    let group = remote.set_foreground_for(&there, Some("nvim")).await;
    remote.inspector.set_group(std::process::id(), group);
    remote
        .api("pane.claim_passthrough", json!({"pane": there.as_str()}))
        .await
        .unwrap();
    show(&mut local, &mut remote).await;
    local.api("sidebar.show", json!({})).await.unwrap();
    let client = local.client.clone();

    // At the left edge of the remote's only pane, so the laptop's focus moves into the
    // sidebar.
    remote
        .api("focus.left", json!({"pane": there.as_str()}))
        .await
        .unwrap();

    wait_for_model(&mut local, "the laptop's focus moved", |m| {
        m.client(&client).map(|v| v.focus.clone())
            == Some(Focus::Region(RegionKind::SidebarProjects))
    })
    .await;
    let theirs = remote.model();
    assert_eq!(
        theirs.client(&remote.client).map(|v| v.focus.clone()),
        Some(Focus::Pane(there)),
        "the remote moved its own focus"
    );
}

#[tokio::test]
async fn a_bell_in_a_remote_pane_rings_on_the_laptop() {
    let (mut local, mut remote) = linked().await;
    let (_, there) = show(&mut local, &mut remote).await;
    let client = local.client.clone();
    assert_eq!(local.bells(client.clone()).await, 0);

    remote.feed_pane(there, b"\x07").await;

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
async fn a_clipboard_write_in_a_remote_pane_reaches_the_laptop_s_client() {
    let (mut local, mut remote) = linked().await;
    let (_, there) = show(&mut local, &mut remote).await;
    let client = local.client.clone();

    remote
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
async fn a_remote_pane_s_screen_writes_no_clipboard() {
    let (mut local, mut remote) = linked().await;
    let (here, there) = the_pane(&local, &remote);

    // Written before the laptop watches the pane, so it reaches the laptop only in the screen.
    remote
        .feed_pane(there.clone(), b"\x1b]52;c;c3RhbGU=\x07")
        .await;
    show(&mut local, &mut remote).await;
    assert!(local.pane_is_running(&here));

    let client = local.client.clone();
    assert!(
        local.pane_clipboard(client).await.is_empty(),
        "a replayed screen is not a new copy"
    );
}

#[tokio::test]
async fn a_shown_tab_s_area_reaches_the_remote() {
    let (mut local, mut remote) = linked().await;
    let (_, left_there) = the_pane(&local, &remote);
    remote
        .api("pane.split", json!({"dir": "right"}))
        .await
        .unwrap();
    // With no client of its own, the remote lays the tab out in the area the link sent.
    let remote_client = remote.client.clone();
    remote.detach(remote_client).await;
    eventually("the remote's client did not detach", || {
        remote.model().clients.is_empty()
    })
    .await;
    wait_for_model(&mut local, "the split in the copy", |m| {
        m.all_pane_ids().len() == 3
    })
    .await;
    let left_here = PaneId(local.model().local_id(HOST, left_there.as_str()).unwrap());
    // Twice as wide as the 80 columns the remote would assume for a tab nobody shows.
    let client = local.client.clone();
    local.resize(client, 160, 40).await;
    show(&mut local, &mut remote).await;
    let before = local.pane_size(&left_here).cols;

    remote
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
        "10 cells on the remote are {grown} columns on the laptop"
    );
}

#[tokio::test]
async fn a_pane_that_leaves_the_screen_leaves_copy_mode() {
    let (mut local, mut remote) = linked().await;
    let (here, _) = show(&mut local, &mut remote).await;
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
    let (mut local, mut remote) = linked().await;
    let (_, there) = show(&mut local, &mut remote).await;
    remote
        .report(
            there.clone(),
            AgentKind::Claude,
            r#"{"hook_event_name":"SessionStart","session_id":"r1"}"#,
        )
        .await;
    remote
        .report(
            there,
            AgentKind::Claude,
            r#"{"hook_event_name":"Notification","session_id":"r1","notification_type":"permission_prompt","message":"m"}"#,
        )
        .await;
    wait_for_model(&mut local, "the remote's agent waiting, unseen", |m| {
        m.agents.iter().any(|a| a.unseen)
    })
    .await;
    take_down(&mut local, &mut remote, "Connection refused").await;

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
async fn an_upgrade_with_a_remote_pane_on_screen_hands_over_and_watches_it_again() {
    let (mut local, mut remote) = linked().await;
    let (here, there) = show(&mut local, &mut remote).await;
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
    wait_for_remote(&mut local, "the link back", |r| r.state == LinkState::Live).await;
    remote
        .feed_pane(there, b"\x1b[2J\x1b[Hafter the upgrade")
        .await;
    let client = local.client.clone();
    local
        .wait_for(client, |f| f.contains("after the upgrade"), DEADLINE)
        .await;
    assert!(local.pane_is_running(&here));
}
