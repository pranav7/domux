//! Overlays drawn over the workpanel. M1: the keys help. The tab-name prompt is drawn by
//! `tab_row` in the tab's cell. M2 adds NameWorkspace and Confirm; M4 adds Usage.

use crate::render::boxed::{put_within, Boxed};
use crate::render::theme::color;
use crate::render::RenderInput;
use domux_core::keymap::{Action, Binding, KeyName};
use domux_core::model::{Focus, Overlay};
use domux_core::text::{display_width, truncate_with_ellipsis};
use domux_core::theme::{Role, Theme};
use domux_term::{Mods, Size};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};

/// The columns an overlay leaves on the screen, and how far down it starts
/// (interface spec 12.13).
pub const OVERLAY_MARGIN: u16 = 24;
pub const OVERLAY_TOP: u16 = 3;

/// The smallest height and the narrowest and widest widths a list overlay is allowed to use
/// (interface spec 12.13). The width floor is above the sidebar's 38 columns, so whatever
/// fits in the sidebar fits here (interface spec 5.1) without a second clamp saying so.
const LIST_MIN_HEIGHT: u16 = 16;
const LIST_MIN_WIDTH: u16 = 60;
const LIST_MAX_WIDTH: u16 = 120;

/// Between two hints in the footer, the same separator the sidebar's hint row uses.
const HINT_SEP: &str = " · ";

/// Draws the overlay a client has open, and the one it was opened over under it
/// (interface spec 12.7).
pub fn draw(input: &RenderInput, buf: &mut Buffer) {
    if let Some(under) = &input.view.overlay_under {
        draw_one(input, under, buf);
    }
    if let Some(top) = &input.view.overlay {
        draw_one(input, top, buf);
    }
}

fn draw_one(input: &RenderInput, overlay: &Overlay, buf: &mut Buffer) {
    match overlay {
        Overlay::Help => draw_help(input, buf),
        Overlay::Switcher => crate::render::switcher::draw(input, buf),
        Overlay::NameWorkspace(id) => crate::render::name_box::draw(input, id, buf),
        Overlay::NameProject(id) => crate::render::name_box::draw_project(input, id, buf),
        Overlay::Confirm(kind) => crate::render::confirm::draw(input, kind, buf),
        Overlay::Agents => crate::render::agents_overlay::draw(input, buf),
        // The tab prompt lives in the tab cell; Usage is M4.
        Overlay::Prompt(_) | Overlay::Usage => {}
    }
}

/// How wide a list overlay is on a screen of this width: the screen less 24 columns, at
/// least 60 and at most 120, and never wider than the screen less its own two margin
/// columns.
///
/// Answered on its own because the switcher needs the width before it has the rows: the
/// rows truncate to the box's inner width, and the row count then decides the height. The
/// width does not depend on the rows, so the two passes cannot disagree.
///
/// The screen bound is applied last on purpose. Interface spec 5.1's "never narrower than
/// the sidebar" is already carried by the 60-column floor, and clamping up to 38 after the
/// screen bound would put the box outside a screen narrower than 40 columns, where
/// `Boxed::render` indexes past the buffer rather than clipping.
pub fn list_overlay_width(screen: Rect) -> u16 {
    screen
        .width
        .saturating_sub(OVERLAY_MARGIN)
        .clamp(LIST_MIN_WIDTH, LIST_MAX_WIDTH)
        .min(screen.width.saturating_sub(2))
}

/// The rectangle a list overlay takes: `list_overlay_width` wide, centred, three rows from
/// the top, and at least 16 rows tall before it fits `lines` up to the screen less six
/// (interface spec 12.13).
///
/// `lines` is what `box_lines` asked for, so the footer's row is already in it: the footer is
/// drawn inside the border (MUX-16), and this rectangle is the whole overlay.
pub fn list_overlay_area(screen: Rect, lines: u16) -> Rect {
    let width = list_overlay_width(screen);
    let max_height = screen.height.saturating_sub(6).max(3);
    let min_height = LIST_MIN_HEIGHT.min(max_height);
    let height = lines
        .saturating_add(2)
        .clamp(min_height, max_height)
        // A screen too short for the box it asked for gets a shorter box rather than one
        // drawn past the bottom row: `Boxed::render` indexes the buffer without checking.
        .min(screen.height.saturating_sub(OVERLAY_TOP));
    Rect::new(
        screen.x + screen.width.saturating_sub(width) / 2,
        screen.y + OVERLAY_TOP.min(screen.height.saturating_sub(height + 1)),
        width,
        height,
    )
}

/// Paints `area` in the overlay's background, so nothing of the screen shows through.
pub fn clear(theme: &Theme, area: Rect, buf: &mut Buffer) {
    let ground = Style::default().bg(color(theme, Role::OverlayBackground));
    for y in area.y..area.y + area.height {
        for x in area.x..area.x + area.width {
            buf[(x, y)].reset();
            buf[(x, y)].set_style(ground);
        }
    }
}

/// The same box `frame` draws, at a rectangle the caller chose. Returns the inner area.
///
/// A list overlay calls `clear` instead and lets its `ListBox` draw the border, so the
/// switcher and the sidebar share one drawing of the Projects box. The name box and the
/// confirmation are not list boxes and take the whole thing.
pub fn frame_at(theme: &Theme, title: &str, area: Rect, buf: &mut Buffer) -> Rect {
    clear(theme, area, buf);
    Boxed {
        title,
        flag: None,
        focused: true,
    }
    .render(theme, area, buf)
}

