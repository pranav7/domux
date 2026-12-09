//! Composes one client's frame: the top bar over the tab's pane boxes, or, when the sidebar
//! is open, the sidebar beside them with the tab row on top of them (interface spec 4.2).

pub mod agents_box;
pub mod agents_overlay;
pub mod boxed;
pub mod confirm;
pub mod dim;
pub mod list_box;
pub mod name_box;
pub mod overlay;
pub mod pane_box;
pub mod projects_box;
pub mod shimmer;
pub mod sidebar;
pub mod switcher;
pub mod tab_row;
pub mod theme;
pub mod toast;
pub mod top_bar;

use ratatui::layout::Rect;

pub fn to_rect(r: domux_core::model::Rect) -> Rect {
    Rect::new(r.x, r.y, r.width, r.height)
}

use crate::client::Hint;
use crate::pane::PaneRuntime;
use crate::render::boxed::Boxed;
use crate::render::pane_box::{cursor_position, render_grid};
use chrono::{DateTime, Local};
use domux_core::config::ConfigError;
use domux_core::ids::PaneId;
use domux_core::ids::TabId;
use domux_core::keymap::Keymap;
use domux_core::machine::LinkState;
use domux_core::model::layout::solve;
use domux_core::model::{ClientView, Focus, Model, Overlay, RowTarget, SIDEBAR_WIDTH};
use domux_core::proto::CursorState;
use domux_term::{Emulator, Size};
use ratatui::buffer::Buffer;
use std::collections::HashMap;

/// Under this the screen shows its size and the size it needs (principle 6).
pub const MIN_COLS: u16 = 40;
pub const MIN_ROWS: u16 = 10;

pub struct RenderInput<'a> {
    pub model: &'a Model,
    /// What domux observed about each workspace. The Projects box reads a branch and a pull
    /// request from here; a fact that did not arrive draws as absent, never as a guess
    /// (principle 4).
    pub facts: &'a crate::facts::FactRegistry,
    pub panes: &'a HashMap<PaneId, PaneRuntime>,
    /// Every agent this frame draws, in sort order, with its place, its recap and this
    /// frame's glyph and word already resolved. The Agents box reads nothing else, so the
    /// sidebar and the agents overlay cannot disagree about what an agent is doing.
    pub agents: &'a agents_box::AgentsView,
    pub view: &'a ClientView,
    pub keymap: &'a Keymap,
    pub now: DateTime<Local>,
    pub config_error: Option<&'a ConfigError>,
    /// One line for the clock's place. Its kind is what decides where it sits in the right
    /// end's priority order, so the whole hint is passed rather than its text: see
    /// `top_bar::right_end`.
    pub hint: Option<&'a Hint>,
    /// What the start-up prune took away, for the switcher's footer and the sidebar's hint
    /// row. Empty in every frame after the reader's first key in a box. See `note_line`.
    pub notes: &'a [String],
    /// Whether domux is holding this machine awake, which is what the dot at the right end
    /// says (decision 0029).
    pub stay_awake: bool,
    /// The line in the corner, while one is standing. One for the server, so every attached
    /// client draws the same one.
    pub toast: Option<&'a crate::toast::Toast>,
    /// `[navigator] enabled`: one box holding projects, workspaces and the agents running in
    /// them, in the sidebar and in the switcher (decision record 0030). Off draws the two
    /// boxes, and goes when that key does. The agents overlay is under `leader a` either way
    /// (decision record 0033).
    pub navigator: bool,
    /// This client's colours, painted from the chosen theme and this client's terminal.
    pub theme: &'a domux_core::theme::Theme,
    /// `[terminal] dim_unfocused`: the percentage to mix inactive pane and sidebar content
    /// toward the terminal's background (decision record 0064). 0 is off.
    pub dim_unfocused: u8,
    /// Where each machine's link stands, by host. A machine with no entry has not been tried since
    /// the server started (decision 0069).
    pub links: &'a HashMap<String, LinkState>,
}

/// Whether `machine`, a project's or an agent's, names a machine whose link is not live. A machine
/// with no state yet is not live, so its rows are dimmed from the first frame; a project of this
/// machine never is (decision 0069).
pub fn machine_down(links: &HashMap<String, LinkState>, machine: Option<&str>) -> bool {
    machine.is_some_and(|host| links.get(host) != Some(&LinkState::Live))
}

