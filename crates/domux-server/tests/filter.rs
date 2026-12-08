//! The switcher's filter, the keys overlay over it, and the extra lines the width buys.
//!
//! Everything here is read through a real frame. The rows, the truncation and the footer's
//! words all have unit tests of their own in `render::projects_box` and `render::overlay`;
//! what those cannot answer is whether the switcher's own geometry, its filter and its help
//! reach the screen the reader is looking at.
//!
//! Rows are read out of the box's own columns rather than out of the whole frame. Every test
//! that builds slots leaves `Created workspace-2` in the footer, and the top bar carries the
//! workspace name, so `f.contains("workspace-2")` is answered by two things that are not the
//! row (a second cause for the same observation).

use domux_core::config::Config;
use domux_core::model::{Focus, Overlay, RegionKind};
use domux_server::testing::{Harness, HarnessOptions};
use domux_server::FixedClock;
use serde_json::json;
use std::time::Duration;

/// One row of the frame's `|...|` block, without the bars.
fn row(frame: &str, y: usize) -> String {
    frame
        .lines()
        .filter(|l| l.starts_with('|'))
        .nth(y)
        .unwrap_or_else(|| panic!("no row {y} in the frame"))
        .trim_matches('|')
        .to_string()
}

/// Cells `from` to `to` of a row, counted in cells. A frame row is full of box drawing and a
/// byte offset into one lands inside a glyph.
fn cells(row: &str, from: usize, to: usize) -> String {
    row.chars().skip(from).take(to + 1 - from).collect()
}

/// The inside of the switcher's box on an 80 column screen: it is 60 wide at x=10, so its
/// border sits in cells 10 and 69 and its text lives in 11 to 68.
fn box_row(frame: &str, y: usize) -> String {
    cells(&row(frame, y), 11, 68).trim_end().to_string()
}

/// Every row of the box's inside, joined, for an assertion about what is not on the screen.
fn box_text(frame: &str) -> String {
    frame
        .lines()
        .filter(|l| l.starts_with('|'))
        .map(|l| cells(l.trim_matches('|'), 11, 68))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The style of one cell, read out of the frame's own style dump, whose lines are
/// `r{row} c{from}-{to} [attrs] fg=# bg=#`.
fn style_at(frame: &str, y: usize, x: usize) -> String {
    for line in frame.lines() {
        let Some(rest) = line.strip_prefix(&format!("r{y} c")) else {
            continue;
        };
        let (span, style) = rest.split_once(' ').unwrap_or((rest, ""));
        let (from, to) = span.split_once('-').expect("a style run is c<from>-<to>");
        let (from, to) = (from.parse().unwrap(), to.parse().unwrap());
        if (from..=to).contains(&x) {
            return style.to_string();
        }
    }
    panic!("no style covers r{y} c{x} in:\n{frame}")
}

fn overlays(h: &Harness) -> (Option<Overlay>, Option<Overlay>) {
    let view = h
        .model()
        .client(&h.client)
        .expect("the first client is attached")
        .clone();
    (view.overlay, view.overlay_under)
}

/// The switcher, open, with `audrey-app` holding `main`, a named `workspace-1` and an
/// unnamed `workspace-2`, and the harness's own `proj` under it.
///
/// The name is on one slot only and the two slots are otherwise alike, so a filter that kept
/// everything and one that kept nothing both fail, and so does one that matched the handle
/// when the fixture meant the name.
async fn switcher_with_a_named_slot(h: &mut Harness) -> String {
    let (_root, w1, _w2) = h.git_project_with_two_slots().await;
    h.api(
        "workspace.rename",
        json!({"workspace": w1.as_str(), "name": "auth cleanup"}),
    )
    .await
    .unwrap();
    h.api("switcher.open", json!({})).await.unwrap();
    h.wait_for(
        h.client.clone(),
        |f| f.contains("┌ Navigator"),
        Duration::from_secs(3),
    )
    .await
}

/// The switcher opens with the field live: the letters narrow the box at once, with no `/`
/// first, and the footer is the field (decision record 0059). Tab keeps the filter and hands
/// the keys to the list, `/` comes back to the field, Esc clears what was typed, and a second
/// Esc closes the switcher.
///
/// "auth" matches the name of one slot and nothing else in the fixture: not `audrey-app`, not
/// either handle, and not `proj`. So the row that stays could only have been kept by the name,
/// and the three rows that go could only have gone by the filter.
#[tokio::test]
async fn typing_in_the_switcher_filters_at_once_and_tab_keeps_the_filter_for_the_list_keys() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let f = switcher_with_a_named_slot(&mut h).await;
    assert!(
        box_text(&f).contains("auth cleanup") && box_text(&f).contains("workspace-2"),
        "both slots start visible:\n{f}"
    );
    // The footer still carries `Created workspace-2` from building the slots, a pill that
    // answers the last thing done and outranks the field until the next key. So the field is
    // read off the model here, and off the footer once a letter has cleared the pill.
    assert!(
        h.model().client(&h.client).unwrap().filtering,
        "the field is open from the start"
    );

    h.type_text(h.client.clone(), "auth").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("Filter › auth"),
            Duration::from_secs(2),
        )
        .await;
    assert!(
        f.contains("⏎ open · tab actions · esc clear"),
        "the footer is the field, and says Enter opens, Tab is the way to the list keys, and\n\
         Esc clears rather than closes while there is text:\n{f}"
    );
    assert!(
        box_text(&f).contains("auth cleanup"),
        "the row the name matches stays:\n{f}"
    );
    assert!(
        !box_text(&f).contains("workspace-2") && !box_text(&f).contains("PROJ"),
        "and the box narrows to it, header and all:\n{f}"
    );

    h.key(h.client.clone(), "Tab").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("⏎ open · / filter"),
            Duration::from_secs(2),
        )
        .await;
    assert!(
        box_text(&f).contains("auth cleanup") && !box_text(&f).contains("workspace-2"),
        "Tab keeps the filter and gives the keys back to the list:\n{f}"
    );

    h.key(h.client.clone(), "/").await;
    h.wait_for(
        h.client.clone(),
        |f| f.contains("Filter › auth"),
        Duration::from_secs(2),
    )
    .await;
    h.key(h.client.clone(), "Esc").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| box_text(f).contains("workspace-2"),
            Duration::from_secs(2),
        )
        .await;
    assert!(
        f.contains("Filter ›") && f.contains("esc close"),
        "Esc clears the text and leaves the field open:\n{f}"
    );
    assert_eq!(
        overlays(&h).0,
        Some(Overlay::Switcher),
        "and the switcher is still the overlay: Esc cleared the text, not the box"
    );

    h.key(h.client.clone(), "Esc").await;
    h.wait_for(
        h.client.clone(),
        |f| !f.contains("┌ Navigator"),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(
        overlays(&h).0,
        None,
        "and Esc on an empty field closes the switcher"
    );
}

