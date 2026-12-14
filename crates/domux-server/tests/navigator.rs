//! The Navigator: one box holding projects, their workspaces, and the agents running in each
//! (decision record 0030; artboard 9 is the specification for every row grammar here).
//!
//! `[navigator] enabled` is on by default, so these tests take the default config. The two
//! boxes it replaces are tested in `agents_sidebar.rs` and `agents_overlay.rs`, which turn it
//! off, and both files go when it does.

mod support;

use domux_core::config::{Config, DIM_UNFOCUSED};
use domux_core::ids::{ClientId, PaneId};
use domux_core::model::agent::AgentKind;
use domux_core::model::{Focus, Overlay, RegionKind, RowTarget};
use domux_core::proto::Capabilities;
use domux_core::theme::{mix, Desktop, Role, Theme};
use domux_server::render::theme::color;
use domux_server::testing::{row, Harness, HarnessOptions, RISTRETTO};
use domux_term::{MouseAction, Rgb};
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use serde_json::json;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(2);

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

const WORKS: &str = r#"{"hook_event_name":"UserPromptSubmit","session_id":"s1"}"#;
const WAITS: &str =
    r#"{"hook_event_name":"Notification","session_id":"s1","message":"needs permission"}"#;
const STOPS: &str = r#"{"hook_event_name":"Stop","session_id":"s1"}"#;
const ENDS: &str = r#"{"hook_event_name":"SessionEnd","session_id":"s1"}"#;

/// The sidebar with the Navigator open and one claude working in the client's own pane.
async fn one_agent(h: &mut Harness) -> PaneId {
    let pane = h.focused_pane(h.client.clone());
    h.report(pane.clone(), AgentKind::Claude, WORKS).await;
    h.api("sidebar.show", json!({})).await.unwrap();
    h.wait_for(h.client.clone(), |f| f.contains("Navigator"), WAIT)
        .await;
    pane
}

/// The box's title says what it holds, and it is the same title on both surfaces.
#[tokio::test]
async fn one_box_called_navigator_takes_the_column_and_the_switcher() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    one_agent(&mut h).await;
    let f = h.frame(h.client.clone()).await;
    assert!(f.contains("┌ Navigator"), "{f}");
    assert!(
        !f.contains("┌ Agents"),
        "the Agents box is gone, so the one box takes the column:\n{f}"
    );
    // The hint row is the box's own footer now, so its border reaches the column's last row,
    // aligned with the workpanel's own bottom border.
    let bottom = row_with(&f, "└─────");
    assert_eq!(
        bottom, 23,
        "the box's border reaches the last row of a 24-row screen:\n{f}"
    );
    let hint = row_with(&f, "leader b hide");
    assert_eq!(
        hint, 22,
        "the hint row is the row just inside that border:\n{f}"
    );

    h.api("switcher.open", json!({})).await.unwrap();
    let f = h
        .wait_for(h.client.clone(), |f| f.contains("┌ Navigator ──"), WAIT)
        .await;
    assert!(f.contains("┌ Navigator"), "{f}");
}

/// The row grammar of artboard 9, frame 9.2: four cells of lead, the arrow, the label, then
/// the activity. Its project and workspace are the rows above it and are never repeated.
#[tokio::test]
async fn an_agent_is_a_row_under_the_workspace_it_runs_in() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    one_agent(&mut h).await;
    let f = h.frame(h.client.clone()).await;
    let main = row_with(&f, "  main");
    let agent = row_with(&f, "└ ■ claude");
    assert_eq!(agent, main + 1, "directly under its workspace:\n{f}");
    let line = row(&f, agent);
    assert!(
        line.starts_with("|│   └ ■ claude "),
        "two cells of workspace indent, then the arrow, the pane mark, then the label: {line:?}"
    );
    assert!(
        !line.contains("proj"),
        "the project is the header above, not on the row: {line:?}"
    );
}

/// The dot is drawn only while an agent is waiting, and it sits where the working word sits.
#[tokio::test]
async fn only_a_waiting_row_draws_a_dot_and_it_follows_the_name() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let pane = one_agent(&mut h).await;
    let f = h.frame(h.client.clone()).await;
    assert!(
        !row(&f, row_with(&f, "└ ■ claude")).contains('◉'),
        "a working row says so with its glyph and its word:\n{f}"
    );

    h.report(pane.clone(), AgentKind::Claude, WAITS).await;
    let f = h
        .wait_for(h.client.clone(), |f| f.contains("claude ◉"), WAIT)
        .await;
    let line = row(&f, row_with(&f, "└ ■ claude"));
    assert!(
        line.contains("└ ■ claude ◉"),
        "the dot is one cell after the label, in the working word's slot: {line:?}"
    );

    h.report(pane, AgentKind::Claude, STOPS).await;
    let f = h
        .wait_for(h.client.clone(), |f| !f.contains("claude ◉"), WAIT)
        .await;
    assert!(
        f.contains("└ ■ claude"),
        "an idle row is still there and says nothing:\n{f}"
    );
}

