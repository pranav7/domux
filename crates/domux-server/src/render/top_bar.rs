//! The full-width top bar: `project › workspace`, the tab row, `+`, and at the right end the
//! clock or whatever displaces it: prompt keys, copy mode keys, the leader indicator, a
//! client hint, the config error.

use crate::client::HintKind;
use crate::render::boxed::{put, put_within};
use crate::render::projects_box::{host_style, machine_label};
use crate::render::tab_row::{TabRow, TabTarget};
use crate::render::theme::color;
use crate::render::RenderInput;
use domux_core::ids::TabId;
use domux_core::machine::MACHINE_MARK;
use domux_core::model::{ConfirmKind, Focus, Overlay};
use domux_core::text::{display_width, sanitize_for_display, truncate_to_width};
use domux_core::theme::{Role, Theme};
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier, Style};

/// A run of text with one style, for the right end.
pub struct Piece {
    pub text: String,
    pub style: Style,
    /// The piece that gives up its cells first when the right end does not fit. At most one,
    /// and every piece after it keeps its cells whole: see `squeeze`.
    pub elastic: bool,
    /// A separator that exists only to join the elastic piece to the pieces after it. It has no
    /// meaning of its own, so when that piece is cut down to its mark this narrows to a space:
    /// ` · ` between a mark and an action reads as punctuation, not as elision.
    pub joiner: bool,
}

impl Piece {
    pub fn new(text: impl Into<String>, style: Style) -> Piece {
        Piece {
            text: text.into(),
            style,
            elastic: false,
            joiner: false,
        }
    }

    /// The separator between the elastic piece and what follows it. See `Piece::joiner`.
    pub fn joiner(text: impl Into<String>, style: Style) -> Piece {
        Piece {
            text: text.into(),
            style,
            elastic: false,
            joiner: true,
        }
    }

    /// A piece that is cut short so the pieces after it stay whole. The config error uses it:
    /// the message can be any length the file makes it, and the next action after it is the
    /// half of the notice the reader cannot act without (principle 9).
    pub fn elastic(text: impl Into<String>, style: Style) -> Piece {
        Piece {
            text: text.into(),
            style,
            elastic: true,
            joiner: false,
        }
    }
}

/// The cells an actionable right end keeps whatever the tab row wants: enough of the message
/// to read as a message, and the mark that says the rest was cut.
const RIGHT_FLOOR: usize = 8;

/// The stay awake dot, and the cells it keeps at the far right of the row: itself and the gap
/// before it.
///
/// It is not one of the right end's pieces. That list is a priority chain which shows one
/// thing at a time, so a dot inside it would be gone whenever the bar had anything to say,
/// which is a status light that cannot be trusted (decision 0029). It sits outside instead,
/// past the clock, and every frame draws it.
const DOT: &str = "●";
const DOT_CELLS: u16 = 2;

/// Where the row ends for everything but the dot.
fn before_the_dot(x_max: u16) -> u16 {
    x_max.saturating_sub(DOT_CELLS)
}

/// The dot, green while domux is holding this machine awake and grey while it is not.
///
/// Grey rather than absent: a light with no resting state teaches the reader nothing when it
/// is off, and leaves them looking for a mark that was never there.
fn draw_dot(input: &RenderInput, y: u16, x_max: u16, bg: Color, buf: &mut Buffer) {
    if x_max < DOT_CELLS {
        return;
    }
    let colour = color(
        input.theme,
        if input.stay_awake {
            Role::StayAwakeDotOn
        } else {
            Role::StayAwakeDotOff
        },
    );
    put(
        buf,
        x_max - DOT_CELLS,
        y,
        DOT,
        Style::default().fg(colour).bg(bg),
    );
}