/// The one line a list of notes prints as, or `None` when there is nothing to say.
///
/// One function for both rows: the footer and the hint row draw it in their own widths and
/// their own styles, but a note cannot read one way in the switcher and another in the
/// sidebar. Two prunes join with the separator the hint rows already use, so a start that
/// took two records away says both rather than the first and a count.
pub fn note_line(notes: &[String]) -> Option<String> {
    if notes.is_empty() {
        return None;
    }
    Some(notes.join(" · "))
}

impl<'a> RenderInput<'a> {
    /// The pane the keys go to, or `None` when they go to a prompt, an overlay or nothing.
    ///
    /// `Focus::Pane`'s own payload is deliberately not read. `Core::focused_pane` is what
    /// decides where a key actually goes, and it discards the payload and answers `tab.focused`,
    /// so `tab.focused` is the pane with the keys and the focus variant only says whether a pane
    /// has them at all. A renderer reading the payload instead could offer one pane's mode keys
    /// while another pane was taking them. If M2 gives clients independent focus, the payload
    /// becomes the answer in `Core::focused_pane` first and this follows it - one question, one
    /// implementation, in that order.
    pub fn focused_pane(&self) -> Option<&'a PaneId> {
        match self.view.focus {
            Focus::Pane(_) => Some(&self.model.tab(&self.view.tab)?.focused),
            Focus::Region(_) => None,
        }
    }

    /// The row the Projects box or the Navigator marks with its fill, or `None` when the
    /// cursor is somewhere else and the box should mark the workspace this client is in.
    ///
    /// One question asked in one place, because the sidebar and the switcher draw the same
    /// list and a fill on different rows would be two answers to it.
    pub fn list_cursor(&self) -> Option<&str> {
        match self.navigator {
            true => self.view.navigator_cursor.as_ref().map(|c| c.as_str()),
            false => self.view.projects_cursor.as_ref().map(|w| w.as_str()),
        }
    }

    /// Whether the row the Projects box or the Navigator has its cursor on belongs to a machine
    /// whose link is not live. Enter there connects to the machine (`api::machine::connect_if_down`),
    /// so the hint row says `connect` rather than `open`.
    pub fn cursor_on_down_machine(&self) -> bool {
        let workspace_machine = |w: &domux_core::ids::WorkspaceId| {
            self.model
                .project_of_workspace(w)
                .and_then(|p| p.machine.as_deref())
        };
        let machine = match self.navigator {
            true => match self.view.navigator_cursor.as_ref() {
                Some(RowTarget::Workspace(w)) => workspace_machine(w),
                Some(RowTarget::Agent(a)) => self.model.agent(a).and_then(|a| a.machine.as_deref()),
                None => None,
            },
            false => self
                .view
                .projects_cursor
                .as_ref()
                .and_then(workspace_machine),
        };
        machine_down(self.links, machine)
    }

    /// The step that dims a machine whose link is not live, over any dimming the region already
    /// has: `dim_unfocused`, or its default when that is off, so a down machine still reads as
    /// down with the unfocused dimming turned off (decision 0069).
    pub fn machine_dim(&self) -> dim::Dim<'a> {
        let percent = match self.dim_unfocused {
            0 => domux_core::config::DIM_UNFOCUSED,
            percent => percent,
        };
        dim::Dim {
            percent,
            colors: &self.view.caps.colors,
        }
    }

    /// The first visible line of that box, beside `list_cursor`.
    pub fn list_scroll(&self) -> u16 {
        match self.navigator {
            true => self.view.navigator_scroll,
            false => self.view.projects_scroll,
        }
    }
}

/// The panes' rectangle on a screen of `size`, with or without the sidebar beside it.
///
/// With the sidebar, the workpanel starts on the sidebar's last column, so the sidebar's right
/// border and the first pane's left border are one line (decision record 0064). It took the
/// column after a blank one until MUX-60 (interface spec 12.18).
pub fn workpanel_of(size: Size, sidebar: bool) -> domux_core::model::Rect {
    let x = if sidebar {
        SIDEBAR_WIDTH - domux_core::model::layout::SHARED
    } else {
        0
    };
    domux_core::model::Rect {
        x,
        y: 1,
        width: size.cols.saturating_sub(x),
        height: size.rows.saturating_sub(1),
    }
}