/// The colour of the dot on the row holding `└ ■ claude`, or a panic naming the frame.
fn dot_color(h: &Harness, f: &str) -> Color {
    let buf = h.buffer(&h.client);
    let y = row_with(f, "└ ■ claude") as u16;
    let x = (0..buf.area.width)
        .find(|x| buf[(*x, y)].symbol() == "◉")
        .unwrap_or_else(|| panic!("no dot on the agent row:\n{f}"));
    buf[(x, y)].fg
}

/// An agent that stopped for you keeps its dot until it is answered, but the dot is red only
/// until you have looked: opening its pane turns it grey, and a new call turns it red again
/// (decision record 0052). The row never falls silent while the agent is blocked.
#[tokio::test]
async fn opening_the_agents_pane_turns_its_dot_grey_and_a_new_call_turns_it_red() {
    const RED: Color = Color::Rgb(0xf3, 0x8b, 0xa8);
    const GREY: Color = Color::Rgb(0x6c, 0x70, 0x86);
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let pane = one_agent(&mut h).await;

    h.report(pane.clone(), AgentKind::Claude, WAITS).await;
    let f = h
        .wait_for(h.client.clone(), |f| f.contains("claude ◉"), WAIT)
        .await;
    assert_eq!(dot_color(&h, &f), RED, "it has asked for you:\n{f}");

    h.api("pane.focus", json!({"pane": pane.to_string()}))
        .await
        .unwrap();
    h.wait_for_agent(|a| !a.unseen, WAIT).await;
    let f = h.frame(h.client.clone()).await;
    assert!(
        f.contains("claude ◉"),
        "the dot stands, because the agent is still stopped:\n{f}"
    );
    assert_eq!(dot_color(&h, &f), GREY, "you have looked at it:\n{f}");

    h.report(pane, AgentKind::Claude, WAITS).await;
    h.wait_for_agent(|a| a.unseen, WAIT).await;
    let f = h.frame(h.client.clone()).await;
    assert_eq!(dot_color(&h, &f), RED, "it has asked again:\n{f}");
}

/// A session that ends takes its row with it, and the workspace above it closes up.
#[tokio::test]
async fn a_session_that_ends_takes_its_row_out_of_the_list() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let pane = one_agent(&mut h).await;
    h.report(pane, AgentKind::Claude, ENDS).await;
    let f = h
        .wait_for(h.client.clone(), |f| !f.contains("└ ■ claude"), WAIT)
        .await;
    assert!(f.contains("  main"), "the workspace stays:\n{f}");
    assert!(h.agents().await.is_empty(), "and the record is gone");
}

/// One cursor walks both kinds of row, and Enter acts on whichever kind is under it.
#[tokio::test]
async fn the_cursor_walks_workspaces_and_agents_and_enter_acts_on_either() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let pane = one_agent(&mut h).await;
    h.key(h.client.clone(), "C-h").await;
    h.frame(h.client.clone()).await;
    let cursor = |h: &Harness| {
        h.model()
            .client(&h.client)
            .unwrap()
            .navigator_cursor
            .clone()
    };
    assert!(
        matches!(cursor(&h), Some(RowTarget::Workspace(_))),
        "it starts on the workspace this client is in"
    );

    h.key(h.client.clone(), "j").await;
    h.frame(h.client.clone()).await;
    let on_the_agent = cursor(&h);
    assert!(
        matches!(on_the_agent, Some(RowTarget::Agent(_))),
        "one step down is the agent row under it, got {on_the_agent:?}"
    );

    // Enter on it focuses the pane that agent runs in, which is what the issue asked for.
    h.key(h.client.clone(), "Enter").await;
    h.frame(h.client.clone()).await;
    assert_eq!(h.focused_pane(h.client.clone()), pane);
    assert!(
        matches!(h.model().client(&h.client).unwrap().focus, Focus::Pane(_)),
        "and the keys go back to the pane"
    );
}