/// Enter in the field opens the first match, with no step between typing and going there,
/// which is what makes the switcher a quick switch (decision record 0059).
///
/// The client starts on the harness's own `proj` main and the match is a slot of
/// `audrey-app`, so a switch that went nowhere, or to the row the fill started on, leaves the
/// client where it was.
#[tokio::test]
async fn enter_in_the_switchers_field_opens_the_first_match() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    switcher_with_a_named_slot(&mut h).await;
    let before = h.model().client(&h.client).unwrap().workspace.clone();
    h.type_text(h.client.clone(), "auth").await;
    h.wait_for(
        h.client.clone(),
        |f| f.contains("Filter › auth"),
        Duration::from_secs(2),
    )
    .await;
    h.key(h.client.clone(), "Enter").await;
    h.frame(h.client.clone()).await;
    let view = h.model().client(&h.client).unwrap().clone();
    assert_eq!(view.overlay, None, "the switcher closed on the way");
    assert_ne!(view.workspace, before, "and the client moved");
    assert_eq!(
        h.model()
            .workspace(&view.workspace)
            .and_then(|w| w.name.clone())
            .as_deref(),
        Some("auth cleanup"),
        "to the workspace the letters matched"
    );
}

/// Down in the field moves the fill off the first match without leaving the field, so the
/// arrows pick among the matches and typing goes on narrowing them.
///
/// "workspace" matches both slots and nothing else, so the first match is `workspace-1`
/// (named `auth cleanup`) and one Down is `workspace-2`, which has no name.
#[tokio::test]
async fn down_in_the_switchers_field_moves_among_the_matches_and_keeps_the_field() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let (_root, _w1, w2) = switcher_with_two_slots(&mut h).await;
    h.type_text(h.client.clone(), "workspace").await;
    h.key(h.client.clone(), "Down").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("Filter › workspace"),
            Duration::from_secs(2),
        )
        .await;
    let view = h.model().client(&h.client).unwrap().clone();
    assert!(view.filtering, "the field is still open:\n{f}");
    assert_eq!(
        view.navigator_cursor
            .as_ref()
            .map(|c| c.as_str().to_string()),
        Some(w2.to_string()),
        "and the cursor is on the second match:\n{f}"
    );
    h.key(h.client.clone(), "Enter").await;
    h.frame(h.client.clone()).await;
    assert_eq!(
        h.model().client(&h.client).unwrap().workspace,
        w2,
        "Enter opens the row the arrows chose"
    );
}

/// The filter is fuzzy: the letters typed must come in order, with anything between them, so a
/// name typed without its hyphens still finds it (decision record 0060).
///
/// "workspace2" is `workspace-2` without the hyphen. It is not a substring of anything in the
/// fixture, so the row only stays if the letters were matched in order; and `workspace-1` has
/// no `2`, so a filter that kept everything also fails.
#[tokio::test]
async fn the_switchers_filter_matches_letters_in_order_with_letters_between() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    switcher_with_two_slots(&mut h).await;
    h.type_text(h.client.clone(), "workspace2").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("Filter › workspace2"),
            Duration::from_secs(2),
        )
        .await;
    assert!(
        box_text(&f).contains("workspace-2"),
        "the row the letters spell stays:\n{f}"
    );
    assert!(
        !box_text(&f).contains("workspace-1") && !box_text(&f).contains("No workspace matches"),
        "and the box narrows to it:\n{f}"
    );
}