/// The columns the tab row takes over the workpanel while the sidebar is shown, from its first
/// to one past its last. It starts one column in, after the line the sidebar and the panes
/// share, so a tab never sits on the sidebar's corner. The drawing and the pointer both ask
/// here.
pub fn workpanel_row_span(view: &ClientView) -> (u16, u16) {
    let area = workpanel_area(view);
    let right = area.x + area.width;
    (
        (area.x + domux_core::model::layout::SHARED).min(right),
        right,
    )
}

/// One client's workpanel: under the top bar when the sidebar is hidden, right of the
/// sidebar and under the tab row when it is shown.
pub fn workpanel_area(view: &ClientView) -> domux_core::model::Rect {
    workpanel_of(view.size, view.sidebar_visible())
}

/// One client's whole screen: the top bar over the tab's pane boxes.
pub fn compose(input: &RenderInput) -> (Buffer, Option<CursorState>) {
    let size = input.view.size;
    let mut buf = Buffer::empty(Rect::new(0, 0, size.cols, size.rows));
    if size.cols < MIN_COLS || size.rows < MIN_ROWS {
        let msg = format!(
            "Screen is {}x{}. domux needs at least {}x{}.",
            size.cols, size.rows, MIN_COLS, MIN_ROWS
        );
        // Wrapped, not clipped. The sentence is wider than any screen that reaches this
        // branch - it is 43 cells and the branch is only taken below 40 columns - so a
        // single row would show two thirds of it and drop the size the screen has to reach,
        // which is the one fact the reader is here for (principle 9).
        let style = ratatui::style::Style::default()
            .fg(theme::color(input.theme, domux_core::theme::Role::Text));
        for (y, line) in domux_core::text::wrap_to_width(&msg, size.cols as usize)
            .iter()
            .zip(0..size.rows)
            .map(|(line, y)| (y, line))
        {
            boxed::put(&mut buf, 0, y, line, style);
        }
        return (buf, None);
    }
    // With the sidebar shown there is no full-width top bar: the tab row sits on the panes
    // with the right end's pieces at its end (interface spec 4.2).
    if input.view.sidebar_visible() {
        sidebar::draw(input, &mut buf);
        tab_row::draw_workpanel_row(input, &mut buf);
    } else {
        top_bar::draw(input, &mut buf);
    }
    let cursor = draw_panes(input, &mut buf);
    // Over the panes and under the overlays: a toast reports something that happened
    // elsewhere, so it never covers the box the reader is working in (principle 2).
    toast::draw(input, &mut buf);
    overlay::draw(input, &mut buf);
    // An overlay other than the prompt covers the pane the cursor is in, so the outer terminal
    // hides the cursor rather than blinking it under the box: the overlay is the one visible
    // focus target (principle 2). The prompt draws its own caret in the tab cell.
    let cursor = match &input.view.overlay {
        None | Some(Overlay::Prompt(_)) => cursor,
        Some(_) => None,
    };
    (buf, cursor)
}

/// What one screen cell belongs to (decision 0014). `compose` draws these; the pointer routes
/// to them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hit {
    /// A cell inside a pane's box, with the cell of that pane's own grid under it. A cell on the
    /// box's rule clamps to the nearest cell inside it, so the border belongs to the pane it
    /// draws rather than to nothing.
    Pane { pane: PaneId, row: u16, col: u16 },
    /// A tab's cell in the tab row.
    Tab(domux_core::ids::TabId),
    /// The `+` at the end of the tab row.
    NewTab,
    /// A workspace's row in the sidebar's Projects box.
    Workspace(domux_core::ids::WorkspaceId),
    /// An agent's row in the Navigator, under its workspace.
    Agent(domux_core::ids::AgentId),
}