pub fn draw(input: &RenderInput, buf: &mut Buffer) {
    // The buffer is the authority on how wide the bar may be, not the client's reported
    // size: the fill below indexes cells directly, so a width taken from anywhere else
    // would panic the moment the two disagreed.
    let area = buf.area;
    if area.height == 0 {
        return;
    }
    let y = area.y;
    let right_edge = area.x + area.width;
    let bg = color(input.theme, Role::TopBarBackground);
    for x in area.x..right_edge {
        buf[(x, y)].reset();
        buf[(x, y)].set_style(Style::default().bg(bg));
    }
    let last_x = right_edge.saturating_sub(1);
    let Some(x) = draw_location(input, area.x, y, last_x, bg, buf) else {
        return;
    };
    let Some(tabs) = tab_row_of(input) else {
        return;
    };
    draw_tabs_and_right(input, &tabs, x, y, right_edge, bg, buf);
}

/// `project › workspace`, the label the full-width bar opens with, as drawn in `width` cells.
/// `None` when this client's workspace is gone, which is when the bar draws nothing at all.
pub fn location_label(input: &RenderInput, width: usize) -> Option<String> {
    let parts = location_parts(input, Color::Reset, width)?;
    Some(parts.into_iter().map(|(text, _)| text).collect())
}

/// The location label as runs of text with their styles on `bg`, for `width` cells.
/// Everything is bold `text` but a machine's mark: its project names its host as its header in
/// the Navigator does, the globe in `dim_text` and the host in `soft_text` (decision 0069), and
/// shortens the same way, by `machine_label`. A local label is clipped at the edge as drawn.
fn location_parts(input: &RenderInput, bg: Color, width: usize) -> Option<Vec<(String, Style)>> {
    let ws = input.model.workspace(&input.view.workspace)?;
    let project = input.model.project_of_workspace(&ws.id);
    let name = project.map(|p| p.name.as_str()).unwrap_or("");
    let text = Style::default().fg(color(input.theme, Role::Text)).bg(bg);
    let bold = text.add_modifier(Modifier::BOLD);
    let place = (format!(" › {} ", ws.display_name()), bold);
    let Some(host) = project.and_then(|p| p.machine.as_deref()) else {
        return Some(vec![(format!(" {name}"), bold), place]);
    };
    Some(machine_location(input.theme, name, host, place, bg, width))
}

/// A machine place's label, ` name <globe> host › workspace `, in `width` cells: the host goes
/// first, then the workspace is cut, then the name is shortened, and the globe goes last.
fn machine_location(
    theme: &Theme,
    name: &str,
    host: &str,
    place: (String, Style),
    bg: Color,
    width: usize,
) -> Vec<(String, Style)> {
    let bold = Style::default()
        .fg(color(theme, Role::Text))
        .bg(bg)
        .add_modifier(Modifier::BOLD);
    let mark = Style::default().fg(color(theme, Role::DimText)).bg(bg);
    machine_label(
        (format!(" {name}"), bold),
        (format!(" {MACHINE_MARK}"), mark),
        (format!(" {host}"), host_style(theme).bg(bg)),
        vec![place],
        width,
    )
}

/// Draws the location label from `x`, clipped at `last_x`, and answers the column after it.
/// The full-width bar and the row on the panes both draw it here. `None` when this client's
/// workspace is gone.
pub fn draw_location(
    input: &RenderInput,
    x: u16,
    y: u16,
    last_x: u16,
    bg: Color,
    buf: &mut Buffer,
) -> Option<u16> {
    let mut x = x;
    let width = usize::from(last_x.saturating_add(1).saturating_sub(x));
    for (text, style) in location_parts(input, bg, width)? {
        x = put_within(buf, x, y, last_x, &text, style);
    }
    Some(x)
}