/// With more than one match the fill goes to the best of them, and the rows keep their order,
/// so Enter opens the row the letters name best rather than whichever sits highest.
///
/// Both slots match "auth". `workspace-1` sits higher and matches it spread out, a letter at
/// the start of each word; `workspace-2` is named `auth` and matches it whole, so it is the
/// best match. A fill that went to the first match opens `workspace-1`.
#[tokio::test]
async fn enter_in_the_switchers_field_opens_the_best_match_not_the_first() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let (_root, w1, w2) = h.git_project_with_two_slots().await;
    for (w, name) in [(&w1, "a user that helps"), (&w2, "auth")] {
        h.api(
            "workspace.rename",
            json!({"workspace": w.as_str(), "name": name}),
        )
        .await
        .unwrap();
    }
    h.api("switcher.open", json!({})).await.unwrap();
    h.type_text(h.client.clone(), "auth").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("Filter › auth"),
            Duration::from_secs(2),
        )
        .await;
    let text = box_text(&f);
    let rows: Vec<&str> = text.lines().map(str::trim).collect();
    let first = rows.iter().position(|r| *r == "a user that helps");
    let best = rows.iter().position(|r| *r == "auth");
    let (Some(first), Some(best)) = (first, best) else {
        panic!("both matches stay:\n{f}");
    };
    assert!(first < best, "and keep their order:\n{f}");
    h.key(h.client.clone(), "Enter").await;
    h.frame(h.client.clone()).await;
    assert_eq!(
        h.model().client(&h.client).unwrap().workspace,
        w2,
        "Enter opens the best match"
    );
}

/// The switcher over two unnamed slots, open.
async fn switcher_with_two_slots(
    h: &mut Harness,
) -> (
    std::path::PathBuf,
    domux_core::ids::WorkspaceId,
    domux_core::ids::WorkspaceId,
) {
    let slots = h.git_project_with_two_slots().await;
    h.api("switcher.open", json!({})).await.unwrap();
    h.wait_for(
        h.client.clone(),
        |f| f.contains("┌ Navigator"),
        Duration::from_secs(3),
    )
    .await;
    slots
}

/// A filter that matches nothing names what was searched for and the way out (principle 9),
/// rather than showing the same empty box a domux with no projects shows.
#[tokio::test]
async fn a_filter_that_matches_nothing_names_what_was_searched_for_and_the_way_out() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    switcher_with_a_named_slot(&mut h).await;
    h.type_text(h.client.clone(), "zzz").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("No workspace matches"),
            Duration::from_secs(2),
        )
        .await;
    assert_eq!(
        box_row(&f, 5),
        "  No workspace matches \"zzz\". esc clears the filter",
        "the state and the next action, on the box's first row of text, two cells in:\n{f}"
    );
    assert!(
        !box_text(&f).contains("auth cleanup") && !box_text(&f).contains("AUDREY-APP"),
        "and nothing of the list is left behind it:\n{f}"
    );
}

/// `?` opens the keys over the switcher and Esc comes back to it, rather than closing both
/// (interface spec 12.7).
///
/// The state is asserted as well as the frame: `overlay_under` is what makes this one press
/// of Esc rather than two, and a help that had replaced the switcher would draw the same
/// `┌ Keys` box.
#[tokio::test]
async fn question_mark_opens_the_keys_over_the_switcher_and_esc_comes_back_to_it() {
    let mut h = Harness::start(Config::default(), 80, 40).await;
    switcher_with_a_named_slot(&mut h).await;
    // Tab first: the switcher opens with the field live, where `?` is a letter.
    h.key(h.client.clone(), "Tab").await;
    h.key(h.client.clone(), "?").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("┌ Keys"),
            Duration::from_secs(2),
        )
        .await;
    assert!(
        f.contains("C-s d      client.detach"),
        "the help renders the configured bindings:\n{f}"
    );
    assert_eq!(
        overlays(&h),
        (Some(Overlay::Help), Some(Overlay::Switcher)),
        "and it went over the switcher rather than replacing it"
    );

    h.key(h.client.clone(), "Esc").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| !f.contains("┌ Keys"),
            Duration::from_secs(2),
        )
        .await;
    assert!(
        f.contains("┌ Navigator") && box_text(&f).contains("auth cleanup"),
        "one Esc comes back to the switcher, with its rows:\n{f}"
    );
    assert_eq!(
        overlays(&h),
        (Some(Overlay::Switcher), None),
        "and nothing is left stranded under it"
    );
    assert_eq!(
        h.model().client(&h.client).unwrap().focus,
        Focus::Region(RegionKind::Switcher),
        "the keys are in the box that came back, named as the box it is, not on a pane\n\
         behind it and not as a modal with no key table of its own"
    );

    // The keys really are the switcher's again: `/` is a `[keys.list]` key and nothing else
    // in the tree answers it.
    h.key(h.client.clone(), "/").await;
    h.wait_for(
        h.client.clone(),
        |f| f.contains("Filter ›"),
        Duration::from_secs(2),
    )
    .await;
}