/// A click on an agent row opens that agent's pane, which is what Enter on the row does
/// (MUX-31). The click comes from another tab, so landing on the agent's pane is the click's
/// doing and not where the client already was.
#[tokio::test]
async fn a_click_on_an_agent_row_opens_the_agents_pane() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let pane = one_agent(&mut h).await;
    h.api("tab.create", json!({})).await.unwrap();
    let f = h.frame(h.client.clone()).await;
    assert_ne!(
        h.focused_pane(h.client.clone()),
        pane,
        "the new tab has its own pane"
    );

    let at = row_with(&f, "└ ■ claude") as u16;
    h.mouse(h.client.clone(), MouseAction::Press, 5, at, 1)
        .await;
    h.mouse(h.client.clone(), MouseAction::Release, 5, at, 1)
        .await;
    h.frame(h.client.clone()).await;
    assert_eq!(
        h.focused_pane(h.client.clone()),
        pane,
        "the click opened the pane the agent runs in"
    );
    assert!(
        matches!(h.model().client(&h.client).unwrap().focus, Focus::Pane(_)),
        "and the keys are in that pane"
    );
}

/// The row ends in the number the Navigator gives its agent, in the faint colour of its corner,
/// and `D-1` opens that agent from another tab (decision records 0064 and 0065).
#[tokio::test]
async fn the_navigator_numbers_an_agent_and_that_number_opens_it() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let pane = one_agent(&mut h).await;
    let f = h.frame(h.client.clone()).await;
    let at = row_with(&f, "└ ■ claude");
    let line: Vec<char> = row(&f, at).chars().collect();
    // `|`, then the border, the pad and 34 cells of row: the number is the row's last cell.
    assert_eq!(
        line[1 + 35],
        '1',
        "the number ends the row: {:?}",
        row(&f, at)
    );
    assert_eq!(line[1 + 34], ' ', "after a blank: {:?}", row(&f, at));
    let buf = h.buffer(&h.client);
    assert_eq!(
        buf[(35, at as u16)].fg,
        buf[(4, at as u16)].fg,
        "in the corner's colour:\n{f}"
    );

    h.api("tab.create", json!({})).await.unwrap();
    h.frame(h.client.clone()).await;
    assert_ne!(h.focused_pane(h.client.clone()), pane, "a new tab");
    h.key(h.client.clone(), "D-1").await;
    h.frame(h.client.clone()).await;
    assert_eq!(
        h.focused_pane(h.client.clone()),
        pane,
        "the key opened the pane the agent runs in"
    );

    // A number no agent has is refused, and the keys stay where they were.
    h.key(h.client.clone(), "D-2").await;
    h.frame(h.client.clone()).await;
    assert_eq!(h.focused_pane(h.client.clone()), pane);
}

/// `D-1`, cmd and 1 on macOS, opens the agent the Navigator numbers 1 (decision record 0065).
#[tokio::test]
async fn super_and_a_number_opens_the_agent_the_navigator_numbers_so() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let pane = one_agent(&mut h).await;
    h.api("tab.create", json!({})).await.unwrap();
    h.frame(h.client.clone()).await;
    assert_ne!(h.focused_pane(h.client.clone()), pane, "a new tab");
    h.key(h.client.clone(), "D-1").await;
    h.frame(h.client.clone()).await;
    assert_eq!(
        h.focused_pane(h.client.clone()),
        pane,
        "the chord opened the pane the agent runs in"
    );
}

/// At a client that can tell, the number is written only while the super key is down, and its
/// cells stay while the key is up, so nothing else in the row moves. A client that never said
/// is the test above, which reads the number with no key held (decision record 0065).
#[tokio::test]
async fn agent_numbers_show_only_while_the_super_key_is_held() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let pane = one_agent(&mut h).await;
    // Idle, so the glyph holds still and the frames differ by the number alone.
    h.report(pane, AgentKind::Claude, STOPS).await;
    h.super_held(h.client.clone(), false).await;
    let f = h.frame(h.client.clone()).await;
    let at = row_with(&f, "└ ■ claude");
    let up: Vec<char> = row(&f, at).chars().collect();
    assert_eq!(up[1 + 35], ' ', "no number while the key is up:\n{f}");

    h.super_held(h.client.clone(), true).await;
    let f = h.frame(h.client.clone()).await;
    let mut down: Vec<char> = row(&f, at).chars().collect();
    assert_eq!(down[1 + 35], '1', "the number while it is down:\n{f}");
    down[1 + 35] = ' ';
    assert_eq!(down, up, "and nothing else in the row moved");

    h.super_held(h.client.clone(), false).await;
    let f = h.frame(h.client.clone()).await;
    let again: Vec<char> = row(&f, at).chars().collect();
    assert_eq!(again, up, "gone again when the key comes up:\n{f}");
}