/// This client's tab row. The full-width bar draws it, the row on the panes draws it, and the
/// pointer measures it, all from here: three readings of which tab is current, or of which cell
/// carries the accent fill, could disagree.
pub fn tab_row_of(input: &RenderInput) -> Option<TabRow> {
    let ws = input.model.workspace(&input.view.workspace)?;
    let current = ws
        .tabs
        .iter()
        .position(|t| t.id == input.view.tab)
        .unwrap_or(0);
    let prompt = match &input.view.overlay {
        Some(Overlay::Prompt(p)) => Some(p),
        _ => None,
    };
    // Whether the keys go to a pane rather than to a prompt or an overlay. It decides which run
    // of cells is accent-filled: see `tab_row::cell_for`.
    let pane_focus = matches!(input.view.focus, Focus::Pane(_));
    Some(TabRow::new(
        input.theme,
        &ws.tabs,
        current,
        prompt,
        pane_focus,
    ))
}

/// What a click at `column` on the full-width bar's row acts on.
///
/// The tab row starts after the location label, so the label is measured by the rule `put`
/// draws it by: the graphemes it drops are the graphemes `sanitize_for_display` drops.
/// Clamped to the screen, because a label wider than the screen leaves the tab row no cells and
/// `put` stops at the edge.
pub fn bar_tab_hit(input: &RenderInput, column: u16) -> Option<TabTarget> {
    let right_edge = input.view.size.cols;
    let label = location_label(input, usize::from(right_edge))?;
    let start = display_width(&sanitize_for_display(&label));
    let x = start.min(right_edge as usize) as u16;
    tab_target_at(input, &tab_row_of(input)?, x, right_edge, column)
}

/// Shares the cells from `x` up to `x_max` between the tab row and the right end, and draws
/// both. The full-width top bar and the tab row on the panes call this, so the two place the
/// same pieces by the same rule rather than by two rules that can drift apart.
///
/// How they share it:
///
/// The last column is not part of it. An empty cell there keeps the row reading as a row
/// rather than as text pressed against the screen edge, so it comes off the top whichever of
/// the two would otherwise have reached it.
///
/// Of what is left, the tab row keeps enough for the current tab, which has to be visible on
/// every frame (principle 2), and one more cell is the gap that keeps the right end off the
/// tab row - taken out of the tab row's drawing budget below, so it is a blank cell whichever
/// of the two wins the arithmetic here.
/// The right end takes what it wants from the rest and elides into it rather than running
/// off the edge (principle 6) - and unless what it shows is the clock, it keeps a floor of
/// its own even when that leaves the tab row less than its own: a message the reader has to
/// act on gives way to a mark, never to nothing (principle 9).
pub fn draw_tabs_and_right(
    input: &RenderInput,
    tabs: &TabRow,
    x: u16,
    y: u16,
    x_max: u16,
    bg: Color,
    buf: &mut Buffer,
) {
    let end = right_end(input);
    let limit = before_the_dot(x_max);
    let (tabs_budget, right_x) = share(&end, tabs, x, limit);
    tabs.draw(input.theme, x, y, tabs_budget, bg, buf);
    draw_pieces(input.theme, end, right_x, y, limit, bg, buf);
    draw_dot(input, y, x_max, bg, buf);
}

/// How the run from `x` to `x_max` is shared: the cells the tab row draws in, and the column the
/// right end starts at.
///
/// The drawing asks, and so does the pointer: a click lands on the tab it looks like it lands on
/// only while the two measure the row by one budget.
fn share(end: &RightEnd, tabs: &TabRow, x: u16, x_max: u16) -> (usize, u16) {
    let room = x_max.saturating_sub(x).saturating_sub(1) as usize;
    let wanted: usize = end.pieces.iter().map(|p| display_width(&p.text)).sum();
    let floor = if end.actionable { RIGHT_FLOOR } else { 0 };
    let right = wanted
        .min(room.saturating_sub(tabs.floor() + 1))
        .max(floor.min(wanted).min(room));
    // One cell of the tab row's budget is the gap before the right end, left blank. The tab row
    // fills its budget to the last cell whenever it is cut, so without the gap its own cut mark
    // abuts the right end and the two read as one run of text - at the narrowest widths, two
    // elision marks running together (`indeed…… domux…`).
    let gap = usize::from(right > 0);
    (
        (room - right).saturating_sub(gap),
        x + (room - right) as u16,
    )
}