/// Opening the keys twice leaves one of them, so one Esc is the way out.
///
/// Only the API can ask twice: the second `?` is a key, and a key with the help open reaches
/// the help's own arm and closes it.
#[tokio::test]
async fn opening_the_keys_twice_over_the_switcher_still_closes_on_one_esc() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    switcher_with_a_named_slot(&mut h).await;
    h.api("help", json!({})).await.unwrap();
    h.api("help", json!({})).await.unwrap();
    h.wait_for(
        h.client.clone(),
        |f| f.contains("┌ Keys"),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(
        overlays(&h),
        (Some(Overlay::Help), Some(Overlay::Switcher)),
        "the second call did not push a second help over the first"
    );
    h.key(h.client.clone(), "Esc").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| !f.contains("┌ Keys"),
            Duration::from_secs(2),
        )
        .await;
    assert!(
        f.contains("┌ Navigator"),
        "and one Esc is the way out:\n{f}"
    );
}

/// The help lists `[keys.list]` under `in a list`, from the loaded table rather than from the
/// default spelling (principle 3).
///
/// A tall screen, because the three tables do not fit on 24 rows and this test is about what
/// the block says rather than about the truncation, which
/// `help_keeps_the_footer_when_the_screen_is_too_short_for_every_binding` owns. `/` is
/// rebound and `?` is removed, so a block built from the defaults draws a row this fixture
/// cannot produce and misses one it must.
#[tokio::test]
async fn the_keys_overlay_lists_the_box_keys_from_the_configured_table() {
    let mut cfg = Config::default();
    cfg.keys.list.remove("/");
    cfg.keys.list.insert("g".into(), "list.filter".into());
    cfg.keys.list.remove("?");
    // 56 rather than 54 since MUX-50: `c` and `D` joined `[keys.list]`, and the assertion
    // below that nothing is truncated is only worth making on a screen that fits everything.
    // 57 since MUX-60, whose `M-1-9 tab.select <n>` row joined the leader's digit row, and 58
    // since `D-1-9 agent.focus #<n>` joined both (decision record 0065). Decision record 0068
    // took `M-1-9` out, so 57 is enough again, and 58 since decision record 0072 added `N`
    // for `project.rename`.
    let mut h = Harness::start(cfg, 80, 58).await;
    h.api("help", json!({})).await.unwrap();
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("┌ Keys"),
            Duration::from_secs(2),
        )
        .await;
    assert!(f.contains("in a list"), "the block has a heading:\n{f}");
    assert!(
        f.contains("j          list.down") && f.contains("Enter      list.activate"),
        "the table is drawn in the shape the other two tables use:\n{f}"
    );
    assert!(
        f.contains("g          list.filter"),
        "the rebound key is what shows:\n{f}"
    );
    assert!(
        f.contains("X          project.remove"),
        "and the box's destructive key is in the one place that lists it:\n{f}"
    );
    assert!(
        !f.contains("/          list.filter"),
        "and the default it replaced is gone:\n{f}"
    );
    assert!(
        !f.contains("?          help"),
        "a list key rebound to nothing drops out of the block:\n{f}"
    );
    assert!(
        !f.contains("more, see domux.toml"),
        "nothing is truncated at this height, so an absence above is a real absence:\n{f}"
    );
    // The block is last, after the three grouped tables that apply wherever the reader is
    // standing.
    let list = f.find("in a list").expect("the heading is on the screen");
    let globals = f.find("focus.left").expect("the globals are on the screen");
    assert!(
        list > globals,
        "the box keys come after the leader table and the globals:\n{f}"
    );
    // By action, like the other two tables, and not by key. `Enter` against `Down` is the
    // pair that separates the two: by action `list.activate` comes before `list.down`, by
    // key `Down` comes before `Enter`. `Enter` against `j` would pass under either, which is
    // what this assertion said first and what the mutant caught.
    assert!(
        f.find("Enter      list.activate") < f.find("Down       list.down"),
        "the block is sorted by action:\n{f}"
    );
    // A blank row above the heading, so the block reads as its own table rather than as more
    // of the passthrough rule above it.
    let y = f
        .lines()
        .filter(|l| l.starts_with('|'))
        .position(|l| l.contains("in a list"))
        .expect("the heading is on a row");
    assert_eq!(
        row(&f, y - 1).trim_matches(|c| c == ' ' || c == '\u{2502}'),
        "",
        "the heading has a blank row over it:\n{f}"
    );
}

/// MUX-12: neither surface draws the tab list under a workspace.
///
/// The tab is named, so the line the switcher used to draw is one no other row of either
/// surface can produce. It is looked for inside the box's own columns, because the tab row at
/// the top of the screen says `1 pr1` too and a search of the whole frame would find that
/// instead, which is why the test this replaces passed either way.
#[tokio::test]
async fn neither_surface_draws_the_tab_list_under_a_workspace() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let (_root, w1, _w2) = h.git_project_with_two_slots().await;
    h.api("workspace.focus", json!({"workspace": w1.as_str()}))
        .await
        .unwrap();
    h.api("tab.rename", json!({"name": "pr1"})).await.unwrap();
    h.api("switcher.open", json!({})).await.unwrap();
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("┌ Navigator"),
            Duration::from_secs(3),
        )
        .await;
    let box_rows = under_the_top_row(&f);
    assert!(
        box_rows.contains("workspace-1"),
        "the switcher is drawing the workspace:\n{f}"
    );
    assert!(
        !box_rows.contains("1 pr1"),
        "and no tab list under it:\n{f}"
    );

    h.key(h.client.clone(), "Esc").await;
    h.api("sidebar.show", json!({})).await.unwrap();
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("┌ Navigator"),
            Duration::from_secs(3),
        )
        .await;
    let sidebar: String = f
        .lines()
        .filter(|l| l.starts_with('|'))
        .map(|l| cells(l.trim_matches('|'), 0, 37))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        sidebar.contains("auth") || sidebar.contains("workspace-1"),
        "the sidebar is drawing the same workspace:\n{f}"
    );
    assert!(
        !sidebar.contains("1 pr1"),
        "and its rows have no tab list either:\n{f}"
    );
}

