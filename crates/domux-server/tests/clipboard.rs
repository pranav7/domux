//! A program in a pane writes the clipboard with OSC 52, and the text reaches a client's
//! clipboard (decision 0070).

use domux_core::config::Config;
use domux_server::testing::Harness;
use serde_json::json;

#[tokio::test]
async fn clipboard_write_reaches_the_client_showing_the_pane() {
    let mut h = Harness::start(Config::default(), 40, 10).await;
    let pane = h.focused_pane(h.client.clone());
    h.feed_pane(pane.clone(), b"\x1b]52;c;aGVsbG8=\x07").await;
    h.feed_pane(pane, b"\x1b]52;c;ZnJvbSBzc2g=\x1b\\").await;
    assert_eq!(
        h.clipboard(h.client.clone()).await,
        vec!["hello".to_string(), "from ssh".to_string()]
    );
}

#[tokio::test]
async fn clipboard_read_query_sends_nothing() {
    let mut h = Harness::start(Config::default(), 40, 10).await;
    let pane = h.focused_pane(h.client.clone());
    h.feed_pane(pane.clone(), b"\x1b]52;c;?\x07").await;
    assert!(h.clipboard(h.client.clone()).await.is_empty());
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
        h.clipboard(h.client.clone()).await,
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
        h.clipboard(h.client.clone()).await,
        vec!["hello".to_string()]
    );
    assert!(h.clipboard(other).await.is_empty());
}