/// A client whose Ghostty keeps cmd and a number says so at attach, and the hint stands until the
/// reader's next key, the way a clipboard failure does (decision record 0066).
#[tokio::test]
async fn a_notice_from_the_client_stands_in_the_hint_row_until_the_next_key() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    h.notice(h.client.clone(), "Ghostty keeps cmd+1-9").await;
    let f = h.frame(h.client.clone()).await;
    assert!(
        f.contains("Ghostty keeps cmd+1-9"),
        "the notice is shown:\n{f}"
    );
    h.type_text(h.client.clone(), "x").await;
    let f = h.frame(h.client.clone()).await;
    assert!(
        !f.contains("Ghostty keeps cmd+1-9"),
        "and the next key clears it:\n{f}"
    );
}

/// A click lands on the row the Navigator draws there after the Navigator has scrolled
/// (MUX-58). The cursor walks to the bottom of a list taller than the box and back up, which
/// leaves the box scrolled; the click on the row showing `workspace-1` has to switch to that
/// workspace and not to whichever row would be there unscrolled.
#[tokio::test]
async fn a_click_in_a_scrolled_navigator_lands_on_the_row_drawn_there() {
    let mut h = Harness::start(Config::default(), 120, 12).await;
    let (_root, w1, w2) = h.git_project_with_two_slots().await;
    // An agent under each workspace makes the list taller than the box.
    let here = h.focused_pane(h.client.clone());
    let p1 = h.first_pane_of(w1.as_str()).await;
    let p2 = h.first_pane_of(w2.as_str()).await;
    for (n, pane) in [here, p1, p2].into_iter().enumerate() {
        let works = format!(r#"{{"hook_event_name":"UserPromptSubmit","session_id":"s{n}"}}"#);
        h.report(pane, AgentKind::Claude, &works).await;
    }
    h.api("sidebar.show", json!({})).await.unwrap();
    h.wait_for(h.client.clone(), |f| f.contains("Navigator"), WAIT)
        .await;
    h.key(h.client.clone(), "C-h").await;
    for _ in 0..8 {
        h.key(h.client.clone(), "j").await;
    }
    for _ in 0..2 {
        h.key(h.client.clone(), "k").await;
    }
    let f = h.frame(h.client.clone()).await;
    assert!(
        h.model().client(&h.client).unwrap().navigator_scroll > 0,
        "the walk left the box scrolled:\n{f}"
    );
    assert_ne!(h.model().client(&h.client).unwrap().workspace, w1);

    let at = row_with(&f, "workspace-1") as u16;
    h.mouse(h.client.clone(), MouseAction::Press, 5, at, 1)
        .await;
    h.mouse(h.client.clone(), MouseAction::Release, 5, at, 1)
        .await;
    h.frame(h.client.clone()).await;
    assert_eq!(
        h.model().client(&h.client).unwrap().workspace,
        w1,
        "the click switched to the workspace drawn on that row:\n{f}"
    );
}

/// `leader a` opens the agents overlay with the Navigator on: the agents alone, grouped under
/// a header per project, over the one list rather than in place of it (decision record 0033).
#[tokio::test]
async fn leader_a_opens_the_agents_overlay_over_the_navigator() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    one_agent(&mut h).await;
    h.api("agents.open", json!({})).await.expect("it opens");
    let f = h
        .wait_for(h.client.clone(), |f| f.contains("┌ Agents"), WAIT)
        .await;
    // The overlay's grouping: the project is a header over the group, where the Navigator
    // makes it one of the rows above the agent.
    let header = row_with(&f, "PROJ");
    let agent = row_with(&f, "claude");
    assert!(header < agent, "the project heads the group:\n{f}");
    let view = h.model().client(&h.client).unwrap().clone();
    assert_eq!(view.overlay, Some(Overlay::Agents));
    assert_eq!(view.focus, Focus::Region(RegionKind::AgentsOverlay));
}

/// The switcher has the width for what the sidebar drops: the tab, and the recap.
#[tokio::test]
async fn the_switcher_adds_the_tab_and_the_recap_the_sidebar_has_no_room_for() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("s.jsonl");
    std::fs::write(
        &transcript,
        "{\"type\":\"system\",\"subtype\":\"away_summary\",\"timestamp\":\"2026-09-04T10:21:00.000Z\",\"content\":\"Replaced three session checks with one guard.\"}\n",
    )
    .unwrap();
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let pane = h.focused_pane(h.client.clone());
    let payload = format!(
        r#"{{"hook_event_name":"Stop","session_id":"s1","transcript_path":"{}"}}"#,
        transcript.to_str().unwrap()
    );
    h.report(pane, AgentKind::Claude, &payload).await;
    h.api("switcher.open", json!({})).await.unwrap();
    // The recap reaches the record on the core's tick rather than on the hook above (decision
    // record 0034), so the row arrives before the line under it does.
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("Replaced three session checks"),
            Duration::from_secs(5),
        )
        .await;
    assert!(
        f.contains("└ ■ claude"),
        "the recap is a line of the agent's own row:\n{f}"
    );
}