/// Dims every cell outside `keep`, so the screen reads as being behind the overlay
/// (interface spec 7.1). Colour is not the only carrier: the overlay's border and its
/// cleared background already separate it.
///
/// Called after the overlay has drawn itself, so `keep` is what decides that the overlay is
/// not dimmed with the screen. Dimming first and relying on the overlay's own clear to undo
/// it would leave `keep` doing nothing that could be seen.
pub fn dim(buf: &mut Buffer, keep: &[Rect]) {
    for y in buf.area.y..buf.area.bottom() {
        for x in buf.area.x..buf.area.right() {
            if keep.iter().any(|r| r.contains((x, y).into())) {
                continue;
            }
            buf[(x, y)].modifier.insert(Modifier::DIM);
        }
    }
}

/// `⏎ open · / filter · ? help · esc close`, rendered from the configured `[keys.list]`
/// bindings (principle 3). While `/` is being typed it becomes `Filter › text▮  esc clear`
/// (interface spec 12.10); a pill replaces both until it clears.
///
/// It lives here rather than in one overlay because it is the overlay frame's row: the
/// switcher draws it and M3's agents overlay draws the same one (roadmap 5.9).
///
/// `area` is the row `list_box::footer_area` gave, which is the box's last inner row with the
/// side pad already taken off both ends, so nothing here pads again. The overlay cleared its
/// whole rectangle before the box drew, this row with it, so nothing here clears either.
///
/// No input reaches the degenerate-area guard below, so no test pins it and removing it
/// breaks nothing today: `footer_area` answers `None` for every rectangle too small to draw
/// in. It is defence for the callers that do not go through it.
pub fn footer(input: &RenderInput, hints: &[(&str, &str)], area: Rect, buf: &mut Buffer) {
    if area.height == 0 || area.width == 0 || area.y >= buf.area.bottom() {
        return;
    }
    let theme = input.theme;
    let base = Style::default().bg(color(theme, Role::OverlayBackground));
    let y = area.y;
    let x = area.x;
    let last_x = area.x + area.width.saturating_sub(1);
    let width = area.width as usize;
    let key_style = base.fg(color(theme, Role::HintKey));
    let word_style = base.fg(color(theme, Role::FaintText));
    let sep_style = base.fg(color(theme, Role::Separator));
    if let Some(pill) = &input.view.pill {
        let style = base
            .fg(color(theme, Role::OnPill))
            .bg(color(
                theme,
                if pill.ok {
                    Role::PillOk
                } else {
                    Role::PillError
                },
            ))
            .add_modifier(Modifier::BOLD);
        put_within(
            buf,
            x,
            y,
            last_x,
            &truncate_with_ellipsis(&pill.text, width),
            style,
        );
        return;
    }
    // The switcher's field is open from the moment the switcher is (decision record 0059), so
    // a field nobody has typed into yet would hide the start-up note for good. It gives the
    // row to the note until the first letter, and that letter is a key in a box, which clears
    // the note, so the field is on the screen by the time it holds anything.
    let quick = input.view.overlay == Some(Overlay::Switcher);
    let note_first =
        quick && input.view.filter.is_empty() && crate::render::note_line(input.notes).is_some();
    if input.view.filtering && !note_first {
        // `esc clear` is spelled out rather than looked up: no action clears the filter, so
        // there is no binding to read. Task 14 gives Esc that meaning while `/` is open.
        let mut cx = put_within(buf, x, y, last_x, "Filter › ", word_style);
        cx = put_within(
            buf,
            cx,
            y,
            last_x,
            &input.view.filter,
            base.fg(color(theme, Role::Text)),
        );
        cx = put_within(
            buf,
            cx,
            y,
            last_x,
            " ",
            base.add_modifier(Modifier::REVERSED),
        );
        if !quick {
            put_within(buf, cx, y, last_x, "  esc clear", word_style);
            return;
        }
        // The switcher's field is a quick switch (decision record 0059), and its keys are
        // spelled in `input::quick_key` rather than read from a table, so they are spelled
        // here too. Esc says what it does now: it clears what was typed, and closes the
        // switcher once there is nothing to clear.
        let esc = match input.view.filter.is_empty() {
            true => "close",
            false => "clear",
        };
        cx = put_within(buf, cx, y, last_x, "  ", word_style);
        for (i, (k, label)) in [("⏎", "open"), ("tab", "actions"), ("esc", esc)]
            .into_iter()
            .enumerate()
        {
            if i > 0 {
                cx = put_within(buf, cx, y, last_x, HINT_SEP, sep_style);
            }
            cx = put_within(buf, cx, y, last_x, k, key_style);
            cx = put_within(buf, cx, y, last_x, &format!(" {label}"), word_style);
        }
        return;
    }
    // What the start-up prune took away, over the keys: the keys are the same on every frame
    // and the note is on this one only. Under the pill and under the filter, which are both
    // answers to something the reader just did, where a note is about what happened before
    // they arrived.
    //
    // The note under the filter is reachable, and Task 21's note here said it was not: it
    // reasoned that typing `/` is a key in a box and clears the notes, which is true of the
    // key and not of the operation. `list.filter` over the API opens the field without a key
    // and the note is still standing. `sidebar::hint_row` answers this the same way, which it
    // did not before Task 20 - it had the note over the filter, so the two surfaces disagreed
    // while both comments said they agreed.
    if let Some(note) = crate::render::note_line(input.notes) {
        put_within(
            buf,
            x,
            y,
            last_x,
            &truncate_with_ellipsis(&note, width),
            base.fg(color(theme, Role::Text)),
        );
        return;
    }
    let mut cx = x;
    for (action, label) in hints {
        // A key the reader has rebound to nothing drops out of the row rather than naming a
        // key that does nothing (principle 3).
        let Some(k) = input.keymap.list_key_for(action) else {
            continue;
        };
        let text = format!(" {label}");
        // The separator belongs to the hint after it, so a hint too wide for what is left
        // takes its separator with it and the row never ends on a dangling ` · `. `cx > x`
        // and not "this is not the first hint": a first hint whose key is unbound draws
        // nothing, and counting instead would open the row with a separator.
        let sep_width = if cx > x { display_width(HINT_SEP) } else { 0 };
        // Whole hints only, and `break` rather than `continue`: `hints` is in the order the
        // reader should see them, so keeping a narrower later one over an earlier one would
        // reorder the row.
        if sep_width + display_width(&k) + display_width(&text) > (last_x + 1 - cx) as usize {
            break;
        }
        if sep_width > 0 {
            cx = put_within(buf, cx, y, last_x, HINT_SEP, sep_style);
        }
        cx = put_within(buf, cx, y, last_x, &k, key_style);
        cx = put_within(buf, cx, y, last_x, &text, word_style);
    }
}

