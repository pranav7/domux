//! The pane mark: every agent row says where its pane sits in its tab, one cell after the
//! corner, then a blank, then the name (decision record 0076).
//!
//! `■` is the whole tab, `◧` and `◨` the two halves of a tab split side by side, `⬒` and `⬓`
//! the two halves of a tab split one above the other, and `◫` every pane of a tab with three or
//! more. The mark is drawn in `dim_text`, and in `accent` on the other agent of the tab whose
//! focused pane holds an agent.

use domux_core::config::Config;
use domux_core::ids::PaneId;
use domux_core::model::agent::AgentKind;
use domux_core::theme::{Role, Theme};
use domux_server::render::theme::color;
use domux_server::testing::{row, Harness};
use domux_term::{Emulator, EmulatorConfig, GhosttyEmulator, Grid, Rgb, Size};
use ratatui::style::Color;
use serde_json::json;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(2);

const MARKS: [&str; 6] = ["■", "◧", "◨", "⬒", "⬓", "◫"];

/// The frame's screen rows, without its size and cursor lines.
fn screen_rows(f: &str) -> Vec<&str> {
    f.lines().filter(|l| l.starts_with('|')).collect()
}

/// The screen row holding `needle`, or a panic naming the frame.
fn row_with(f: &str, needle: &str) -> usize {
    screen_rows(f)
        .iter()
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no row holds {needle:?}:\n{f}"))
}

/// A hook that starts a session of its own, so each pane gets a record of its own.
fn starts(session: &str) -> String {
    format!(r#"{{"hook_event_name":"SessionStart","session_id":"{session}"}}"#)
}

/// A claude in `pane`, with a session id of its own.
async fn claude_in(h: &mut Harness, pane: PaneId, session: &str) {
    h.report(pane, AgentKind::Claude, &starts(session)).await;
}

/// A codex in `pane`, with a session id of its own.
async fn codex_in(h: &mut Harness, pane: PaneId, session: &str) {
    h.report(pane, AgentKind::Codex, &starts(session)).await;
}

/// The sidebar open with the Navigator, once `needle` is on the screen.
async fn navigator_showing(h: &mut Harness, needle: &str) -> String {
    h.api("sidebar.show", json!({})).await.unwrap();
    let needle = needle.to_string();
    h.wait_for(h.client.clone(), move |f| f.contains(&needle), WAIT)
        .await
}

/// A claude in the left pane and a codex in the right pane of one tab split side by side. The
/// split leaves the focus on the right pane, the codex.
async fn side_by_side(h: &mut Harness) -> (PaneId, PaneId) {
    let left = h.focused_pane(h.client.clone());
    h.api("pane.split", json!({"dir": "right"})).await.unwrap();
    let right = h.focused_pane(h.client.clone());
    claude_in(h, left.clone(), "s1").await;
    codex_in(h, right.clone(), "s2").await;
    (left, right)
}

/// The foreground of `mark` on the screen row `y`, or a panic naming the frame.
fn mark_color(h: &Harness, f: &str, y: usize, mark: &str) -> Color {
    let buf = h.buffer(&h.client);
    let y = y as u16;
    let x = (0..buf.area.width)
        .find(|x| buf[(*x, y)].symbol() == mark)
        .unwrap_or_else(|| panic!("no {mark} on row {y}:\n{f}"));
    buf[(x, y)].fg
}

fn role(r: Role) -> Color {
    color(Theme::domux(), r)
}

#[tokio::test]
async fn pane_mark_is_a_whole_square_for_an_agent_alone_in_its_tab() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let pane = h.focused_pane(h.client.clone());
    claude_in(&mut h, pane, "s1").await;
    let f = navigator_showing(&mut h, "└ ■ claude").await;
    let line = row(&f, row_with(&f, "└ ■ claude"));
    assert!(
        line.starts_with("|│   └ ■ claude"),
        "the corner, the mark one cell after it, a blank, then the name: {line:?}"
    );
}

#[tokio::test]
async fn pane_mark_is_the_left_and_right_half_for_two_agents_side_by_side() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    side_by_side(&mut h).await;
    let f = navigator_showing(&mut h, "└ ◨ codex").await;
    assert!(f.contains("└ ◧ claude"), "{f}");
    assert!(f.contains("└ ◨ codex"), "{f}");
}

#[tokio::test]
async fn pane_mark_is_the_top_and_bottom_half_for_two_agents_one_above_the_other() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let top = h.focused_pane(h.client.clone());
    h.api("pane.split", json!({"dir": "down"})).await.unwrap();
    let bottom = h.focused_pane(h.client.clone());
    claude_in(&mut h, top, "s1").await;
    codex_in(&mut h, bottom, "s2").await;
    let f = navigator_showing(&mut h, "└ ⬓ codex").await;
    assert!(f.contains("└ ⬒ claude"), "{f}");
    assert!(f.contains("└ ⬓ codex"), "{f}");
}