const DEVBOX: &str = "devbox";

/// The header of the machine's project, as the Navigator draws it under the machine's row, in the
/// column where the header of a project of this machine starts (decision 0073).
const MACHINE_HEADER: &str = "AUDREY-APP ─";

/// The machine's row: the chip with the globe and the host, a blank, then the dashed rule
/// (decision 0073).
const MACHINE_ROW: &str = "\u{f0ac} devbox  ╌";

const MACHINE_STARTS: &str = r#"{"hook_event_name":"SessionStart","session_id":"r1"}"#;

/// A harness as the machine, whose one project is `audrey-app`, and a local harness at 120 columns linked
/// to it as `devbox`, with the copy in the local model (decision 0069). The directory holds the
/// machine's project, so it lives as long as the test.
async fn linked_to_devbox() -> (Harness, Harness, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut opts = HarnessOptions::new(Config::default(), 80, 24);
    opts.project_root = Some(dir.path().join("audrey-app"));
    let machine = Harness::start_with(opts).await;
    let mut local = Harness::start(Config::default(), 120, 24).await;
    local.link_to(&machine, DEVBOX).await;
    (local, machine, dir)
}

/// A client on a terminal that answered its colours, so dimming mixes them rather than drawing
/// them faint, with the sidebar shown.
async fn client_with_colours(h: &mut Harness) -> ClientId {
    let client = h
        .attach_with(
            120,
            24,
            Capabilities {
                truecolor: true,
                colors: RISTRETTO,
                ..Capabilities::default()
            },
            Desktop::Unknown,
        )
        .await;
    h.api("sidebar.show", json!({"client": client.as_str()}))
        .await
        .unwrap();
    client
}

/// The column of the first cell of `needle` on screen row `y` of `buf`.
fn col_in(buf: &Buffer, y: usize, needle: &str) -> u16 {
    let line: String = (0..buf.area.width)
        .map(|x| buf[(x, y as u16)].symbol().to_string())
        .collect();
    let at = line
        .find(needle)
        .unwrap_or_else(|| panic!("no {needle:?} on row {y}: {line:?}"));
    line[..at].chars().count() as u16
}

/// The foreground of the first cell of `needle` on screen row `y`, as a colour value.
fn fg_of(buf: &Buffer, y: usize, needle: &str) -> Rgb {
    match buf[(col_in(buf, y, needle), y as u16)].fg {
        Color::Rgb(r, g, b) => Rgb { r, g, b },
        other => panic!("{needle:?} on row {y} has no colour value: {other:?}"),
    }
}

/// The background of the first cell of `needle` on screen row `y`, as a colour value.
fn bg_of(buf: &Buffer, y: usize, needle: &str) -> Rgb {
    match buf[(col_in(buf, y, needle), y as u16)].bg {
        Color::Rgb(r, g, b) => Rgb { r, g, b },
        other => panic!("{needle:?} on row {y} has no background colour value: {other:?}"),
    }
}

