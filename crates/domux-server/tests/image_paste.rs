//! Pasting an image into an agent on a machine (decision 0074): the client sends the image, the
//! machine saves it under its state directory and pastes the file's path into the pane, the way
//! a terminal pastes a dragged file. Every machine here is another harness reached through
//! `FakeLinkSpawner`, so no test runs ssh.

mod support;

use domux_core::ids::PaneId;
use domux_core::image::Image;
use domux_core::machine::wire::{LinkHello, LINK_VERSION};
use domux_core::model::agent::AgentKind;
use domux_server::testing::Harness;
use serde_json::json;
use std::time::Duration;

use support::machine::{wait_for_model, DEADLINE, HOST};

const MARKER: &str = "ready on devbox";
const STARTS: &str = r#"{"hook_event_name":"SessionStart","session_id":"r1"}"#;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nred";

fn png() -> Image {
    Image::from_bytes(PNG.to_vec()).unwrap()
}

/// Shows the machine's one pane on the laptop's client, and answers it as the laptop names it
/// and as the machine does.
async fn show(local: &mut Harness, machine: &mut Harness) -> (PaneId, PaneId) {
    let there = machine.model().all_pane_ids()[0].clone();
    let here = PaneId(
        local
            .model()
            .local_id(HOST, there.as_str())
            .expect("the copy holds the machine's pane"),
    );
    machine
        .feed_pane(there.clone(), format!("{MARKER}\r\n").as_bytes())
        .await;
    let workspace = local.model().pane_location(&here).unwrap().workspace;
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

/// Starts an agent in the machine's pane and waits until the laptop's copy has it.
async fn start_agent(local: &mut Harness, machine: &mut Harness, there: &PaneId) {
    machine
        .report(there.clone(), AgentKind::Claude, STARTS)
        .await;
    wait_for_model(local, "the machine's agent", |m| !m.agents.is_empty()).await;
}

/// Waits until `done` holds for what the machine's pane has been sent.
async fn wait_for_input(machine: &Harness, pane: &PaneId, done: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        let input = machine.pane_input(pane);
        if done(&input) {
            return input;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the pane was never sent what was waited for; it was sent {input:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn an_image_pasted_into_a_machine_agent_reaches_it_as_the_path_of_a_saved_file() {
    let (mut local, mut machine) = support::machine::linked().await;
    let (_, there) = show(&mut local, &mut machine).await;
    start_agent(&mut local, &mut machine, &there).await;
    let client = local.client.clone();
    assert_eq!(
        local.takes_images(client.clone()).await.last(),
        Some(&true),
        "the client was not told that ctrl+v reaches an agent on a machine"
    );

    local.paste_images(client, vec![png()]).await;

    let dir = domux_core::paths::pasted_dir_under(machine.state_dir());
    let prefix = dir.display().to_string();
    let input = wait_for_input(&machine, &there, |i| {
        String::from_utf8_lossy(i).contains(&prefix)
    })
    .await;
    let path = String::from_utf8(input).unwrap();
    assert!(
        path.starts_with(&prefix) && path.ends_with(".png"),
        "{path:?}"
    );
    assert_eq!(std::fs::read(&path).unwrap(), PNG);
}

#[tokio::test]
async fn a_machine_pane_with_no_agent_does_not_take_images() {
    let (mut local, mut machine) = support::machine::linked().await;
    show(&mut local, &mut machine).await;
    let client = local.client.clone();
    assert_ne!(local.takes_images(client).await.last(), Some(&true));
}

/// The focus left the agent before the images arrived, or the pane was never a machine's: the
/// message is the ctrl+v the client would have sent, and the pane gets that.
#[tokio::test]
async fn images_for_a_pane_that_does_not_take_them_are_the_key_they_stand_in_for() {
    let mut local = support::machine::harness().await;
    let client = local.client.clone();
    let pane = local.focused_pane(client.clone());
    assert_ne!(local.takes_images(client.clone()).await.last(), Some(&true));

    local.paste_images(client, vec![png()]).await;

    let deadline = tokio::time::Instant::now() + DEADLINE;
    while local.pane_input(&pane) != vec![0x16] {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the pane was sent {:?}",
            local.pane_input(&pane)
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A machine whose hello does not name `pane.paste_images` cannot read the frame, so the paste is
/// refused here, in words that name the machine's version and the fix.
#[tokio::test]
async fn an_image_pasted_on_a_machine_without_the_capability_is_refused_naming_its_version() {
    let mut machine = support::machine::harness().await;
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
    let (_, there) = show(&mut local, &mut machine).await;
    start_agent(&mut local, &mut machine, &there).await;
    let client = local.client.clone();

    local.paste_images(client.clone(), vec![png()]).await;

    local
        .wait_for(client, |f| f.contains("cannot paste an image"), DEADLINE)
        .await;
    assert!(machine.pane_input(&there).is_empty());
    let dir = domux_core::paths::pasted_dir_under(machine.state_dir());
    assert!(
        !dir.exists(),
        "the machine saved an image it was never sent"
    );
}