/// Every frame row but the first, which is the tab row and carries the tab names.
fn under_the_top_row(frame: &str) -> String {
    frame
        .lines()
        .filter(|l| l.starts_with('|'))
        .skip(1)
        .collect::<Vec<_>>()
        .join("\n")
}

/// A row too wide for the box is cut inside it, wide graphemes included (interface spec 5.6).
///
/// The name is 40 CJK characters, 80 cells in a box that has 58 less its two pads and the
/// row's two-cell indent, so 54. `truncate_with_ellipsis` spends 53 of them, because the 27th
/// wide grapheme would need the 54th cell and the one after it, so the row is 26 graphemes
/// and an ellipsis and the last cell of the text stays blank. That blank is the whole point
/// of the assertion: it is the cell an implementation that measured in characters, or that
/// let a wide grapheme straddle the border, would have written into. The row is asserted
/// whole rather than sliced because a frame collapses a wide glyph and its spacer into one
/// character, so counting characters into a row of CJK lands in the wrong cell - which is the
/// mistake this test exists to catch.
#[tokio::test]
async fn a_name_of_wide_graphemes_is_cut_inside_the_switchers_box() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let (_root, w1, _w2) = h.git_project_with_two_slots().await;
    h.api(
        "workspace.rename",
        json!({"workspace": w1.as_str(), "name": "設定".repeat(20)}),
    )
    .await
    .unwrap();
    h.api("switcher.open", json!({})).await.unwrap();
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("設定"),
            Duration::from_secs(3),
        )
        .await;
    let y = f
        .lines()
        .filter(|l| l.starts_with('|'))
        .position(|l| l.contains("設定"))
        .expect("the name is on the screen");
    assert_eq!(
        row(&f, y),
        format!("│         │    {}設…   │         │", "設定".repeat(12)),
        "25 wide graphemes and an ellipsis fill 51 of the row's 52 cells, and the 52nd is\n\
         left blank because a 26th cannot be half drawn:\n{f}"
    );
}

/// Line 2 is cut to the switcher's own width, and the pull request number is never what goes
/// (interface spec 5.6 and 12.16).
///
/// The row builder's ordering has unit tests of its own. What only a real frame can answer is
/// which width the switcher hands it: the box is 58 cells here, less two pads and the row's
/// two-cell indent, so the branch, the number and their separators take 29 of the 54 that are
/// left and the title has 25 to live in, one of which goes to the ellipsis. A switcher that
/// passed the sidebar's 34, or the screen's 80, or the box's outer 60, cuts the title
/// somewhere else and this row changes.
///
/// The branch, the number and the title are three separate facts of three different lengths,
/// so the one that was shortened is named by the row rather than inferred from it.
#[tokio::test]
async fn the_switcher_cuts_the_pull_request_title_to_its_own_width_and_never_the_number() {
    let tmp = tempfile::tempdir().unwrap();
    let state = tmp.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let mut h = Harness::start_with(HarnessOptions {
        state_dir: Some(state.clone()),
        ..HarnessOptions::new(Config::default(), 80, 24)
    })
    .await;
    let (_root, w1, _w2) = h.git_project_with_two_slots().await;
    h.stop().await;
    // Stamped from the clock the server runs on: a fact from the future is not fresh, and
    // `Local::now()` is in the future of a fixed clock.
    let at = FixedClock::at("2026-09-04T14:32:00").0.to_rfc3339();
    std::fs::write(
        state.join("pr-cache.json"),
        format!(
            r#"{{"schema_version":1,"facts":{{"{w1}/branch":{{"text":"feat/auth-cleanup","fetched_at":"{at}","ttl":600}},"{w1}/pr":{{"text":"PR#212","state":"OPEN","url":"Consolidate the auth middleware into one guard","fetched_at":"{at}","ttl":600}}}}}}"#
        ),
    )
    .unwrap();
    h.restart().await;

    h.api("switcher.open", json!({})).await.unwrap();
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("PR#212"),
            Duration::from_secs(3),
        )
        .await;
    let y = f
        .lines()
        .filter(|l| l.starts_with('|'))
        .position(|l| l.contains("PR#212"))
        .expect("the pull request is on the screen");
    assert_eq!(
        row(&f, y),
        "│         │    feat/auth-cleanup · PR#212 · Consolidate the auth m…  │         │",
        "the title takes what the branch and the number leave and loses its tail:\n{f}"
    );

    h.key(h.client.clone(), "Esc").await;
    h.api("sidebar.show", json!({"client": h.client.as_str()}))
        .await
        .unwrap();
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("PR#212"),
            Duration::from_secs(3),
        )
        .await;
    let y = f
        .lines()
        .filter(|l| l.starts_with('|'))
        .position(|l| l.contains("PR#212"))
        .expect("the pull request is on the screen");
    assert_eq!(
        cells(&row(&f, y), 0, 37),
        "│   feat/auth-cleanup · PR#212       │",
        "and the sidebar drops the title whole rather than shortening it:\n{f}"
    );
}