#[tokio::test]
async fn pane_mark_is_the_same_for_every_agent_in_a_tab_of_three_panes() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    side_by_side(&mut h).await;
    h.api("pane.split", json!({"dir": "down"})).await.unwrap();
    let third = h.focused_pane(h.client.clone());
    claude_in(&mut h, third, "s3").await;
    let f = navigator_showing(&mut h, "└ ◫ codex").await;
    assert_eq!(
        screen_rows(&f)
            .iter()
            .filter(|l| l.contains("└ ◫ claude"))
            .count(),
        2,
        "both claudes:\n{f}"
    );
    assert!(f.contains("└ ◫ codex"), "{f}");
    assert!(!f.contains('◧'), "no half is drawn in a tab of three:\n{f}");
}

#[tokio::test]
async fn pane_mark_keeps_its_place_while_the_pane_is_zoomed() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    side_by_side(&mut h).await;
    h.api("pane.zoom", json!({})).await.unwrap();
    let f = navigator_showing(&mut h, "└ ◨ codex").await;
    assert!(
        f.contains("└ ◨ codex") && f.contains("└ ◧ claude"),
        "the mark says the layout, not the zoom:\n{f}"
    );
}

#[tokio::test]
async fn pane_mark_sits_before_the_name_in_the_switcher_and_the_agents_overlay() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let pane = h.focused_pane(h.client.clone());
    claude_in(&mut h, pane, "s1").await;

    h.api("switcher.open", json!({})).await.unwrap();
    let f = h
        .wait_for(h.client.clone(), |f| f.contains("┌ Navigator ──"), WAIT)
        .await;
    assert!(f.contains("└ ■ claude"), "the switcher's row:\n{f}");
    h.key(h.client.clone(), "Esc").await;

    h.api("agents.open", json!({})).await.unwrap();
    let f = h
        .wait_for(h.client.clone(), |f| f.contains("┌ Agents"), WAIT)
        .await;
    let line = row(&f, row_with(&f, "■ claude"));
    assert!(
        !line.contains('└'),
        "the agents overlay has no corner, so the mark leads the row: {line:?}"
    );
}

#[tokio::test]
async fn pane_mark_is_dim_text_when_the_focused_pane_holds_no_agent() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    side_by_side(&mut h).await;
    // A new tab, whose one pane holds no agent: neither row is the partner of the focus.
    h.api("tab.create", json!({})).await.unwrap();
    let f = navigator_showing(&mut h, "└ ◨ codex").await;
    let claude = row_with(&f, "└ ◧ claude");
    let codex = row_with(&f, "└ ◨ codex");
    assert_eq!(mark_color(&h, &f, claude, "◧"), role(Role::DimText), "{f}");
    assert_eq!(mark_color(&h, &f, codex, "◨"), role(Role::DimText), "{f}");
}

#[tokio::test]
async fn pane_mark_is_accent_on_the_other_agent_in_the_focused_pane_s_tab() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let (left, _right) = side_by_side(&mut h).await;
    let f = navigator_showing(&mut h, "└ ◨ codex").await;
    let claude = row_with(&f, "└ ◧ claude");
    let codex = row_with(&f, "└ ◨ codex");
    assert_eq!(
        mark_color(&h, &f, claude, "◧"),
        role(Role::Accent),
        "the codex pane is focused, so the claude beside it is its partner:\n{f}"
    );
    assert_eq!(
        mark_color(&h, &f, codex, "◨"),
        role(Role::DimText),
        "the focused agent's own mark stays dim:\n{f}"
    );

    h.api("pane.focus", json!({"pane": left.to_string()}))
        .await
        .unwrap();
    let f = h.frame(h.client.clone()).await;
    let claude = row_with(&f, "└ ◧ claude");
    let codex = row_with(&f, "└ ◨ codex");
    assert_eq!(
        mark_color(&h, &f, codex, "◨"),
        role(Role::Accent),
        "the accent follows the focus to the other half:\n{f}"
    );
    assert_eq!(mark_color(&h, &f, claude, "◧"), role(Role::DimText), "{f}");
}

/// Every mark is one cell in the emulator that draws the screen, read after the mark rather
/// than from a width table: a mark two cells wide would push the name out of its column
/// (decision record 0076).
#[test]
fn pane_mark_takes_one_cell_in_the_emulator() {
    for mark in MARKS {
        let mut e = GhosttyEmulator::new(EmulatorConfig {
            size: Size { cols: 10, rows: 2 },
            scrollback_lines: 0,
            default_fg: Rgb {
                r: 0xcd,
                g: 0xd6,
                b: 0xf4,
            },
            default_bg: Rgb {
                r: 0x1e,
                g: 0x1e,
                b: 0x2e,
            },
        })
        .expect("ghostty emulator");
        e.feed(format!("{mark}x").as_bytes());
        let mut g = Grid::new(e.size());
        e.snapshot_grid(&mut g);
        assert_eq!(g.cell(0, 0).text, mark);
        assert_eq!(g.cell(0, 0).width, 1, "{mark} is one cell");
        assert_eq!(
            g.cell(0, 1).text,
            "x",
            "the cell after {mark} is the next one"
        );
    }
}