/// What the cell at `column`, `row` of this client's screen belongs to, or `None` for a cell
/// that acts on nothing: the chrome's own rules and marks, unused space, the size notice, or
/// anything under an open overlay.
///
/// The arms are `compose`'s arms in `compose`'s order, and each one asks the module that draws
/// that region. Nothing here measures anything itself: a second measurement is how the cell a
/// reader clicks stops being the cell they see.
pub fn hit_at(input: &RenderInput, column: u16, row: u16) -> Option<Hit> {
    let size = input.view.size;
    if size.cols < MIN_COLS || size.rows < MIN_ROWS {
        // The size notice covers the screen, and it names a size to reach rather than offering
        // anything to act on.
        return None;
    }
    // An open overlay owns the screen: what is under it is not what the reader is pointing at
    // (principle 2). The switcher's own rows answer a click when the overlay does.
    if input.view.overlay.is_some() {
        return None;
    }
    if input.view.sidebar_visible() {
        // Row 0 is the bar across the whole screen, over the sidebar too (decision record
        // 0067), and only its tabs act on a click.
        if row == 0 {
            let (left, right) = workpanel_row_span(input.view);
            let tabs = top_bar::tab_row_of(input)?;
            return tab_hit(
                input,
                top_bar::tab_target_at(input, &tabs, left, right, column),
            );
        }
        let sidebar = sidebar::sidebar_area(size);
        if column < sidebar.right() {
            return sidebar::row_target_at(input, row).map(|target| match target {
                RowTarget::Workspace(workspace) => Hit::Workspace(workspace),
                RowTarget::Agent(agent) => Hit::Agent(agent),
            });
        }
    } else if row == 0 {
        return tab_hit(input, top_bar::bar_tab_hit(input, column));
    }
    pane_hit(input, column, row)
}

/// A tab target as the tab it names. The row carries indices, because that is what it draws
/// from; every handler takes an id.
fn tab_hit(input: &RenderInput, target: Option<tab_row::TabTarget>) -> Option<Hit> {
    match target? {
        tab_row::TabTarget::Plus => Some(Hit::NewTab),
        tab_row::TabTarget::Tab(i) => {
            let ws = input.model.workspace(&input.view.workspace)?;
            ws.tabs.get(i).map(|t| Hit::Tab(t.id.clone()))
        }
    }
}

/// The pane whose box holds the cell, and the cell of its own grid under it.
fn pane_hit(input: &RenderInput, column: u16, row: u16) -> Option<Hit> {
    let (pane, rect) = pane_boxes(input)?.into_iter().find(|(_, rect)| {
        column >= rect.x && column < rect.right() && row >= rect.y && row < rect.bottom()
    })?;
    let (row, col) = grid_cell(rect, column, row)?;
    Some(Hit::Pane { pane, row, col })
}

/// The cell of `pane`'s own grid nearest the screen cell, or `None` when this client draws no
/// box for that pane. A cell outside the box clamps to the box's nearest edge, as a cell on its
/// rule does, which is where a drag that has left the pane is reported to its program
/// (decision 0044).
pub fn cell_in_pane(
    input: &RenderInput,
    pane: &PaneId,
    column: u16,
    row: u16,
) -> Option<(u16, u16)> {
    if !draws_panes(input.view) {
        return None;
    }
    let (_, rect) = pane_boxes(input)?.into_iter().find(|(p, _)| p == pane)?;
    grid_cell(rect, column, row)
}

/// How far the screen row lies past the rows of `pane`'s grid: negative above them, positive
/// below them and 0 on them, or `None` when this client draws no box for that pane. A drag held
/// past a pane's edge scrolls it this way (MUX-56).
pub fn rows_past_pane(input: &RenderInput, pane: &PaneId, row: u16) -> Option<i32> {
    if !draws_panes(input.view) {
        return None;
    }
    let (_, rect) = pane_boxes(input)?.into_iter().find(|(p, _)| p == pane)?;
    let inner = boxed::Boxed::inner_of(to_rect(rect));
    if inner.height == 0 {
        return None;
    }
    let row = i32::from(row);
    let (top, bottom) = (i32::from(inner.y), i32::from(inner.bottom()) - 1);
    Some(if row < top {
        row - top
    } else if row > bottom {
        row - bottom
    } else {
        0
    })
}

/// Every pane box on this client's tab, on the rectangle `draw_panes` lays the boxes out on.
fn pane_boxes(input: &RenderInput) -> Option<Vec<(PaneId, domux_core::model::Rect)>> {
    let tab = input.model.tab(&input.view.tab)?;
    let area = agreed_workpanel(input.model, &tab.id, input.view);
    Some(solve(&tab.layout, area, tab.zoomed.as_ref()))
}

/// The cell of a box's grid nearest a screen cell, in the inner area `draw_panes` draws the grid
/// in, or `None` for a box too small to hold one.
fn grid_cell(rect: domux_core::model::Rect, column: u16, row: u16) -> Option<(u16, u16)> {
    let inner = boxed::Boxed::inner_of(to_rect(rect));
    if inner.width == 0 || inner.height == 0 {
        return None;
    }
    Some((
        row.clamp(inner.y, inner.bottom() - 1) - inner.y,
        column.clamp(inner.x, inner.right() - 1) - inner.x,
    ))
}