/// The centred box every overlay draws into (roadmap 5.1): `width` by `height` cells,
/// clamped to the workpanel, cleared to `base`, with a focused `Boxed` titled `title`. Returns
/// the inner area. M2's switcher, name-workspace and confirmation overlays call this.
///
/// Centred over the workpanel, not over the whole screen. The top bar carries the tab row and
/// the clock and stays readable under every overlay, and a box centred over the screen puts its
/// own border on the pane box's border row whenever the two heights are close: `┌ ┌ Keys ─┐─┐`
/// on an 80x24 or 40x10 screen, which reads as one broken box rather than two boxes
/// (principle 14).
///
/// Clamped twice: to the wanted size less a margin, and then to the workpanel itself.
/// `Boxed::render` indexes the buffer by row without checking it, so an area one row past the
/// edge panics rather than clips, and a workpanel smaller than the smallest box gets no box at
/// all rather than one drawn outside itself.
pub fn frame(theme: &Theme, title: &str, width: u16, height: u16, buf: &mut Buffer) -> Rect {
    let area = centred_area(width, height, buf);
    if area.width == 0 || area.height == 0 {
        return area;
    }
    frame_at(theme, title, area, buf)
}

/// Where `frame` puts a `width` by `height` box, without drawing anything. Answered on its
/// own for the confirmation, which asks its question in the border in red (interface spec
/// 7.3): `Boxed` draws a title in the accent or in `overlay1` and in nothing else, so the
/// confirmation frames an empty title and writes the question into the border row itself,
/// which needs the outer rectangle rather than the inner one.
pub fn centred_area(width: u16, height: u16, buf: &Buffer) -> Rect {
    let screen = buf.area;
    // The whole width, sidebar or no sidebar: an overlay is the one thing on the screen the
    // keys go to, so it is centred on the screen and covers the sidebar like anything else.
    let workpanel = crate::render::workpanel_of(
        Size {
            cols: screen.width,
            rows: screen.height,
        },
        false,
    );
    let panel = Rect::new(
        screen.x + workpanel.x,
        screen.y + workpanel.y,
        workpanel.width,
        workpanel.height,
    );
    let width = width
        .min(panel.width.saturating_sub(4))
        .max(20)
        .min(panel.width);
    let height = height
        .min(panel.height.saturating_sub(2))
        .max(3)
        .min(panel.height);
    if width == 0 || height == 0 {
        return Rect::new(panel.x, panel.y, 0, 0);
    }
    Rect::new(
        panel.x + (panel.width - width) / 2,
        panel.y + (panel.height - height) / 2,
        width,
        height,
    )
}

/// `┌ Keys ┐`: the leader in bold blue over the modifier legend, then every `[keys.bindings]`
/// and `[keys.global]` line as `C-s |    pane.split right`, grouped under `projects`, `agents`
/// and `workpanel` by what the action's own name says it touches, then every `[keys.list]`
/// line under `in a list`, and `esc close`. Rendered from the loaded keymap, so a rebinding
/// shows here (principle 3).
///
/// The grouping reads the action string, not a table the config carries, so a custom action
/// with no `workspace.` or `agents.` prefix falls into `workpanel`: the catch-all a reader
/// missing from the other two groups checks first.
///
/// The `[keys.list]` block goes first when the reader's keys are in a box and last when they
/// are on a pane; see the comment on `in_a_box` below.
/// The keys of a collapsed row, as one label. Four arrows written out in full run past the
/// right edge of the box on a 60 column screen, and the first thing the ellipsis takes is the
/// step size at the end of the row, which is the only thing telling the two resize rows apart.
/// So a modifier every key in the group shares is written once: `C-S-Up/Down/Left/Right`. A
/// group whose keys do not share one is written out in full, which is longer but true.
fn joined_keys(group: &[&Binding]) -> String {
    let bare = |k: &KeyName| {
        KeyName {
            key: k.key,
            mods: Mods::empty(),
        }
        .to_string()
    };
    let mods = group[0].key.mods;
    if group.iter().any(|b| b.key.mods != mods) {
        let keys: Vec<String> = group.iter().map(|b| b.key.to_string()).collect();
        return keys.join("/");
    }
    let full = group[0].key.to_string();
    let prefix = full.strip_suffix(&bare(&group[0].key)).unwrap_or("");
    let keys: Vec<String> = group.iter().map(|b| bare(&b.key)).collect();
    format!("{prefix}{}", keys.join("/"))
}

/// The cell count of a `pane.resize <dir> <cells>` action, which is what the help overlay
/// groups the resize keys by. `None` for every other action, including a resize written with
/// the wrong number of arguments: that one is already a keymap warning, and the row it draws
/// should read as what the file says.
fn resize_step(action: &Action) -> Option<&str> {
    (action.method == "pane.resize" && action.args.len() == 2).then(|| action.args[1].as_str())
}