/// A note and the switcher's empty field want the same row. The note has it until the first
/// letter, and both give it up to a pill (interface spec 12.10 and 12.12, decision record
/// 0059).
///
/// The switcher opens with its field live, so a field that outranked a note would hide the
/// start-up note for good. An empty field gives way instead, and the first letter is a key in
/// a box, which clears the notes, so the field is on the screen by the time it holds anything.
///
/// Reached over the API, and that is the point rather than a convenience: a key in a box
/// clears the notes before it is routed, so a key could never meet one.
#[tokio::test]
async fn the_switchers_empty_field_gives_the_footer_to_a_note_and_both_give_it_to_a_pill() {
    let mut h = Harness::start(Config::default(), 80, 24).await;
    let (root, _w1, _w2) = h.git_project_with_two_slots().await;
    h.stop().await;
    std::fs::remove_dir_all(root.join(".domux/worktrees")).unwrap();
    h.restart().await;

    h.api("switcher.open", json!({})).await.unwrap();
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("Pruned workspace-1"),
            Duration::from_secs(2),
        )
        .await;
    assert!(
        !f.contains("Filter ›"),
        "the note has the row while the field is empty:\n{f}"
    );
    assert!(
        h.model().client(&h.client).unwrap().filtering,
        "though the field is open, so the first letter goes into it"
    );
    let y = f
        .lines()
        .filter(|l| l.starts_with('|'))
        .position(|l| l.contains("Pruned workspace-1"))
        .expect("the note is on the screen");

    let _ = h
        .api("project.add", json!({"path": "/no/such/folder"}))
        .await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| !f.contains("Pruned workspace-1"),
            Duration::from_secs(5),
        )
        .await;
    // Column 13 on an 80 column screen: the box's left border is at 10, and the footer starts
    // one border cell and two pad cells in from it (MUX-16).
    assert_eq!(
        style_at(&f, y, 13),
        "bold fg=#1e1e2e bg=#f38ba8",
        "and a pill, which answers what the reader just did, takes the row from both:\n{f}"
    );
}

/// The sidebar's hint row answers the same two the same way, because it is the same question
/// asked on the other surface.
///
/// It did not before Task 20: the note came first there and second in `overlay::footer`, and
/// the comment beside each said the two agreed. So this is the assertion that would have
/// failed, and the reason it is written on the sidebar rather than on the switcher.
#[tokio::test]
async fn the_sidebars_hint_row_orders_the_note_and_the_filter_as_the_footer_does() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    let (root, _w1, _w2) = h.git_project_with_two_slots().await;
    h.stop().await;
    std::fs::remove_dir_all(root.join(".domux/worktrees")).unwrap();
    h.restart().await;

    h.api("sidebar.show", json!({"client": h.client.as_str()}))
        .await
        .unwrap();
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("Pruned workspace-1"),
            Duration::from_secs(2),
        )
        .await;
    assert!(
        cells(&row(&f, 22), 0, 37).contains("Pruned workspace-1"),
        "the note starts in the sidebar's hint row, the Navigator's own footer inside its \
         border:\n{f}"
    );

    h.api(
        "focus.region",
        json!({"region": "sidebar_projects", "client": h.client.as_str()}),
    )
    .await
    .unwrap();
    h.api("list.filter", json!({"client": h.client.as_str()}))
        .await
        .unwrap();
    let f = h
        .wait_for(
            h.client.clone(),
            |f| cells(&row(f, 22), 0, 37).contains("Filter ›"),
            Duration::from_secs(2),
        )
        .await;
    assert!(
        !row(&f, 22).contains("Pruned"),
        "and the open field takes it from the note:\n{}",
        row(&f, 22)
    );
}

/// A `[keys.list]` table the reader has emptied draws no block at all, rather than a heading
/// with nothing under it.
///
/// The same rule the passthrough block already follows, and the reason it needs its own test
/// is that the heading and the blank row are pushed before the rows are: an unguarded block
/// leaves two lines behind that name a table with nothing in it.
#[tokio::test]
async fn an_empty_list_table_draws_no_heading_in_the_keys_overlay() {
    let mut cfg = Config::default();
    cfg.keys.list.clear();
    let mut h = Harness::start(cfg, 80, 48).await;
    h.api("help", json!({})).await.unwrap();
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("┌ Keys"),
            Duration::from_secs(2),
        )
        .await;
    assert!(
        !f.contains("in a list"),
        "no heading with nothing under it:\n{f}"
    );
    assert!(
        f.contains("C-s s      switcher.open") && f.contains("esc close"),
        "and the rest of the overlay is where it was:\n{f}"
    );
}