/// Whether this client draws pane boxes at all. A screen under the minimum shows only the
/// size notice, so it has no claim on a pane box or its PTY.
fn draws_panes(view: &ClientView) -> bool {
    view.size.cols >= MIN_COLS && view.size.rows >= MIN_ROWS
}

/// The workpanel of the client on `tab` that was used last, among the clients that draw
/// panes, or `None` when no client draws it (decision 0062).
///
/// Only the width and the height are agreed on. Where the rectangle sits is each client's
/// own business: two clients that disagree about the sidebar draw the same boxes at
/// different columns. A larger screen leaves the rest blank, and a smaller one shows the
/// boxes cut off at its edge until it is used and the panes take its size.
pub fn latest_among(model: &Model, tab: &TabId) -> Option<domux_core::model::Rect> {
    model
        .clients
        .iter()
        .filter(|view| &view.tab == tab && draws_panes(view))
        .max_by_key(|view| view.last_active_seq)
        .map(workpanel_area)
}

/// The workpanel every client on `tab` agrees on when no particular client is asking: the
/// size a PTY on that tab takes.
///
/// When no client draws the tab, `fallback` shapes it, raised to at least the minimum: a
/// caller without a current pane size gets a sane size rather than the tiny notice screen.
/// The fallback is not an upper bound on the clients - a client wider than it still draws
/// its own width - so it never shrinks a pane that something is actually drawing.
pub fn tab_workpanel(model: &Model, tab: &TabId, fallback: Size) -> domux_core::model::Rect {
    latest_among(model, tab).unwrap_or_else(|| {
        workpanel_of(
            Size {
                cols: fallback.cols.max(MIN_COLS),
                rows: fallback.rows.max(MIN_ROWS),
            },
            false,
        )
    })
}

/// The size of the program's own screen inside a pane box at `rect`.
///
/// The one place a layout rectangle has the box's chrome taken off it. `draw_panes` draws to
/// it, `pane_hit` finds the cell under the pointer with it, `Core::sync_pane_sizes` resizes a
/// running PTY to it and `Core::provisional_size` spawns one at it, so a pane is the same size
/// however it got there. A second answer is how the rows a program is given stop being the
/// rows drawn for it.
pub fn pane_screen(rect: domux_core::model::Rect) -> Size {
    Size {
        cols: rect.width.saturating_sub(2).max(1),
        rows: rect.height.saturating_sub(2).max(1),
    }
}

/// The rectangle every client on `tab` agrees on, at `view`'s own position.
///
/// It can reach past `view`'s own screen, when the client used last is larger, so
/// `draw_panes` clips what it draws to the buffer rather than trusting the rectangle to fit.
pub fn agreed_workpanel(model: &Model, tab: &TabId, view: &ClientView) -> domux_core::model::Rect {
    let here = workpanel_area(view);
    let mut area = latest_among(model, tab).unwrap_or(here);
    area.x = here.x;
    area.y = here.y;
    area
}

/// Draws the tab's pane boxes on the agreed workpanel, cut off at the edge of this client's
/// own screen when the client used last is larger.
///
/// `Boxed::render` and `render_grid` index the buffer without checking their area against
/// it, so an area past its edge would panic rather than clip. A workpanel that does not fit
/// is drawn on a buffer large enough to hold it, and only the cells of this screen are
/// copied back. The cursor is kept only when it lands on this screen.
pub(crate) fn draw_panes(input: &RenderInput, buf: &mut Buffer) -> Option<CursorState> {
    let tab = input.model.tab(&input.view.tab)?;
    let area = agreed_workpanel(input.model, &tab.id, input.view);
    let right = area.x.saturating_add(area.width);
    let bottom = area.y.saturating_add(area.height);
    if right <= buf.area.right() && bottom <= buf.area.bottom() {
        return draw_boxes(input, tab, area, buf);
    }
    let mut whole = Buffer::empty(Rect::new(
        0,
        0,
        right.max(buf.area.right()),
        bottom.max(buf.area.bottom()),
    ));
    whole.merge(buf);
    let cursor = draw_boxes(input, tab, area, &mut whole);
    for y in buf.area.top()..buf.area.bottom() {
        for x in buf.area.left()..buf.area.right() {
            buf[(x, y)] = whole[(x, y)].clone();
        }
    }
    cursor.filter(|c| {
        buf.area
            .contains(ratatui::layout::Position { x: c.x, y: c.y })
    })
}