/// The three headings the Keys overlay groups `[keys.bindings]` and `[keys.global]` rows
/// under, in the order they are drawn: opening or renaming a project or workspace, opening
/// the agents overlay or an agent, then everything else on the workpanel. `sidebar.toggle` and
/// `client.detach` read as workpanel rather than projects: they act on the screen, not on a
/// project or a workspace. `agents.open` has its own heading because the overlay it opens is
/// its own answer to its own question, in both layouts (decision record 0033), and the
/// heading empties itself the day the binding does. `agent.focus #<n>` sits under it too,
/// since cmd and a number open agents (decision record 0065).
const HELP_GROUPS: [&str; 3] = ["projects", "agents", "workpanel"];

/// Which of `HELP_GROUPS` a row belongs in, decided from the action's own name so a
/// rebinding to a new action still lands somewhere sensible.
fn help_group(action: &str) -> usize {
    if action.starts_with("workspace.") || action == "switcher.open" {
        0
    } else if action.starts_with("agents.") || action.starts_with("agent.") {
        1
    } else {
        2
    }
}

/// One line of the Keys overlay, styled by what it is rather than by position, since the
/// leader and legend are the only lines at a fixed index and every group's header moves
/// with what the keymap and the reader's focus put before it.
#[derive(Clone, Copy)]
enum HelpLineKind {
    Leader,
    Legend,
    Header,
    Body,
}

/// `list_block`, its first line promoted to a header, matching the weight the `projects`,
/// `agents` and `workpanel` headers draw with.
fn help_list_block_lines(list_block: &[String]) -> Vec<(HelpLineKind, String)> {
    let mut out = Vec::with_capacity(list_block.len());
    if let Some((header, rest)) = list_block.split_first() {
        out.push((HelpLineKind::Header, header.clone()));
        out.extend(rest.iter().cloned().map(|s| (HelpLineKind::Body, s)));
    }
    out
}

/// The bindings with each run of one method over numbered targets in one row: `1` to `9` on
/// `tab.select 1` to `9` read `1-9` and `tab.select <n>`, and `D-1` to `D-9` on `agent.focus #1`
/// to `#9` read `D-1-9` and `agent.focus #<n>`. A number bound alone keeps its own row, because
/// `<n>` would then hide which one it is. Keys and actions as `(key, action)`.
fn collapse_numbered(bindings: Vec<(String, String)>) -> Vec<(String, String)> {
    // `agent.focus #3` is `("agent.focus", "#", 3)`; anything else is not numbered.
    fn numbered(action: &str) -> Option<(&str, &str, u32)> {
        let (method, arg) = action.split_once(' ')?;
        let (mark, digits) = match arg.strip_prefix('#') {
            Some(digits) => ("#", digits),
            None => ("", arg),
        };
        let n = digits
            .parse()
            .ok()
            .filter(|_| digits.bytes().all(|b| b.is_ascii_digit()))?;
        Some((method, mark, n))
    }
    // A run is a method and its mark, with the number and key of each binding in it.
    type Run = (String, String);
    let mut runs: Vec<(Run, Vec<(u32, String)>)> = Vec::new();
    let mut rest = Vec::new();
    for (key, action) in bindings {
        match numbered(&action) {
            Some((method, mark, n)) => {
                let run = (method.to_string(), mark.to_string());
                match runs.iter_mut().find(|(r, _)| r == &run) {
                    Some((_, keys)) => keys.push((n, key)),
                    None => runs.push((run, vec![(n, key)])),
                }
            }
            None => rest.push((key, action)),
        }
    }
    for ((method, mark), mut keys) in runs {
        keys.sort();
        if keys.len() == 1 {
            let (n, key) = keys.remove(0);
            rest.push((key, format!("{method} {mark}{n}")));
            continue;
        }
        let (first, last) = (&keys[0].1, &keys[keys.len() - 1].1);
        // `D-1` and `D-9` share `D-`, so the row reads `D-1-9`; bare digits read `1-9`.
        let shared = first
            .char_indices()
            .zip(last.chars())
            .take_while(|((_, a), b)| a == b)
            .last()
            .map(|((i, c), _)| i + c.len_utf8())
            .unwrap_or(0);
        let shared = first[..shared].trim_end_matches(|c: char| c.is_ascii_digit());
        let tail = |key: &str| key[shared.len()..].to_string();
        rest.push((
            format!("{shared}{}-{}", tail(first), tail(last)),
            format!("{method} {mark}<n>"),
        ));
    }
    rest
}

