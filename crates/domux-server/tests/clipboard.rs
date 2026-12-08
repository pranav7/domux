//! A program in a pane writes the clipboard with OSC 52, and the text reaches a client's
//! clipboard (decision 0070).

use domux_core::config::Config;
use domux_server::testing::Harness;
use serde_json::json;
use std::time::Duration;

#[tokio::test]
async fn clipboard_write_reaches_the_client_showing_the_pane() {
    let mut h = Harness::start(Config::default(), 40, 10).await;
    let pane = h.focused_pane(h.client.clone());
    h.feed_pane(pane.clone(), b"\x1b]52;c;aGVsbG8=\x07").await;
    h.feed_pane(pane, b"\x1b]52;c;ZnJvbSBzc2g=\x1b\\").await;
    assert_eq!(
        h.pane_clipboard(h.client.clone()).await,
        vec!["hello".to_string(), "from ssh".to_string()]
    );
    assert!(
        h.clipboard(h.client.clone()).await.is_empty(),
        "a pane's write is not a copy mode copy"
    );
}

#[tokio::test]
async fn clipboard_read_query_sends_nothing() {
    let mut h = Harness::start(Config::default(), 40, 10).await;
    let pane = h.focused_pane(h.client.clone());
    h.feed_pane(pane.clone(), b"\x1b]52;c;?\x07").await;
    assert!(h.pane_clipboard(h.client.clone()).await.is_empty());
    assert!(
        h.pane_input(&pane).is_empty(),
        "the program is not answered: {:?}",
        String::from_utf8_lossy(&h.pane_input(&pane))
    );
}

#[tokio::test]
async fn clipboard_write_from_a_hidden_pane_reaches_the_latest_client() {
    let mut h = Harness::start(Config::default(), 40, 10).await;
    let pane = h.focused_pane(h.client.clone());
    h.api("tab.create", json!({})).await.unwrap();
    assert_ne!(h.focused_pane(h.client.clone()), pane);
    h.feed_pane(pane, b"\x1b]52;c;ZWxzZXdoZXJl\x07").await;
    assert_eq!(
        h.pane_clipboard(h.client.clone()).await,
        vec!["elsewhere".to_string()]
    );
}

#[tokio::test]
async fn clipboard_write_skips_a_client_on_another_tab_when_one_shows_the_pane() {
    let mut h = Harness::start(Config::default(), 40, 10).await;
    let pane = h.focused_pane(h.client.clone());
    h.api("tab.create", json!({})).await.unwrap();
    let other = h.attach(40, 10).await;
    h.api("tab.select", json!({"tab": "2", "client": other.as_str()}))
        .await
        .unwrap();
    h.api(
        "tab.select",
        json!({"tab": "1", "client": h.client.as_str()}),
    )
    .await
    .unwrap();
    // The other client has the latest input, so only the pane being shown decides it.
    h.key(other.clone(), "x").await;
    assert_ne!(
        h.current_tab(other.clone()),
        h.current_tab(h.client.clone())
    );
    h.feed_pane(pane, b"\x1b]52;c;aGVsbG8=\x07").await;
    assert_eq!(
        h.pane_clipboard(h.client.clone()).await,
        vec!["hello".to_string()]
    );
    assert!(h.pane_clipboard(other).await.is_empty());
}

/// Two clients on the tab, zoomed on the other pane: neither screen shows the pane that wrote,
/// so only the client with the latest input gets the text.
#[tokio::test]
async fn clipboard_write_from_a_pane_hidden_by_zoom_reaches_only_the_latest_client() {
    let mut h = Harness::start(Config::default(), 40, 10).await;
    let pane = h.focused_pane(h.client.clone());
    let other = h.attach(40, 10).await;
    h.api(
        "pane.split",
        json!({"dir": "right", "client": h.client.as_str()}),
    )
    .await
    .unwrap();
    h.api("pane.zoom", json!({"client": h.client.as_str()}))
        .await
        .unwrap();
    assert_ne!(h.focused_pane(h.client.clone()), pane);
    assert_eq!(
        h.current_tab(other.clone()),
        h.current_tab(h.client.clone())
    );
    h.key(other.clone(), "x").await;
    h.feed_pane(pane, b"\x1b]52;c;aGVsbG8=\x07").await;
    assert_eq!(h.pane_clipboard(other).await, vec!["hello".to_string()]);
    assert!(h.pane_clipboard(h.client.clone()).await.is_empty());
}

/// Two clients on another tab, so neither shows the pane: only the one with the latest input
/// gets the text.
#[tokio::test]
async fn clipboard_write_shown_nowhere_reaches_only_the_latest_of_two_clients() {
    let mut h = Harness::start(Config::default(), 40, 10).await;
    let pane = h.focused_pane(h.client.clone());
    h.api("tab.create", json!({})).await.unwrap();
    let other = h.attach(40, 10).await;
    for client in [h.client.clone(), other.clone()] {
        h.api("tab.select", json!({"tab": "2", "client": client.as_str()}))
            .await
            .unwrap();
    }
    h.key(h.client.clone(), "x").await;
    h.key(other.clone(), "y").await;
    h.feed_pane(pane, b"\x1b]52;c;aGVsbG8=\x07").await;
    assert_eq!(h.pane_clipboard(other).await, vec!["hello".to_string()]);
    assert!(h.pane_clipboard(h.client.clone()).await.is_empty());
}

/// With nobody attached the write is dropped: the server goes on, and a client that attaches
/// afterwards is not handed it.
#[tokio::test]
async fn clipboard_write_with_no_client_attached_is_dropped() {
    let mut h = Harness::start(Config::default(), 40, 10).await;
    let pane = h.focused_pane(h.client.clone());
    h.detach(h.client.clone()).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !h.model().clients.is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the client never left"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    h.feed_pane(pane, b"\x1b]52;c;aGVsbG8=\x07").await;
    let later = h.attach(40, 10).await;
    let f = h.frame(later.clone()).await;
    assert!(f.contains('┌'), "the server still draws:\n{f}");
    assert!(h.pane_clipboard(later).await.is_empty());
}