/// Draws the boxes in three passes, so that boxes sharing a line meet rather than cover each
/// other (decision record 0064): every border, the focused pane's last so its accent wins the
/// lines it shares; then every title and flag, which sit on the top border and must not be
/// covered by a neighbour's border drawn after them; then the grids, each inside its own box.
///
/// The panes other than the tab's focused one are then mixed towards the terminal's
/// background, so the pane in front reads at full strength. The tab's focused pane is never
/// dimmed, even while the keys are in the sidebar, so opening the Navigator does not grey the
/// whole workpanel.
fn draw_boxes(
    input: &RenderInput,
    tab: &domux_core::model::Tab,
    area: domux_core::model::Rect,
    buf: &mut Buffer,
) -> Option<CursorState> {
    let focused_pane = input.focused_pane();
    // A machine whose link is not live keeps its last screen, one dimming step past the rest; the
    // border keeps its colours, because the focus did not move (decision 0069).
    let down = machine_down(
        input.links,
        input
            .model
            .workspace_of_tab(&tab.id)
            .and_then(|w| input.model.project_of_workspace(&w.id))
            .and_then(|p| p.machine.as_deref()),
    );
    let mut boxes: Vec<_> = solve(&tab.layout, area, tab.zoomed.as_ref())
        .into_iter()
        .filter_map(|(pane_id, rect)| {
            let pane = input.model.pane(&pane_id)?;
            let runtime = input.panes.get(&pane_id);
            let focused = focused_pane == Some(&pane_id);
            let zoomed = tab.zoomed.as_ref() == Some(&pane_id);
            let copy = runtime.and_then(|r| r.copy.as_ref());
            let exited = runtime.and_then(|r| r.exited);
            // The rows copy mode may walk, which is not the same question as how many rows
            // the emulator is holding: see `copy_mode::history`.
            let history = runtime.map(crate::copy_mode::history).unwrap_or(0);
            let flag_text = flag(zoomed, copy.map(|c| c.offset), exited, history);
            let title = pane.command.clone().unwrap_or_default();
            Some((pane_id, to_rect(rect), runtime, focused, title, flag_text))
        })
        .collect();
    // A stable sort, so the panes keep reading order among themselves.
    boxes.sort_by_key(|(_, _, _, focused, _, _)| *focused);
    for (_, rect, _, focused, title, flag) in &boxes {
        Boxed {
            title,
            flag: flag.as_deref(),
            focused: *focused,
        }
        .border(input.theme, *rect, buf, true);
    }
    let mut cursor = None;
    for (pane_id, rect, runtime, focused, title, flag) in &boxes {
        let inner = Boxed {
            title,
            flag: flag.as_deref(),
            focused: *focused,
        }
        .labels(input.theme, *rect, buf);
        let Some(rt) = runtime else {
            continue;
        };
        let copy = rt.copy.as_ref();
        let history = crate::copy_mode::history(rt);
        let selection = copy.and_then(|c| c.selection_at(history));
        render_grid(&rt.grid, selection.as_ref(), inner, buf);
        if pane_id != &tab.focused {
            dim::dim(buf, inner, input.dim_unfocused, &input.view.caps.colors);
        }
        if down {
            input.machine_dim().apply(buf, inner);
        }
        if *focused {
            let c = match copy {
                Some(c) => domux_term::Cursor {
                    row: c.cursor.0,
                    col: c.cursor.1,
                    visible: true,
                    shape: domux_term::CursorShape::Block,
                    blink: false,
                },
                None => rt.emulator.cursor(),
            };
            cursor = cursor_position(inner, &c).map(|p| CursorState {
                x: p.x,
                y: p.y,
                shape: c.shape,
                blink: c.blink,
            });
        }
    }
    cursor
}