fn draw_help(input: &RenderInput, buf: &mut Buffer) {
    let km = input.keymap;
    // `[keys.list]`, the keys inside a box (interface spec 5.4). Built here and placed below,
    // because where it goes depends on where the reader is standing.
    let mut list_block: Vec<String> = Vec::new();
    if !km.list.is_empty() {
        list_block.push("in a list".into());
        let mut list: Vec<(String, String)> = km
            .list
            .iter()
            .map(|b| (b.key.to_string(), b.action.to_string()))
            .collect();
        list.sort_by(|a, b| a.1.cmp(&b.1));
        for (k, a) in list {
            list_block.push(format!("{k:<10} {a}"));
        }
    }
    // The table the reader's keys are in comes first, so a screen too short for all three
    // drops the tables they are not holding rather than the one they asked about. This
    // overlay truncates from the bottom on any screen under 45 rows, so the order is the
    // whole of the answer for most readers.
    //
    // One rule on both surfaces, and `RegionKind::is_box` is the line the model itself draws:
    // a box has its own `[keys.list]` table, `Overlay` is every modal that has none. So `?`
    // in the switcher and `?` in the sidebar's Projects box get the same answer, and `leader
    // ?` from a pane gets the other one. `api::client::help` keeps a box's region for this,
    // and `ClientView::focus_after_pop` names the switcher when it uncovers one, so a
    // switcher the reader came back to still reads as a box.
    let in_a_box = matches!(input.view.focus, Focus::Region(k) if k.is_box());
    // Sections other than the leader and the legend: the `[keys.list]` block where `in_a_box`
    // puts it, and the three grouped tables in between. Collected first and joined with one
    // blank line apiece, so an empty group (every reader ships with `agents.open` bound, but
    // a rebound-to-nothing config should not draw a header over no rows) draws nothing rather
    // than a heading with an empty table under it.
    let mut sections: Vec<Vec<(HelpLineKind, String)>> = Vec::new();
    if in_a_box && !list_block.is_empty() {
        sections.push(help_list_block_lines(&list_block));
    }
    // Collapse a run of numbered bindings, `tab.select 1` to `9` under the leader and
    // `agent.focus #1` to `#9` on `D-`, into one row each. Nine near-identical rows push the
    // globals and the footer past the bottom of the box on an 80x24 screen, and the row still
    // renders the configured keys (principle 3).
    let mut bindings = collapse_numbered(
        km.bindings
            .iter()
            .map(|b| (b.key.to_string(), b.action.to_string()))
            .collect(),
    );
    for (key, _) in &mut bindings {
        *key = format!("{} {key}", km.leader);
    }
    bindings.sort_by(|a, b| a.1.cmp(&b.1));
    // Collapse the resize bindings the same way, and for the same reason: four directions at
    // each of two step sizes is eight near-identical rows, which is more than a short screen
    // has to spare. Each step size gets one row naming its own keys. A step bound in a single
    // direction keeps its own row instead, because `<dir>` would then hide which direction it
    // is, where `<n>` above hides nothing.
    let mut numbered: Vec<(String, String)> = Vec::new();
    let mut steps: Vec<&str> = Vec::new();
    for b in &km.global {
        match resize_step(&b.action) {
            Some(cells) => {
                if !steps.contains(&cells) {
                    steps.push(cells);
                }
            }
            None => numbered.push((b.key.to_string(), b.action.to_string())),
        }
    }
    let mut globals = collapse_numbered(numbered);
    for cells in steps {
        let at_step: Vec<&Binding> = km
            .global
            .iter()
            .filter(|b| resize_step(&b.action) == Some(cells))
            .collect();
        let mut dirs: Vec<&str> = at_step.iter().map(|b| b.action.args[0].as_str()).collect();
        dirs.sort_unstable();
        dirs.dedup();
        if dirs.len() > 1 {
            globals.push((joined_keys(&at_step), format!("pane.resize <dir> {cells}")));
        } else {
            globals.extend(
                at_step
                    .iter()
                    .map(|b| (b.key.to_string(), b.action.to_string())),
            );
        }
    }
    globals.sort_by(|a, b| a.1.cmp(&b.1));
    // Grouped by what the action's own name says it touches (`help_group`), not left as one
    // alphabetised run: the switcher and the workspace actions read as `projects`, the agents
    // overlay reads as `agents`, and everything that acts on a pane, a tab or the screen itself
    // reads as `workpanel`, the catch-all a reader checks last.
    let mut groups: [Vec<(String, String)>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for (k, a) in bindings.into_iter().chain(globals) {
        groups[help_group(&a)].push((k, a));
    }
    for group in &mut groups {
        group.sort_by(|a, b| a.1.cmp(&b.1));
    }
    for (name, rows) in HELP_GROUPS.iter().zip(groups.iter()) {
        if rows.is_empty() {
            continue;
        }
        let mut section = vec![(HelpLineKind::Header, (*name).to_string())];
        section.extend(
            rows.iter()
                .map(|(k, a)| (HelpLineKind::Body, format!("{k:<10} {a}"))),
        );
        sections.push(section);
    }
    if !in_a_box && !list_block.is_empty() {
        sections.push(help_list_block_lines(&list_block));
    }
    // The leader and the legend for `C`, `S`, `M` and `D` sit above everything else and never
    // move: bold blue is the one weight nothing else in the box carries, so the leader reads
    // as the line to notice first, and the legend under it spells out the modifier every
    // other row is about to abbreviate.
    let mut lines: Vec<(HelpLineKind, String)> = vec![
        (HelpLineKind::Leader, format!("leader {}", km.leader)),
        (
            HelpLineKind::Legend,
            format!("C Ctrl{HINT_SEP}S Shift{HINT_SEP}M Alt{HINT_SEP}D Super"),
        ),
    ];
    for section in sections {
        lines.push((HelpLineKind::Body, String::new()));
        lines.extend(section);
    }
    lines.push((HelpLineKind::Body, String::new()));
    let theme = input.theme;
    let inner = frame(theme, "Keys", 60, lines.len() as u16 + 3, buf);
    if inner.width < 3 || inner.height == 0 {
        return;
    }
    // The footer owns the last inner row whatever else fits, so the overlay always shows the
    // way out of itself (principle 9). On a screen too short for every binding the list
    // truncates and says so; it never silently swallows `esc close`.
    let body_rows = inner.height.saturating_sub(1) as usize;
    let truncated = lines.len() > body_rows;
    let shown = if truncated {
        body_rows.saturating_sub(1)
    } else {
        lines.len()
    };
    let width = inner.width.saturating_sub(2) as usize;
    let last_x = inner.x + inner.width - 1;
    let ground = color(theme, Role::OverlayBackground);
    let text = Style::default().fg(color(theme, Role::Text)).bg(ground);
    let leader_style = text
        .fg(color(theme, Role::HintKey))
        .add_modifier(Modifier::BOLD);
    let legend_style = text.fg(color(theme, Role::SoftText));
    let header_style = text.add_modifier(Modifier::BOLD);
    for (i, (kind, line)) in lines.iter().take(shown).enumerate() {
        let style = match kind {
            HelpLineKind::Leader => leader_style,
            HelpLineKind::Legend => legend_style,
            HelpLineKind::Header => header_style,
            HelpLineKind::Body => text,
        };
        put_within(
            buf,
            inner.x + 1,
            inner.y + i as u16,
            last_x,
            &truncate_with_ellipsis(line, width),
            style,
        );
    }
    if truncated {
        let more = lines.len() - shown;
        let note = format!("{more} more, see domux.toml");
        let style = Style::default().fg(color(theme, Role::SoftText)).bg(ground);
        put_within(
            buf,
            inner.x + 1,
            inner.y + shown as u16,
            last_x,
            &truncate_with_ellipsis(&note, width),
            style,
        );
    }
    let footer = Style::default().fg(color(theme, Role::HintKey)).bg(ground);
    put_within(
        buf,
        inner.x + 1,
        inner.y + inner.height - 1,
        last_x,
        "esc close",
        footer,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::FactRegistry;
    use domux_core::keymap::Keymap;
    use domux_core::model::{ClientView, Model, Pill};
    use ratatui::style::Color;
    use std::collections::HashMap;

    fn view() -> ClientView {
        crate::testing::client_view()
    }

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, a)| (k.to_string(), a.to_string()))
            .collect()
    }

    /// One row for each run of numbered targets, keys and all, and a lone number keeps its
    /// own row (decision record 0064).
    #[test]
    fn numbered_bindings_collapse_into_one_row_per_run() {
        let mut leader: Vec<(String, String)> = (1..=9)
            .map(|n| (n.to_string(), format!("tab.select {n}")))
            .collect();
        leader.extend(pairs(&[("z", "pane.zoom")]));
        let mut got = collapse_numbered(leader);
        got.sort();
        assert_eq!(got, pairs(&[("1-9", "tab.select <n>"), ("z", "pane.zoom")]));
        let global: Vec<(String, String)> = (1..=9)
            .map(|n| (format!("D-{n}"), format!("agent.focus #{n}")))
            .collect();
        assert_eq!(
            collapse_numbered(global),
            pairs(&[("D-1-9", "agent.focus #<n>")])
        );
        assert_eq!(
            collapse_numbered(pairs(&[("g", "tab.select 2")])),
            pairs(&[("g", "tab.select 2")])
        );
    }

    /// Draws the footer for `view` into `area` of `buf`, leaving whatever else is in `buf`.
    fn footer_into(view: &ClientView, area: Rect, buf: &mut Buffer) {
        hints_into(
            view,
            &[("list.activate", "open"), ("focus.pane", "close")],
            area,
            buf,
        );
    }

    /// The same, for a test that needs hints of its own.
    fn hints_into(view: &ClientView, hints: &[(&str, &str)], area: Rect, buf: &mut Buffer) {
        let model = Model::new(1);
        let facts = FactRegistry::new();
        let panes = HashMap::new();
        let keymap = Keymap::defaults();
        let agents = crate::render::agents_box::AgentsView::empty(chrono::Local::now());
        let input = RenderInput {
            model: &model,
            facts: &facts,
            panes: &panes,
            agents: &agents,
            view,
            keymap: &keymap,
            now: chrono::Local::now(),
            config_error: None,
            hint: None,
            notes: &[],
            stay_awake: false,
            toast: None,
            navigator: false,
            theme: domux_core::theme::Theme::domux(),
            dim_unfocused: 0,
            links: &std::collections::HashMap::new(),
        };
        footer(&input, hints, area, buf);
    }

    fn line_of(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
    }

    /// A buffer with every cell holding `X`, so a draw that clears nothing is visible.
    fn filled(w: u16, h: u16) -> Buffer {
        let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
        for y in 0..h {
            for x in 0..w {
                buf[(x, y)].set_symbol("X");
            }
        }
        buf
    }

    fn screen(cols: u16, rows: u16) -> Rect {
        Rect::new(0, 0, cols, rows)
    }

    /// The width the interface spec's three cases give, read off the formula rather than
    /// through a frame: the screen less the margin, the 120 cap, and the 60 floor.
    #[test]
    fn a_list_overlay_is_the_screen_less_the_margin_between_60_and_120_columns() {
        assert_eq!(list_overlay_width(screen(80, 24)), 60, "the floor holds");
        assert_eq!(
            list_overlay_width(screen(100, 24)),
            76,
            "the margin decides"
        );
        assert_eq!(list_overlay_width(screen(200, 50)), 120, "the cap holds");
        assert_eq!(
            list_overlay_width(screen(60, 12)),
            58,
            "a screen with no room for the floor keeps its own two columns"
        );
    }

    /// The box, footer and all, stays inside the screen at every size, including screens too
    /// small to draw on at all.
    ///
    /// Down to 1x1 rather than down to the 40x10 minimum, because this is a pure function and
    /// the two bounds that hold the invariant on a tiny screen - the top pulled up, and the
    /// height cut to what is left under it - are each redundant above the minimum. Swept only
    /// over usable screens, either one could be deleted and the sweep stayed green; the
    /// screens where each is the one doing the work are the ones `compose` refuses to draw.
    /// `Boxed::render` indexes the buffer without checking, so a rectangle past the edge is a
    /// panic and not a clipped box.
    #[test]
    fn a_list_overlay_stays_inside_any_screen() {
        for cols in [1u16, 2, 3, 20, 39, 40, 41, 60, 80, 119, 120, 200, 400] {
            for rows in [1u16, 2, 3, 4, 5, 9, 10, 11, 12, 24, 25, 50, 200] {
                for lines in [0u16, 1, 3, 5, 20, 100, u16::MAX] {
                    let s = screen(cols, rows);
                    let a = list_overlay_area(s, lines);
                    let what = format!("{cols}x{rows}, {lines} lines: {a:?}");
                    assert!(a.x + a.width <= cols, "past the right edge at {what}");
                    assert!(a.y + a.height <= rows, "past the bottom row at {what}");
                }
            }
        }
    }

    /// On every screen domux actually draws on, the box is centred, at least as wide as the
    /// sidebar, and tall enough to be a box.
    #[test]
    fn a_list_overlay_is_centred_and_never_narrower_than_the_sidebar() {
        for cols in [crate::render::MIN_COLS, 41, 60, 80, 119, 120, 200, 400] {
            for rows in [crate::render::MIN_ROWS, 11, 12, 24, 25, 50, 200] {
                for lines in [0u16, 1, 3, 5, 20, 100, u16::MAX] {
                    let a = list_overlay_area(screen(cols, rows), lines);
                    let what = format!("{cols}x{rows}, {lines} lines: {a:?}");
                    assert!(
                        a.width >= domux_core::model::SIDEBAR_WIDTH,
                        "narrower than the sidebar at {what}"
                    );
                    assert!(a.height >= 3, "shorter than a box at {what}");
                    let right_margin = cols - (a.x + a.width);
                    assert!(
                        a.x.abs_diff(right_margin) <= 1,
                        "not centred at {what}: {} left, {right_margin} right",
                        a.x
                    );
                }
            }
        }
    }

    /// The screen is a rectangle and not a size, so the box lands inside it wherever it
    /// starts. `compose` builds its buffer at the origin and is the only caller today, so
    /// this is the one fixture that can tell an area measured from the screen from one
    /// measured from 0,0. Tasks 15, 16 and 18 are the next callers.
    #[test]
    fn a_list_overlay_sits_inside_the_screen_it_was_given_wherever_that_starts() {
        let moved = list_overlay_area(Rect::new(7, 2, 80, 24), 3);
        let at_origin = list_overlay_area(screen(80, 24), 3);
        assert_eq!(moved.width, at_origin.width);
        assert_eq!(moved.height, at_origin.height);
        assert_eq!(moved.x, at_origin.x + 7);
        assert_eq!(moved.y, at_origin.y + 2);
    }

    /// The height keeps its floor, follows the rows above it, and stops when the screen runs
    /// out.
    #[test]
    fn a_list_overlay_keeps_its_minimum_then_grows_up_to_the_screen_less_six() {
        assert_eq!(list_overlay_area(screen(80, 24), 0).height, 16);
        assert_eq!(list_overlay_area(screen(80, 24), 3).height, 16);
        assert_eq!(list_overlay_area(screen(80, 24), 16).height, 18);
        assert_eq!(
            list_overlay_area(screen(80, 24), 40).height,
            18,
            "24 - 6, so six rows of screen stay readable behind it"
        );
        assert_eq!(
            list_overlay_area(screen(80, 24), 0).y,
            OVERLAY_TOP,
            "three rows from the top"
        );
    }

    /// The box lands where it was told inside a bigger buffer, and writes nothing outside
    /// itself. Both halves matter: a box drawn in the right place that overruns its bounds
    /// has the same symptom as one drawn in the wrong place.
    #[test]
    fn frame_at_draws_at_its_rectangle_and_clears_only_that() {
        let mut buf = filled(20, 6);
        let inner = frame_at(
            domux_core::theme::Theme::domux(),
            "T",
            Rect::new(4, 1, 10, 3),
            &mut buf,
        );
        assert_eq!(inner, Rect::new(5, 2, 8, 1));
        assert_eq!(line_of(&buf, 0), "X".repeat(20));
        assert_eq!(line_of(&buf, 1), "XXXX┌ T ─────┐XXXXXX");
        assert_eq!(
            line_of(&buf, 2),
            "XXXX│        │XXXXXX",
            "the inside is cleared, not left holding what was under it"
        );
        assert_eq!(line_of(&buf, 3), "XXXX└────────┘XXXXXX");
        assert_eq!(line_of(&buf, 4), "X".repeat(20));
        assert_eq!(
            buf[(4, 2)].bg,
            Color::Rgb(0x1e, 0x1e, 0x2e),
            "and it is cleared to base"
        );
    }

    /// Everything outside `keep` is dimmed and nothing inside it is, and the text is left
    /// where it was: dimming is an attribute over the screen, not a repaint of it.
    #[test]
    fn dim_marks_everything_outside_what_it_was_told_to_keep() {
        let mut buf = filled(6, 3);
        dim(&mut buf, &[Rect::new(2, 1, 2, 1)]);
        for (x, y, want) in [
            (0u16, 0u16, true),
            (2, 0, true),
            (1, 1, true),
            (2, 1, false),
            (3, 1, false),
            (4, 1, true),
            // The screen's last column, which is the one a sweep stopping one short of the
            // right edge would leave bright under the overlay.
            (5, 1, true),
            (2, 2, true),
        ] {
            assert_eq!(
                buf[(x, y)].modifier.contains(Modifier::DIM),
                want,
                "at {x},{y}"
            );
            assert_eq!(buf[(x, y)].symbol(), "X", "at {x},{y}");
        }
    }

    /// The footer draws from the first column it was given and touches nothing outside its
    /// own row and columns. It clears nothing: the row is inside the overlay's box now
    /// (MUX-16), and the overlay cleared its whole rectangle before the box drew.
    #[test]
    fn the_footer_draws_from_its_first_column_and_touches_nothing_else() {
        let mut buf = filled(30, 3);
        footer_into(&view(), Rect::new(4, 1, 20, 1), &mut buf);
        assert_eq!(line_of(&buf, 0), "X".repeat(30));
        assert_eq!(line_of(&buf, 1), "XXXX⏎ open · esc closeXXXXXXXX");
        assert_eq!(line_of(&buf, 2), "X".repeat(30));
        // The separator is the row's quietest colour, under both the key and the word, so a
        // reader's eye lands on the keys. Nothing else here reads a style off the footer.
        assert_eq!(buf[(11, 1)].symbol(), "·");
        assert_eq!(buf[(11, 1)].fg, Color::Rgb(0x45, 0x47, 0x5a));
        assert_eq!(
            buf[(10, 1)].fg,
            Color::Rgb(0x45, 0x47, 0x5a),
            "and its spaces with it"
        );
    }

    /// A hint the row has no room for ends the row: the hints are in the order the reader
    /// should see them, so a later one that would fit is dropped with it rather than moving
    /// up into the gap.
    ///
    /// The middle hint is the widest, which is what separates the two. `HINTS` in the
    /// switcher happens to end with its widest, `esc close`, so its own footer draws the
    /// same row either way; `footer` is public and takes whatever hints it is given, and
    /// `[keys.list]` decides how wide each one is.
    ///
    /// 17 cells of room: `⏎ open` is 6, ` · esc close` is 12 and does not fit, ` · ? help`
    /// is 9 and would.
    #[test]
    fn the_footer_stops_at_the_first_hint_that_does_not_fit_rather_than_keeping_a_later_one() {
        let mut buf = filled(20, 1);
        hints_into(
            &view(),
            &[
                ("list.activate", "open"),
                ("focus.pane", "close"),
                ("help", "help"),
            ],
            Rect::new(0, 0, 17, 1),
            &mut buf,
        );
        assert_eq!(line_of(&buf, 0), "⏎ openXXXXXXXXXXXXXX");
    }

    /// A hint that does not fit the row is dropped whole, with its separator, rather than
    /// cut in half or left as a dangling ` · ` at the end of the row.
    #[test]
    fn the_footer_drops_a_hint_that_does_not_fit_instead_of_cutting_it() {
        let mut buf = filled(30, 1);
        footer_into(&view(), Rect::new(4, 0, 10, 1), &mut buf);
        assert_eq!(line_of(&buf, 0), "XXXX⏎ openXXXXXXXXXXXXXXXXXXXX");
    }

    /// Every column the footer was given is the footer's, its last one included. The padding
    /// is `list_box::footer_area`'s, taken off before the row gets here (MUX-16), so a footer
    /// that kept a cell of its own would stand a column in from the rows above it.
    ///
    /// `⏎ open · esc close` is 18 cells, so 18 columns is the narrowest row that holds it and
    /// 17 drops the last hint. One cell either way, and both cases are needed: a footer that
    /// still measured to one short of its last column would drop the hint at 18.
    #[test]
    fn the_footer_uses_every_column_it_was_given() {
        let mut wide = filled(18, 1);
        footer_into(&view(), Rect::new(0, 0, 18, 1), &mut wide);
        assert_eq!(line_of(&wide, 0), "⏎ open · esc close");
        let mut narrow = filled(17, 1);
        footer_into(&view(), Rect::new(0, 0, 17, 1), &mut narrow);
        assert_eq!(line_of(&narrow, 0), "⏎ openXXXXXXXXXXX");
    }

    /// While `/` is being typed the footer is the filter and the way to clear it
    /// (interface spec 12.10), and the caret is drawn at the end of the text.
    #[test]
    fn the_footer_shows_the_filter_while_one_is_being_typed() {
        let mut v = view();
        v.filtering = true;
        v.filter = "auth".into();
        let mut buf = filled(40, 1);
        footer_into(&v, Rect::new(0, 0, 40, 1), &mut buf);
        assert_eq!(line_of(&buf, 0), "Filter › auth   esc clearXXXXXXXXXXXXXXX");
        assert!(
            buf[(13, 0)].modifier.contains(Modifier::REVERSED),
            "the caret is the cell after the text"
        );
    }

    /// A result displaces the keys until it clears (interface spec 7.3 and 12.12), and it
    /// is cut to the row rather than running past it.
    #[test]
    fn a_pill_takes_the_footer_while_it_is_showing() {
        let mut v = view();
        v.pill = Some(Pill {
            text: "w".repeat(40),
            ok: false,
            at: String::new(),
        });
        let mut buf = filled(20, 1);
        footer_into(&v, Rect::new(0, 0, 20, 1), &mut buf);
        assert_eq!(line_of(&buf, 0), format!("{}…", "w".repeat(19)));
        assert_eq!(
            buf[(0, 0)].bg,
            Color::Rgb(0xf3, 0x8b, 0xa8),
            "red because it was refused"
        );
        v.pill.as_mut().unwrap().ok = true;
        let mut buf = filled(20, 1);
        footer_into(&v, Rect::new(0, 0, 20, 1), &mut buf);
        assert_eq!(buf[(0, 0)].bg, Color::Rgb(0xa6, 0xe3, 0xa1));
    }
}