/// What a click at `at_x` on the tab row acts on, or `None` for a cell that acts on nothing.
pub fn tab_target_at(
    input: &RenderInput,
    tabs: &TabRow,
    x: u16,
    x_max: u16,
    at_x: u16,
) -> Option<TabTarget> {
    let (budget, _) = share(&right_end(input), tabs, x, before_the_dot(x_max));
    tabs.target_at(x, budget, at_x)
}

fn draw_pieces(
    theme: &Theme,
    end: RightEnd,
    x_min: u16,
    y: u16,
    x_max: u16,
    bg: Color,
    buf: &mut Buffer,
) {
    let room = x_max.saturating_sub(x_min).saturating_sub(1) as usize;
    let drawn = fit(theme, squeeze(end.pieces, room), room);
    // Flush to the right, on the width the pieces actually came back with rather than on the
    // cells reserved for them: an elastic piece can shrink below its reservation, and a notice
    // that floats short of the edge reads as a label dropped mid-bar rather than as the end of
    // the bar.
    let width: usize = drawn.iter().map(|p| display_width(&p.text)).sum();
    let last_x = x_max.saturating_sub(2);
    let mut cx = x_max
        .saturating_sub(1)
        .saturating_sub(width.min(u16::MAX as usize) as u16)
        .max(x_min);
    for p in drawn {
        cx = put_within(buf, cx, y, last_x, &p.text, p.style.bg(bg));
    }
}

/// Cuts the elastic piece short, if there is one, so the pieces after it keep their cells.
///
/// `fit` alone runs out of room from the left and drops whatever is still to come, which for the
/// config error is the `config reload` action - the one part of the notice the reader cannot act
/// without (principle 9). A message the file can make any length has to be the part that gives
/// way, not the answer to it.
///
/// The mark is written here rather than left to `fit`, because after this the pieces fit and
/// `fit` would hand them back untouched with nothing to say the message was cut.
fn squeeze(mut pieces: Vec<Piece>, room: usize) -> Vec<Piece> {
    let total: usize = pieces.iter().map(|p| display_width(&p.text)).sum();
    if total <= room {
        return pieces;
    }
    let Some(i) = pieces.iter().position(|p| p.elastic) else {
        return pieces;
    };
    let others = total - display_width(&pieces[i].text);
    // One cell of what is left over is the mark.
    let keep = room.saturating_sub(others).saturating_sub(1);
    if keep == 0 {
        // Not even one cell of its text survives. It becomes the mark rather than going: a
        // notice that shows only its next action reads as an offer rather than as an error,
        // and the mark keeps the piece's own style, so the alarm colour stays on the bar
        // (ruled 2026-09-07). Its joiner narrows to a space, because a right end that opens
        // with a bare ` · ` reads as a sentence with its subject cut off.
        pieces[i].text = "…".to_string();
        pieces[i].elastic = false;
        if let Some(j) = pieces.get_mut(i + 1).filter(|p| p.joiner) {
            j.text = " ".to_string();
        }
        return pieces;
    }
    pieces[i].text = format!("{}…", truncate_to_width(&pieces[i].text, keep));
    pieces
}

/// Fits the right end into `room` cells, cutting the piece the room runs out in and marking the
/// cut with `…`.
///
/// One cell of the room is the mark, and the mark is a piece of its own rather than part of the
/// cut piece's text. The cells can run out exactly on a piece boundary, and then nothing is cut
/// and `truncate_with_ellipsis` would hand back text it never touched - so the pieces after it
/// would be dropped with nothing to say so.
fn fit(theme: &Theme, pieces: Vec<Piece>, room: usize) -> Vec<Piece> {
    if pieces.iter().map(|p| display_width(&p.text)).sum::<usize>() <= room {
        return pieces;
    }
    if room == 0 {
        return Vec::new();
    }
    let mut left = room - 1;
    let mut out = Vec::new();
    // The mark continues the piece the room ran out in, so it takes that piece's style.
    let mut mark = Style::default().fg(color(theme, Role::FaintText));
    for p in pieces {
        let width = display_width(&p.text);
        mark = p.style;
        if width <= left {
            left -= width;
            out.push(p);
            continue;
        }
        if left > 0 {
            out.push(Piece::new(truncate_to_width(&p.text, left), p.style));
        }
        break;
    }
    out.push(Piece::new("…", mark));
    out
}