/// The right-end flag: `copy`, `copy 120/3400`, `zoomed`, `exited 0`, joined with ` · `.
fn flag(
    zoomed: bool,
    copy_offset: Option<usize>,
    exited: Option<Option<i32>>,
    scrollback: usize,
) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(offset) = copy_offset {
        parts.push(if offset == 0 {
            "copy".to_string()
        } else {
            format!("copy {offset}/{scrollback}")
        });
    }
    if let Some(status) = exited {
        parts.push(match status {
            Some(s) => format!("exited {s}"),
            None => "exited".to_string(),
        });
    }
    if zoomed {
        parts.push("zoomed".to_string());
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use domux_core::ids::ClientId;

    /// A client on `tab` with a screen of `cols` x `rows` and its remembered sidebar state.
    fn view(id: &str, tab: &str, cols: u16, rows: u16, sidebar_open: bool) -> ClientView {
        ClientView {
            id: ClientId(id.to_string()),
            size: Size { cols, rows },
            tab: TabId(tab.to_string()),
            sidebar_open,
            ..crate::testing::client_view()
        }
    }

    fn model_with(views: Vec<ClientView>) -> Model {
        let mut m = Model::new(1);
        m.clients = views;
        m
    }

    #[test]
    fn the_workpanel_starts_under_the_top_bar_and_keeps_the_full_width() {
        let area = workpanel_of(Size { cols: 80, rows: 24 }, false);
        assert_eq!((area.x, area.y), (0, 1));
        assert_eq!((area.width, area.height), (80, 23));
    }

    /// 38 columns of sidebar, the last of them shared with the panes, so the panes start at 37
    /// and a 120-column screen leaves them 83 (decision record 0064).
    #[test]
    fn the_sidebar_pushes_the_workpanel_to_its_own_last_column() {
        let area = workpanel_of(
            Size {
                cols: 120,
                rows: 24,
            },
            true,
        );
        assert_eq!((area.x, area.y), (37, 1));
        assert_eq!((area.width, area.height), (83, 23));
    }

    /// The tab row starts after the line the sidebar and the panes share, and with no sidebar
    /// there is no tab row over the panes to ask about.
    #[test]
    fn the_tab_row_starts_one_column_into_the_workpanel() {
        assert_eq!(
            workpanel_row_span(&view("c_0001", "t_0001", 120, 24, true)),
            (38, 120)
        );
    }

    /// A screen one row tall has no room under the top bar. `saturating_sub` gives an empty
    /// workpanel rather than wrapping to 65535 rows.
    #[test]
    fn a_screen_with_no_room_under_the_top_bar_gets_an_empty_workpanel() {
        let area = workpanel_of(Size { cols: 80, rows: 0 }, false);
        assert_eq!(area.height, 0);
    }

    /// Nothing narrower than the sidebar ever draws it, but the arithmetic must not wrap if
    /// a caller asks anyway.
    #[test]
    fn a_screen_narrower_than_the_sidebar_gets_an_empty_workpanel() {
        let area = workpanel_of(Size { cols: 10, rows: 24 }, true);
        assert_eq!(area.width, 0);
    }

    /// The remembered state alone does not draw the sidebar: the screen has to be wide
    /// enough too, and at 119 columns it is not (interface spec 12.1).
    #[test]
    fn a_view_takes_the_sidebar_rectangle_only_while_the_sidebar_is_visible() {
        assert_eq!(
            workpanel_area(&view("c_0001", "t_0001", 120, 24, true)).x,
            37
        );
        assert_eq!(
            workpanel_area(&view("c_0001", "t_0001", 119, 24, true)).x,
            0
        );
        assert_eq!(
            workpanel_area(&view("c_0001", "t_0001", 119, 24, true)).width,
            119,
            "the auto-hidden sidebar gives its columns back to the panes"
        );
        assert_eq!(
            workpanel_area(&view("c_0001", "t_0001", 120, 24, false)).x,
            0
        );
    }

    #[test]
    fn a_tab_no_client_draws_takes_the_fallback_raised_to_the_minimum() {
        let m = model_with(Vec::new());
        let area = tab_workpanel(&m, &TabId("t_0001".into()), Size { cols: 80, rows: 24 });
        assert_eq!((area.x, area.width, area.height), (0, 80, 23));
        let area = tab_workpanel(&m, &TabId("t_0001".into()), Size { cols: 4, rows: 2 });
        assert_eq!(
            (area.width, area.height),
            (40, 9),
            "raised to the 40x10 minimum, not adopted as a 4x2 screen"
        );
    }

    /// The fallback shapes the rectangle only when nothing draws the tab. A client wider
    /// than it keeps its own width, or every pane on a tab nobody asked about first would
    /// be squeezed to 80 columns.
    #[test]
    fn the_fallback_never_shrinks_a_tab_a_client_does_draw() {
        let m = model_with(vec![view("c_0001", "t_0001", 200, 50, false)]);
        let area = tab_workpanel(&m, &TabId("t_0001".into()), Size { cols: 80, rows: 24 });
        assert_eq!((area.width, area.height), (200, 49));
    }

    /// The client used last sizes the tab, larger or smaller than the others (decision 0062).
    #[test]
    fn the_client_used_last_on_the_tab_sizes_the_workpanel() {
        let mut m = model_with(vec![
            view("c_0001", "t_0001", 200, 50, false),
            view("c_0002", "t_0001", 100, 30, false),
        ]);
        m.touch_client(&ClientId("c_0002".into()));
        let area = tab_workpanel(&m, &TabId("t_0001".into()), Size { cols: 80, rows: 24 });
        assert_eq!(
            (area.width, area.height),
            (100, 29),
            "the smaller, used last"
        );
        m.touch_client(&ClientId("c_0001".into()));
        let area = tab_workpanel(&m, &TabId("t_0001".into()), Size { cols: 80, rows: 24 });
        assert_eq!(
            (area.width, area.height),
            (200, 49),
            "the larger, used last"
        );
    }

    /// A screen under the minimum shows only the size notice, so it draws no pane box and
    /// has no claim on one.
    #[test]
    fn a_client_too_small_to_draw_panes_does_not_size_them() {
        let m = model_with(vec![
            view("c_0001", "t_0001", 120, 40, false),
            view("c_0002", "t_0001", 20, 5, false),
        ]);
        let area = tab_workpanel(&m, &TabId("t_0001".into()), Size { cols: 80, rows: 24 });
        assert_eq!((area.width, area.height), (120, 39));
    }

    #[test]
    fn a_client_on_another_tab_does_not_size_this_one() {
        let m = model_with(vec![
            view("c_0001", "t_0001", 200, 50, false),
            view("c_0002", "t_0002", 41, 11, false),
        ]);
        let area = tab_workpanel(&m, &TabId("t_0001".into()), Size { cols: 80, rows: 24 });
        assert_eq!((area.width, area.height), (200, 49));
    }

    /// Two clients that disagree about the sidebar draw boxes of one size, each at its own
    /// columns: the wider screen leaves the rest blank rather than moving its boxes.
    #[test]
    fn the_agreed_workpanel_sits_at_the_asking_clients_own_columns() {
        let asking = view("c_0001", "t_0001", 120, 24, true);
        let other = view("c_0002", "t_0001", 200, 50, false);
        let mut m = model_with(vec![asking.clone(), other.clone()]);
        m.touch_client(&asking.id);
        let area = agreed_workpanel(&m, &TabId("t_0001".into()), &asking);
        assert_eq!((area.x, area.y), (37, 1), "this client's own position");
        assert_eq!(
            (area.width, area.height),
            (83, 23),
            "the size of the client used last"
        );
        let area = agreed_workpanel(&m, &TabId("t_0001".into()), &other);
        assert_eq!((area.x, area.width), (0, 83));
    }

    /// A client smaller than the one used last is given the larger rectangle, and
    /// `draw_panes` cuts it off at the edge of that client's own screen.
    #[test]
    fn the_agreed_workpanel_can_reach_past_a_smaller_clients_screen() {
        let m = model_with(vec![view("c_0001", "t_0001", 200, 50, false)]);
        let stranger = view("c_0009", "t_0001", 60, 20, false);
        let area = agreed_workpanel(&m, &TabId("t_0001".into()), &stranger);
        assert_eq!((area.width, area.height), (200, 49));
    }

    #[test]
    fn the_flag_reads_copy_then_exited_then_zoomed() {
        assert_eq!(flag(false, None, None, 0), None);
        assert_eq!(flag(true, None, None, 0).as_deref(), Some("zoomed"));
        assert_eq!(flag(false, Some(0), None, 3400).as_deref(), Some("copy"));
        assert_eq!(
            flag(false, Some(120), None, 3400).as_deref(),
            Some("copy 120/3400")
        );
        assert_eq!(
            flag(false, None, Some(Some(0)), 0).as_deref(),
            Some("exited 0")
        );
        assert_eq!(
            flag(false, None, Some(None), 0).as_deref(),
            Some("exited"),
            "a status that did not arrive is absent, never a guessed 0"
        );
        assert_eq!(
            flag(true, Some(120), Some(Some(1)), 3400).as_deref(),
            Some("copy 120/3400 · exited 1 · zoomed")
        );
    }
}