/// The row that says the overlay is truncated, wherever the keys are. Read out of the box's
/// own inside so nothing else on the screen can answer for it.
fn more_row(frame: &str) -> bool {
    frame
        .lines()
        .filter(|l| l.starts_with('|'))
        .any(|l| l.contains("more, see domux.toml"))
}

/// The line number of the row holding `needle`, among the frame's `|...|` rows.
fn row_holding(frame: &str, needle: &str) -> usize {
    frame
        .lines()
        .filter(|l| l.starts_with('|'))
        .position(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("no row holds {needle:?} in:\n{frame}"))
}

/// `?` from inside a box lists the box's keys first, on both boxes, because it is one
/// question about where the reader's keys are.
///
/// A short screen on purpose, so the order is the whole of what the reader gets and a block
/// placed last would be entirely gone. 26 rather than the 24 M3 picked: the modifier legend
/// and the `projects` header the grouped rows now draw under both push the leader table down
/// by a line, and 24 cut the screen before any leader row, which answered a different
/// question than this test asks. Both halves are in one test because the claim is that the
/// two surfaces answer alike; separated, each half would pass under an implementation that
/// special-cased its own surface.
#[tokio::test]
async fn the_keys_overlay_lists_the_box_keys_first_from_either_box() {
    // 28 rather than 26 since MUX-50, for the reason its twin in `tests/agents_overlay.rs`
    // gives: `c` and `D` push the leader table down by two rows, and a screen that cuts
    // before any leader row would answer a different question than this test asks.
    let mut h = Harness::start(Config::default(), 120, 28).await;
    h.api("switcher.open", json!({})).await.unwrap();
    h.wait_for(
        h.client.clone(),
        |f| f.contains("┌ Navigator"),
        Duration::from_secs(3),
    )
    .await;
    h.key(h.client.clone(), "Tab").await;
    h.key(h.client.clone(), "?").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("┌ Keys"),
            Duration::from_secs(2),
        )
        .await;
    assert!(
        f.contains("j          list.down"),
        "the switcher's box keys are on the screen at 24 rows:\n{f}"
    );
    // The anchor is whichever leader binding sorts first in whichever group sorts first, not
    // `client.detach` by name: M3's `agents.open` took that place once already, and the
    // grouping added a second layer the exact binding was never the claim about.
    let first_leader = f
        .lines()
        .filter(|l| l.starts_with('|'))
        .position(|l| l.contains("C-s ") && !l.contains("leader"))
        .unwrap_or_else(|| panic!("no leader binding row in:\n{f}"));
    assert!(
        row_holding(&f, "in a list") < first_leader,
        "and they come before the leader table:\n{f}"
    );
    assert!(
        more_row(&f),
        "and the overlay says the rest of it did not fit:\n{f}"
    );
    let keys_top = row(&f, row_holding(&f, "┌ Keys"));
    let keys_left = keys_top
        .chars()
        .position(|c| c == '┌')
        .expect("the Keys box has a left border");
    let keys_right = keys_top.chars().count()
        - 1
        - keys_top
            .chars()
            .rev()
            .position(|c| c == '┐')
            .expect("the Keys box has a right border");
    let keys_row = |y| cells(&row(&f, y), keys_left + 1, keys_right - 1);
    // A blank row, then the group's own header, ahead of the leader table, so it reads as its
    // own block and then a labelled table rather than running one into the other. The pane
    // ordering pins the blank on the far side of the header from the block, and the three are
    // separate lines of code: the mutant for the blank-row half of this survived a sweep with
    // only that assertion in the suite.
    assert_eq!(
        keys_row(first_leader - 1).trim(),
        "projects",
        "the leader table's own group header sits right above it:\n{f}"
    );
    assert_eq!(
        keys_row(first_leader - 2).trim(),
        "",
        "and a blank row separates that header from the box's own block:\n{f}"
    );

    // The sidebar's box, reached with no overlay in the way, gets the same answer.
    h.key(h.client.clone(), "Esc").await;
    h.key(h.client.clone(), "Esc").await;
    h.api("sidebar.show", json!({"client": h.client.as_str()}))
        .await
        .unwrap();
    h.wait_for(
        h.client.clone(),
        |f| f.contains("┌ Navigator"),
        Duration::from_secs(3),
    )
    .await;
    h.key(h.client.clone(), "C-h").await;
    h.frame(h.client.clone()).await;
    assert_eq!(
        h.model().client(&h.client).unwrap().focus,
        Focus::Region(RegionKind::SidebarProjects),
        "the keys are in the sidebar's box, which is the state this half is about"
    );
    h.key(h.client.clone(), "?").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("┌ Keys"),
            Duration::from_secs(2),
        )
        .await;
    let first_leader = f
        .lines()
        .filter(|l| l.starts_with('|'))
        .position(|l| l.contains("C-s ") && !l.contains("leader"))
        .unwrap_or_else(|| panic!("no leader binding row in:\n{f}"));
    assert!(
        f.contains("j          list.down") && row_holding(&f, "in a list") < first_leader,
        "the sidebar's box gets the same order, from the same rule:\n{f}"
    );
    assert!(more_row(&f), "and the same truncation row:\n{f}");
}

