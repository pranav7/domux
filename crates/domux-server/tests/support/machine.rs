//! What the machine tests share (decision 0069): a local harness linked to a second one through
//! `FakeLinkSpawner`, and bounded waits for the states a link moves through. No test runs ssh.

#![allow(dead_code)]

use domux_core::api::MachineInfo;
use domux_core::config::Config;
use domux_core::machine::LinkState;
use domux_core::model::{Model, Project};
use domux_server::testing::Harness;
use serde_json::json;
use std::time::Duration;

/// Every wait here is bounded, so a state that never arrives fails with its name.
pub const DEADLINE: Duration = Duration::from_secs(5);

/// The host every test names its machine by.
pub const HOST: &str = "devbox";

pub async fn harness() -> Harness {
    Harness::start(Config::default(), 80, 24).await
}

/// Waits until `done` holds, and fails with `what` when it does not within the deadline.
pub async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    while !done() {
        assert!(tokio::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub async fn machines(h: &mut Harness) -> Vec<MachineInfo> {
    serde_json::from_value(h.api("machine.list", json!({})).await.unwrap()).unwrap()
}

/// The one machine the harness has.
pub async fn machine_info(h: &mut Harness) -> MachineInfo {
    let mut all = machines(h).await;
    assert_eq!(all.len(), 1, "one machine: {all:?}");
    all.remove(0)
}

/// The machine, once it says what the test is waiting for.
pub async fn wait_for_machine(
    h: &mut Harness,
    what: &str,
    pred: impl Fn(&MachineInfo) -> bool,
) -> MachineInfo {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    loop {
        let info = machine_info(h).await;
        if pred(&info) {
            return info;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("{what} did not happen within {DEADLINE:?}; the machine is {info:?}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The model, once it says what the test is waiting for.
pub async fn wait_for_model(h: &mut Harness, what: &str, pred: impl Fn(&Model) -> bool) -> Model {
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

/// The projects of `HOST` in the model.
pub fn copy(model: &Model) -> Vec<&Project> {
    model
        .projects
        .iter()
        .filter(|p| p.machine.as_deref() == Some(HOST))
        .collect()
}

/// A local harness linked to a second harness as its machine, with the copy filled in.
pub async fn linked() -> (Harness, Harness) {
    let machine = harness().await;
    let mut local = harness().await;
    local.link_to(&machine, HOST).await;
    wait_for_model(&mut local, "the copy", |m| !copy(m).is_empty()).await;
    (local, machine)
}

/// Runs the tick until the harness has made `attempts` attempts in all. The clock does not
/// move, so only a link tried again at once gets there.
pub async fn tried_again(h: &mut Harness, attempts: usize) {
    let deadline = tokio::time::Instant::now() + DEADLINE;
    while h.links.attempts().len() < attempts {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the link was not tried again"
        );
        h.tick().await;
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Moves the local clock past `STAYED_LIVE`, so the live link counts as one that worked and
/// its end is tried again at once.
pub fn stay_live(local: &Harness) {
    local.advance(domux_server::machine::STAYED_LIVE);
}

/// Ends the live link, once it has stayed live, and keeps it down: ssh says `line` and fails
/// from now on.
pub async fn take_down(local: &mut Harness, machine: &mut Harness, line: &str) {
    stay_live(local);
    local.links.refuse(HOST, &[line]);
    let attempts = local.links.attempts().len();
    // An upgrade ends every link the machine serves.
    machine.upgrade().await;
    tried_again(local, attempts + 1).await;
    wait_for_machine(local, "the link down", |r| {
        r.state == LinkState::Down && r.last_line.as_deref() == Some(line)
    })
    .await;
}