/// What the right end shows, and whether the reader has to act on it.
pub struct RightEnd {
    pub pieces: Vec<Piece>,
    /// Everything but the clock. The clock is decorative: it is the one thing on the bar that
    /// gives way whole and silently when the room runs short. Anything else keeps `RIGHT_FLOOR`
    /// cells and elides into them, so nothing the reader has to act on leaves the screen with
    /// no mark to say it was there (ruled 2026-09-07).
    pub actionable: bool,
}

impl RightEnd {
    /// Live keys, or a state that is waiting for an answer.
    fn actionable(pieces: Vec<Piece>) -> RightEnd {
        RightEnd {
            pieces,
            actionable: true,
        }
    }

    /// The clock, and nothing else.
    fn decorative(pieces: Vec<Piece>) -> RightEnd {
        RightEnd {
            pieces,
            actionable: false,
        }
    }
}

/// What the right end shows, in priority order: the prompt keys, the chord indicator, the copy
/// mode keys, an action hint, the config error, a system hint, then the clock.
///
/// The chord indicator comes before the copy mode keys because it answers the key just pressed:
/// the leader inside copy mode used to start a chord the bar did not show, so the next key had
/// a meaning the screen had not admitted to (principle 8).
/// How the tab row labels this tab: its number, and its name when it has one. The question
/// has to name the tab the reader is looking at, and the number is the only part of a tab
/// that is always on screen.
fn tab_label(input: &RenderInput, tab: &TabId) -> String {
    let Some(ws) = input.model.workspace(&input.view.workspace) else {
        return "this tab".into();
    };
    let Some(i) = ws.tabs.iter().position(|t| &t.id == tab) else {
        return "this tab".into();
    };
    match &ws.tabs[i].name {
        Some(name) => format!("tab {} {}", i + 1, name),
        None => format!("tab {}", i + 1),
    }
}