/// `leader ?` from a pane lists the leader table first, which is the other half of the one
/// rule: the reader is not holding the box keys, so they are the table that gives way.
///
/// The same 24 row screen as the box case, so the two differ in where the keys are and in
/// nothing else.
#[tokio::test]
async fn the_keys_overlay_lists_the_leader_table_first_from_a_pane() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    h.key(h.client.clone(), "C-s").await;
    h.key(h.client.clone(), "?").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| f.contains("┌ Keys"),
            Duration::from_secs(2),
        )
        .await;
    assert!(
        f.contains("C-s d      client.detach") && f.contains("C-s s      switcher.open"),
        "the leader table is what a reader on a pane gets:\n{f}"
    );
    assert!(
        !f.contains("in a list"),
        "and the box keys are what the truncation drops:\n{f}"
    );
    assert!(
        more_row(&f),
        "which the overlay says rather than presenting a partial list as the whole of it:\n{f}"
    );
}

/// `?` from the sidebar's Projects box comes back to the box, the same way `?` over the
/// switcher comes back to the switcher (interface spec 12.7 applied to the other surface).
///
/// The focus is asserted and then used: `j` moves the cursor, which is what proves the box
/// has the keys rather than only being labelled as though it does. Esc is not the check here,
/// because Esc in the box is `focus.pane` and that method's whole job is to leave.
#[tokio::test]
async fn question_mark_from_the_sidebars_box_comes_back_to_the_box() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    h.git_project_with_two_slots().await;
    h.api("sidebar.show", json!({"client": h.client.as_str()}))
        .await
        .unwrap();
    h.wait_for(
        h.client.clone(),
        |f| f.contains("┌ Navigator"),
        Duration::from_secs(3),
    )
    .await;
    h.key(h.client.clone(), "C-h").await;
    h.frame(h.client.clone()).await;
    assert_eq!(
        h.model().client(&h.client).unwrap().focus,
        Focus::Region(RegionKind::SidebarProjects),
        "the keys start in the box"
    );
    let before = h
        .model()
        .client(&h.client)
        .unwrap()
        .navigator_cursor
        .clone();

    h.key(h.client.clone(), "?").await;
    h.wait_for(
        h.client.clone(),
        |f| f.contains("┌ Keys"),
        Duration::from_secs(2),
    )
    .await;
    h.key(h.client.clone(), "Esc").await;
    h.wait_for(
        h.client.clone(),
        |f| !f.contains("┌ Keys"),
        Duration::from_secs(2),
    )
    .await;
    assert_eq!(
        h.model().client(&h.client).unwrap().focus,
        Focus::Region(RegionKind::SidebarProjects),
        "and come back to it rather than to a pane behind the sidebar"
    );
    // `k` and not `j`: entering the box puts the cursor on the workspace this client is in,
    // which is the harness's own `proj` main, and `proj` sorts after `audrey-app` so that is
    // the last row the cursor can rest on. `j` clamps there and moves nothing, and would have
    // passed against a pane that had swallowed the key.
    h.key(h.client.clone(), "k").await;
    h.frame(h.client.clone()).await;
    assert_ne!(
        h.model().client(&h.client).unwrap().navigator_cursor,
        before,
        "which `k` proves: the box has the keys, not just the label"
    );
}

/// A box that is gone by the time the help closes hands the keys to the pane instead.
///
/// The client is narrowed below `SIDEBAR_MIN_COLS` while the help is open, which is the one
/// way to reach it: `sidebar.show` at 120 columns leaves `sidebar_forced` false, so the resize
/// really does take the sidebar off the screen. Without the `sidebar_visible` half of the
/// rule the keys land in a region nothing on the screen marks (principle 2).
#[tokio::test]
async fn a_help_opened_in_the_sidebars_box_gives_the_keys_to_the_pane_when_the_box_is_gone() {
    let mut h = Harness::start(Config::default(), 120, 24).await;
    h.api("sidebar.show", json!({"client": h.client.as_str()}))
        .await
        .unwrap();
    h.wait_for(
        h.client.clone(),
        |f| f.contains("┌ Navigator"),
        Duration::from_secs(3),
    )
    .await;
    h.key(h.client.clone(), "C-h").await;
    h.frame(h.client.clone()).await;
    let pane = h.focused_pane(h.client.clone());
    h.key(h.client.clone(), "?").await;
    h.wait_for(
        h.client.clone(),
        |f| f.contains("┌ Keys"),
        Duration::from_secs(2),
    )
    .await;

    h.resize(h.client.clone(), 80, 24).await;
    h.frame(h.client.clone()).await;
    assert!(
        !h.model().client(&h.client).unwrap().sidebar_visible(),
        "the sidebar is off the screen, which is what makes this the discriminating state"
    );
    h.key(h.client.clone(), "Esc").await;
    let f = h
        .wait_for(
            h.client.clone(),
            |f| !f.contains("┌ Keys"),
            Duration::from_secs(2),
        )
        .await;
    assert_eq!(
        h.model().client(&h.client).unwrap().focus,
        Focus::Pane(pane),
        "with no box left to come back to the keys go to the pane:\n{f}"
    );
}