/// The machine's state as `machine.list` gives it, once it is `state`.
async fn wait_for_link(h: &mut Harness, state: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let list = h.api("machine.list", json!({})).await.unwrap();
        if list[0]["state"] == state {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the link never went {state}: {list}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// A machine's projects come after this machine's, under the machine's row: a chip in
/// `machine_background` that holds the globe in `dim_text` and the host in `soft_text`, not bold,
/// then a dashed rule in `Border` to the box's edge. The globe stands where a project header's name
/// does, and so does the header of the machine's project, so everything is left aligned. A blank
/// row parts the projects from the machine's row. The header drops the globe and the host, which
/// the row says once (decision 0073).
#[tokio::test]
async fn a_machine_project_draws_in_under_its_machine_row_after_this_machine_s_projects() {
    let (mut local, _machine, _dir) = linked_to_devbox().await;
    local.api("sidebar.show", json!({})).await.unwrap();
    let f = local
        .wait_for(local.client.clone(), |f| f.contains(MACHINE_HEADER), WAIT)
        .await;

    let here = row_with(&f, "PROJ ─");
    let machine = row_with(&f, MACHINE_ROW);
    let header = row_with(&f, MACHINE_HEADER);
    let blank = |y: usize| {
        row(&f, y)
            .trim_matches(|c| c == '|' || c == '│' || c == ' ')
            .is_empty()
    };
    assert!(here < machine, "this machine's projects come first:\n{f}");
    assert_eq!(
        header,
        machine + 2,
        "a blank row parts the header from the machine's row:\n{f}"
    );
    assert!(blank(machine + 1), "{f}");
    assert!(
        blank(machine - 1),
        "one blank before the machine's row:\n{f}"
    );
    assert!(
        !row(&f, header).contains('\u{f0ac}') && !row(&f, header).contains(DEVBOX),
        "the header under the machine's row takes no mark:\n{f}"
    );
    assert!(
        !row(&f, here).contains('\u{f0ac}'),
        "a project of this machine takes no mark:\n{f}"
    );
    assert_eq!(
        row_with(&f, "  main"),
        here + 1,
        "this machine's workspace sits under its own header:\n{f}"
    );
    assert!(
        row(&f, header + 1).contains("  main"),
        "the machine's workspace sits under its header:\n{f}"
    );

    let buf = local.buffer(&local.client);
    let y = machine as u16;
    let theme = Theme::domux();
    let globe = col_in(&buf, machine, "\u{f0ac}");
    let host = col_in(&buf, machine, "devbox");
    assert_eq!(
        globe,
        col_in(&buf, here, "PROJ"),
        "the globe stands where a project header's name does:\n{f}"
    );
    assert_eq!(host, globe + 2, "{f}");
    assert_eq!(
        globe,
        col_in(&buf, header, "AUDREY-APP"),
        "the machine's project name starts where this machine's do:\n{f}"
    );
    assert_eq!(
        col_in(&buf, header + 1, "main"),
        col_in(&buf, here + 1, "main"),
        "the machine's workspace is as far in as this machine's:\n{f}"
    );
    let chip = color(theme, Role::MachineBackground);
    for x in globe - 1..=host + 6 {
        assert_eq!(buf[(x, y)].bg, chip, "column {x} of the chip:\n{f}");
    }
    assert_ne!(
        buf[(host + 7, y)].bg,
        chip,
        "a blank parts the chip from the rule:\n{f}"
    );
    assert_eq!(buf[(host + 8, y)].symbol(), "╌", "{f}");
    assert_eq!(buf[(host + 8, y)].fg, color(theme, Role::Border), "{f}");
    assert_eq!(buf[(globe, y)].fg, color(theme, Role::DimText), "{f}");
    for x in globe..=host + 6 {
        assert!(
            !buf[(x, y)].modifier.contains(Modifier::BOLD),
            "column {x} of the machine's row is bold:\n{f}"
        );
    }
    for x in host..host + "devbox".len() as u16 {
        assert_eq!(
            buf[(x, y)].fg,
            color(theme, Role::SoftText),
            "column {x}:\n{f}"
        );
    }
}

/// A machine that holds no project still has its row, and the line under it, after a blank row,
/// says how to add one, in the cell where a project's header would start. The line takes no cursor,
/// and a click on it or on the machine's row changes nothing.
#[tokio::test]
async fn a_machine_with_no_projects_draws_its_machine_row_and_how_to_add_one() {
    let mut opts = HarnessOptions::new(Config::default(), 80, 24);
    opts.seed = false;
    let machine = Harness::start_with(opts).await;
    let mut local = Harness::start(Config::default(), 120, 24).await;
    local.link_to(&machine, DEVBOX).await;
    local.api("sidebar.show", json!({})).await.unwrap();
    let f = local
        .wait_for(local.client.clone(), |f| f.contains(MACHINE_ROW), WAIT)
        .await;

    let machine_row = row_with(&f, MACHINE_ROW);
    let add = row_with(&f, "domux project add devbox:");
    assert_eq!(
        add,
        machine_row + 2,
        "a blank row parts the line from the machine's row:\n{f}"
    );
    assert!(
        row(&f, add).contains("domux project add devbox:<path>"),
        "{f}"
    );
    let buf = local.buffer(&local.client);
    let x = col_in(&buf, add, "domux");
    assert_eq!(
        x,
        col_in(&buf, machine_row, "\u{f0ac}"),
        "the line starts where a project's header would:\n{f}"
    );
    assert_eq!(
        buf[(x, add as u16)].fg,
        color(Theme::domux(), Role::FaintText),
        "the line is in the colour of the box's own empty state:\n{f}"
    );

    let before = local.model().client(&local.client).unwrap().clone();
    for y in [machine_row, machine_row + 1, add] {
        local
            .mouse(local.client.clone(), MouseAction::Press, 5, y as u16, 1)
            .await;
        local
            .mouse(local.client.clone(), MouseAction::Release, 5, y as u16, 1)
            .await;
    }
    local.frame(local.client.clone()).await;
    let after = local.model().client(&local.client).unwrap().clone();
    assert_eq!(after.workspace, before.workspace, "{f}");
    assert_eq!(after.focus, before.focus, "{f}");
}

/// Two machines each take a section, in order of host whatever order they were added in.
#[tokio::test]
async fn two_machines_draw_their_sections_in_order_of_host() {
    let zbox = Harness::start(Config::default(), 80, 24).await;
    let abox = Harness::start(Config::default(), 80, 24).await;
    let mut local = Harness::start(Config::default(), 120, 24).await;
    local.link_to(&zbox, "zbox").await;
    local.link_to(&abox, "abox").await;
    local.api("sidebar.show", json!({})).await.unwrap();
    let f = local
        .wait_for(
            local.client.clone(),
            |f| f.contains("\u{f0ac} abox  ╌") && f.contains("\u{f0ac} zbox  ╌"),
            WAIT,
        )
        .await;

    let a = row_with(&f, "\u{f0ac} abox  ╌");
    let z = row_with(&f, "\u{f0ac} zbox  ╌");
    let here = row_with(&f, "PROJ ─");
    assert!(here < a && a < z, "{f}");
    assert!(row(&f, a + 2).contains("PROJ ─"), "{f}");
    assert!(row(&f, z + 2).contains("PROJ ─"), "{f}");
}

/// The switcher draws the same rows, so it draws the machine's row too, and its filter keeps the
/// row while a row under it is kept and drops it when none is.
#[tokio::test]
async fn the_switcher_draws_the_machine_row_and_its_filter_keeps_it_with_its_rows() {
    let (mut local, _machine, _dir) = linked_to_devbox().await;
    local.api("switcher.open", json!({})).await.unwrap();
    let f = local
        .wait_for(local.client.clone(), |f| f.contains(MACHINE_HEADER), WAIT)
        .await;
    assert_eq!(
        row_with(&f, MACHINE_HEADER),
        row_with(&f, MACHINE_ROW) + 2,
        "{f}"
    );

    local.type_text(local.client.clone(), "audrey").await;
    let f = local
        .wait_for(local.client.clone(), |f| !f.contains("PROJ ─"), WAIT)
        .await;
    assert_eq!(
        row_with(&f, MACHINE_HEADER),
        row_with(&f, MACHINE_ROW) + 2,
        "the machine's row stays over the row it kept:\n{f}"
    );

    for _ in 0.."audrey".len() {
        local.key(local.client.clone(), "Backspace").await;
    }
    local.type_text(local.client.clone(), "proj").await;
    let f = local
        .wait_for(local.client.clone(), |f| !f.contains(MACHINE_HEADER), WAIT)
        .await;
    assert!(f.contains("PROJ ─"), "{f}");
    assert!(
        !f.contains(MACHINE_ROW),
        "a machine's row with nothing kept under it goes:\n{f}"
    );
}

/// A machine whose link is down keeps its rows where they were, and draws its header, its
/// workspaces and its agents one dimming step past the rest of the Navigator.
#[tokio::test]
async fn a_machine_that_is_down_draws_its_rows_dimmed_where_they_were() {
    let (mut local, mut machine, _dir) = linked_to_devbox().await;
    let pane = machine.focused_pane(machine.client.clone());
    machine
        .report(pane, AgentKind::Claude, MACHINE_STARTS)
        .await;
    let client = client_with_colours(&mut local).await;
    let before = local
        .wait_for(client.clone(), |f| f.contains("└ ■ claude"), WAIT)
        .await;
    let header = row_with(&before, MACHINE_HEADER);
    let machine_row = row_with(&before, MACHINE_ROW);
    let agent = row_with(&before, "└ ■ claude");
    let here = row_with(&before, "PROJ ─");
    let live = local.buffer(&client);
    assert_eq!(
        fg_of(&live, header, "AUDREY-APP"),
        fg_of(&live, here, "PROJ"),
        "a live machine is drawn as a local project is:\n{before}"
    );

    local.links.refuse(
        DEVBOX,
        &["ssh: connect to host devbox port 22: Connection refused"],
    );
    machine.stop().await;
    wait_for_link(&mut local, "down").await;
    let after = local.frame(client.clone()).await;

    assert_eq!(row_with(&after, MACHINE_HEADER), header, "{after}");
    assert_eq!(row_with(&after, MACHINE_ROW), machine_row, "{after}");
    assert_eq!(row_with(&after, "└ ■ claude"), agent, "{after}");
    assert_eq!(row_with(&after, "PROJ ─"), here, "{after}");
    let down = local.buffer(&client);
    let ground = RISTRETTO.bg.unwrap();
    let one_more = |c: Rgb| mix(c, ground, DIM_UNFOCUSED, 100);
    assert_eq!(
        fg_of(&down, header, "AUDREY-APP"),
        one_more(fg_of(&down, here, "PROJ")),
        "the header:\n{after}"
    );
    assert_eq!(
        fg_of(&down, machine_row, "devbox"),
        one_more(fg_of(&live, machine_row, "devbox")),
        "the machine row's host:\n{after}"
    );
    assert_eq!(
        fg_of(&down, machine_row, "\u{f0ac}"),
        one_more(fg_of(&live, machine_row, "\u{f0ac}")),
        "the machine row's globe:\n{after}"
    );
    assert_eq!(
        bg_of(&down, machine_row, "devbox"),
        one_more(bg_of(&live, machine_row, "devbox")),
        "the machine row's chip:\n{after}"
    );
    assert_eq!(
        fg_of(&down, header + 1, "main"),
        one_more(fg_of(&live, header + 1, "main")),
        "the workspace row:\n{after}"
    );
    assert_eq!(
        fg_of(&down, agent, "claude"),
        one_more(fg_of(&live, agent, "claude")),
        "the agent row:\n{after}"
    );
    assert_eq!(
        fg_of(&down, here, "PROJ"),
        fg_of(&live, here, "PROJ"),
        "this machine's project is drawn as it was:\n{after}"
    );
}

/// A machine's agents are its own records, copied over the link, and each sits under the machine
/// workspace it runs in.
#[tokio::test]
async fn a_machine_agent_draws_under_its_workspace_in_the_navigator() {
    let (mut local, mut machine, _dir) = linked_to_devbox().await;
    let pane = machine.focused_pane(machine.client.clone());

    machine
        .report(pane, AgentKind::Claude, MACHINE_STARTS)
        .await;

    local.api("sidebar.show", json!({})).await.unwrap();
    let f = local
        .wait_for(local.client.clone(), |f| f.contains("└ ■ claude"), WAIT)
        .await;
    let header = row_with(&f, MACHINE_HEADER);
    let agent = row_with(&f, "└ ■ claude");
    assert_eq!(agent, header + 2, "under the machine's main:\n{f}");
    assert!(row(&f, agent - 1).contains("  main"), "{f}");
    assert!(
        row_with(&f, "PROJ ─") < row_with(&f, MACHINE_ROW),
        "the machine's section comes after this machine's projects:\n{f}"
    );
    let model = local.model();
    assert_eq!(model.agents.len(), 1);
    assert_eq!(model.agents[0].machine.as_deref(), Some(DEVBOX));
}

/// The bar names a machine's place with the mark its header carries: the globe in `dim_text`, and
/// the host in `soft_text` on the bar's own ground, not bold.
#[tokio::test]
async fn the_bar_names_a_machine_place_with_its_mark() {
    let (mut local, _machine, _dir) = linked_to_devbox().await;
    let model = local.model();
    let machine_ws = model
        .projects
        .iter()
        .find(|p| p.machine.as_deref() == Some(DEVBOX))
        .unwrap()
        .workspaces[0]
        .id
        .clone();

    local
        .api("workspace.focus", json!({"workspace": machine_ws}))
        .await
        .unwrap();

    let f = local
        .wait_for(
            local.client.clone(),
            |f| row(f, 0).contains("audrey-app \u{f0ac} devbox › main"),
            WAIT,
        )
        .await;
    assert!(!row(&f, 0).contains("proj ›"), "{f}");
    let buf = local.buffer(&local.client);
    let theme = Theme::domux();
    let globe = col_in(&buf, 0, "\u{f0ac}");
    assert_eq!(buf[(globe, 0)].fg, color(theme, Role::DimText), "{f}");
    let host = col_in(&buf, 0, "devbox");
    let ground = buf[(0, 0)].bg;
    for x in host..host + "devbox".len() as u16 {
        assert_eq!(
            buf[(x, 0)].fg,
            color(theme, Role::SoftText),
            "column {x}:\n{f}"
        );
        assert_eq!(buf[(x, 0)].bg, ground, "column {x}:\n{f}");
        assert!(
            !buf[(x, 0)].modifier.contains(Modifier::BOLD),
            "column {x} of the host is bold:\n{f}"
        );
    }
    let name = col_in(&buf, 0, "audrey-app");
    assert!(
        buf[(name, 0)].modifier.contains(Modifier::BOLD),
        "the name stays bold:\n{f}"
    );
}