pub fn right_end(input: &RenderInput) -> RightEnd {
    let theme = input.theme;
    let key = Style::default().fg(color(theme, Role::HintKey));
    let word = Style::default().fg(color(theme, Role::FaintText));
    let sep = Style::default().fg(color(theme, Role::Separator));
    let dot = || Piece::new(" · ", sep);
    // The config error's separator joins its message to the action after it, so it narrows with
    // that message rather than outliving it: see `Piece::joiner`.
    let joining_dot = || Piece::joiner(" · ", sep);
    // A question the reader has to answer outranks everything else the bar could say: until
    // they answer it, no other key does what it normally does.
    if let Some(Overlay::Confirm(ConfirmKind::CloseTab(tab))) = &input.view.overlay {
        return RightEnd::actionable(vec![
            Piece::new(format!("close {}?", tab_label(input, tab)), word),
            dot(),
            Piece::new("y", key),
            Piece::new(" close", word),
            dot(),
            Piece::new("esc", key),
            Piece::new(" keep", word),
        ]);
    }
    if let Some(Overlay::Prompt(_)) = &input.view.overlay {
        return RightEnd::actionable(vec![
            Piece::new("⏎", key),
            Piece::new(" save", word),
            dot(),
            Piece::new("esc", key),
            Piece::new(" cancel", word),
            dot(),
            Piece::new("empty clears", word),
        ]);
    }
    if let Some(chord) = &input.view.chord {
        let mut pieces = vec![Piece::new(chord.leader.clone(), key)];
        // The help key as configured, not `?` (principle 3). It is a leader binding, so the
        // leader is stripped off the front: the indicator already shows it.
        if let Some(k) = input.keymap.key_for("help") {
            let after_leader = k
                .strip_prefix(&format!("{} ", chord.leader))
                .unwrap_or(k.as_str())
                .to_string();
            pieces.push(Piece::new("  ", word));
            pieces.push(Piece::new(after_leader, key));
            pieces.push(Piece::new(" keys", word));
        }
        return RightEnd::actionable(pieces);
    }
    if let Some(pieces) = crate::copy_mode::hint_pieces(input) {
        return RightEnd::actionable(pieces);
    }
    // An action hint is the answer to the key just pressed and is gone on the next one, so it
    // outranks every state the bar was already showing (principle 8).
    if let Some(hint) = input.hint.filter(|h| h.kind == HintKind::Action) {
        return RightEnd::actionable(vec![Piece::new(hint.text.clone(), word)]);
    }
    // The config error before the shell-failure notice (ruled 2026-09-07). It is the newer of
    // the two - the config in force is still the old one, because the last edit was rejected -
    // and it is a prerequisite for the other: `terminal.shell` cannot be set until the file
    // parses at all.
    if let Some(err) = input.config_error {
        // `err.to_string()` names the file and, when one arrived, the line: the notice says
        // where to look rather than repeating a line number the error may not have.
        return RightEnd::actionable(vec![
            Piece::elastic(
                err.to_string(),
                Style::default().fg(color(theme, Role::ConfigError)),
            ),
            joining_dot(),
            Piece::new(
                format!("{} config reload", domux_core::names::BIN_NAME),
                key,
            ),
        ]);
    }
    if let Some(hint) = input.hint {
        return RightEnd::actionable(vec![Piece::new(hint.text.clone(), word)]);
    }
    RightEnd::decorative(vec![Piece::new(
        input.now.format("%H:%M   %a %-d %b").to_string(),
        Style::default().fg(color(theme, Role::SoftText)),
    )])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(widths: &[usize]) -> Vec<Piece> {
        widths
            .iter()
            .map(|w| Piece::new("x".repeat(*w), Style::default()))
            .collect()
    }

    fn text(pieces: &[Piece]) -> String {
        pieces.iter().map(|p| p.text.as_str()).collect()
    }

    fn location(width: usize) -> String {
        let place = (" › main ".to_string(), Style::default());
        machine_location(
            Theme::domux(),
            "audrey",
            "devbox",
            place,
            Color::Reset,
            width,
        )
        .into_iter()
        .map(|(text, _)| text)
        .collect()
    }

    /// The bar's label for a machine place gives way as the Navigator's header does: the host
    /// first, then the workspace, then the name, and the globe last.
    #[test]
    fn a_narrow_bar_drops_the_host_then_shortens_and_keeps_the_globe_last() {
        assert_eq!(location(30), " audrey \u{f0ac} devbox › main ");
        assert_eq!(
            location(17),
            " audrey \u{f0ac} › main ",
            "the host goes first"
        );
        assert_eq!(location(12), " audrey \u{f0ac} ›…", "then the workspace");
        assert_eq!(location(8), " audr… \u{f0ac}", "then the name");
        assert_eq!(location(4), "\u{f0ac}", "the globe is the last to go");
        assert_eq!(location(0), "");
    }

    #[test]
    fn the_right_end_fits_untouched_when_the_room_is_enough() {
        assert_eq!(text(&fit(Theme::domux(), pieces(&[3, 5]), 8)), "xxxxxxxx");
        assert_eq!(text(&fit(Theme::domux(), pieces(&[3, 5]), 9)), "xxxxxxxx");
    }

    /// The cut that a piece-by-piece budget alone would let through silently: the room runs out
    /// exactly on a boundary, so no piece is ever truncated and the ellipsis never appears.
    #[test]
    fn the_right_end_marks_a_cut_that_falls_on_a_piece_boundary() {
        let out = fit(Theme::domux(), pieces(&[3, 5, 4]), 8);
        assert_eq!(text(&out), "xxxxxxx…");
        assert_eq!(display_width(&text(&out)), 8);
    }

    #[test]
    fn the_right_end_cuts_inside_the_piece_the_room_runs_out_in() {
        let out = fit(Theme::domux(), pieces(&[3, 9]), 8);
        assert_eq!(text(&out), "xxxxxxx…");
        let out = fit(Theme::domux(), pieces(&[12]), 4);
        assert_eq!(text(&out), "xxx…");
    }

    /// The config error's shape: a message that can be any length, then the next action. The
    /// message is what gives way, and the action arrives whole (principle 9).
    #[test]
    fn the_elastic_piece_gives_up_its_cells_so_the_pieces_after_it_stay_whole() {
        let notice = || {
            vec![
                Piece::elastic("domux.toml line 4: invalid string", Style::default()),
                Piece::new(" · ", Style::default()),
                Piece::new("domux config reload", Style::default()),
            ]
        };
        let out = fit(Theme::domux(), squeeze(notice(), 40), 40);
        assert_eq!(text(&out), "domux.toml line 4… · domux config reload");
        assert_eq!(display_width(&text(&out)), 40);
        // Room for everything: nothing is cut and no mark appears.
        let out = fit(Theme::domux(), squeeze(notice(), 60), 60);
        assert_eq!(
            text(&out),
            "domux.toml line 4: invalid string · domux config reload"
        );
    }

    /// Below the width the pieces after it need, there is nothing left to shorten the elastic
    /// piece to. It goes whole rather than leaving a lone `…`, and `fit` cuts what is left.
    #[test]
    fn an_elastic_piece_with_no_cells_left_for_it_becomes_its_mark_and_its_joiner_narrows() {
        let notice = || {
            vec![
                Piece::elastic("domux.toml line 4: invalid string", Style::default()),
                Piece::joiner(" · ", Style::default()),
                Piece::new("domux config reload", Style::default()),
            ]
        };
        // Not " · domux config rel…": a right end that opens with a bare separator reads as a
        // sentence with its subject cut off, and one that shows only the action reads as an
        // offer rather than as an error.
        let out = fit(Theme::domux(), squeeze(notice(), 20), 20);
        assert_eq!(text(&out), "… domux config relo…");
        assert_eq!(display_width(&text(&out)), 20);
        // The floor an actionable right end keeps. Both marks survive it.
        let out = fit(Theme::domux(), squeeze(notice(), RIGHT_FLOOR), RIGHT_FLOOR);
        assert_eq!(text(&out), "… domux…");
        assert_eq!(display_width(&text(&out)), RIGHT_FLOOR);
    }

    /// The mark keeps the message's style, not the action's, so the alarm colour stays on the
    /// bar after the words it belonged to are gone.
    #[test]
    fn the_mark_left_by_an_elided_message_keeps_the_message_style() {
        let red = Style::default().fg(Color::Rgb(0xf3, 0x8b, 0xa8));
        let notice = vec![
            Piece::elastic("domux.toml line 4: invalid string", red),
            Piece::joiner(" · ", Style::default()),
            Piece::new("domux config reload", Style::default()),
        ];
        let out = squeeze(notice, 20);
        assert_eq!(out[0].text, "…");
        assert_eq!(out[0].style, red);
        assert_eq!(out[1].text, " ");
    }

    /// Without an elastic piece the room still runs out from the left, so the right end that
    /// has no one part more important than another keeps behaving as it did.
    #[test]
    fn pieces_with_nothing_elastic_are_left_to_the_room_running_out() {
        assert_eq!(
            text(&fit(Theme::domux(), squeeze(pieces(&[3, 9]), 8), 8)),
            "xxxxxxx…"
        );
    }

    #[test]
    fn the_right_end_with_no_room_draws_nothing() {
        assert!(fit(Theme::domux(), pieces(&[9]), 0).is_empty());
        assert_eq!(text(&fit(Theme::domux(), pieces(&[9]), 1)), "…");
    }
}
