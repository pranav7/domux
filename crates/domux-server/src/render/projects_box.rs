//! The rows of the Projects box (interface spec section 5), built once and placed twice: in
//! the sidebar and in the switcher. The switcher asks for two extra lines because it has the
//! width; nothing else differs, so the two surfaces cannot drift apart.
//!
//! With `[navigator] enabled` it is the Navigator, and each workspace row is followed by the
//! agents running in that workspace (decision record 0030). The agent rows are
//! `render::agents_box`'s, so the row grammar is still written once.

use crate::facts::FactRegistry;
use crate::render::agents_box::{self, AgentsView, RowForm};
use crate::render::list_box::{best_match, filter_rows, needs_gap_between, ListRow};
use crate::render::machine_down;
use crate::render::theme::color;
use domux_core::facts::{Fact, FactKey, FactState, FACT_BRANCH, FACT_PR};
use domux_core::fuzzy::FIELD_SEPARATOR;
use domux_core::machine::{LinkState, MACHINE_MARK};
use domux_core::model::{Model, Project, Workspace, WorkspaceHandle};
use domux_core::text::{display_width, truncate_to_width, truncate_with_ellipsis};
use domux_core::theme::{Role, Theme};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use std::collections::HashMap;

pub const PROJECTS_TITLE: &str = "Projects";
/// The same box holding the agents too (decision record 0030).
pub const NAVIGATOR_TITLE: &str = "Navigator";

/// What the box calls itself. One list of two kinds of row is not a list of projects, and the
/// title is the first thing a reader reads.
pub fn title(navigator: bool) -> &'static str {
    match navigator {
        true => NAVIGATOR_TITLE,
        false => PROJECTS_TITLE,
    }
}

/// Between the branch, the pull request number and the title on line 2.
const SEP: &str = " · ";

/// How far a workspace sits in from its project header, on every line of the row.
///
/// The header is the only thing at the box's left edge, so the eye can find where one
/// project ends and the next begins without counting blank rows. It is two cells rather than
/// four because the sidebar has 34 cells of text and a branch line is the widest thing in the
/// box.
pub(crate) const INDENT: usize = 2;

/// The fewest cells worth spending on a pull request title. Under this the title is dropped
/// whole, because a title cut to one syllable and an ellipsis says less than the room it
/// takes (interface spec 5.6).
const MIN_TITLE_WIDTH: usize = 8;

/// What this surface has room for, and what it draws besides the rows' own text. `width` is the
/// box's inner width in cells.
#[derive(Debug, Clone, Copy)]
pub struct Extras<'a> {
    pub width: usize,
    /// The pull request's title after its number. The sidebar says no; the switcher says
    /// yes.
    ///
    /// It carried the tab list on its own line too, and does not any more: MUX-12 read that
    /// line as noise, and it was the reason almost every row in the switcher was two lines
    /// and so earned a blank row on both sides of it.
    pub wide: bool,
    /// Whether an agent row writes its number now: `ClientView::shows_agent_numbers` for the
    /// client drawn. True unless a surface says otherwise, because the rows are also built for
    /// their keys alone, and the number takes its cells either way (decision record 0065).
    pub numbers: bool,
    /// Where each machine's link stands, which dims the rows of a machine that is not live
    /// (decision 0069). `None` dims nothing: the rows are built for their keys alone.
    pub links: Option<&'a HashMap<String, LinkState>>,
}

impl<'a> Extras<'a> {
    pub fn compact(width: u16) -> Extras<'a> {
        Extras {
            width: width as usize,
            wide: false,
            numbers: true,
            links: None,
        }
    }

    pub fn switcher(width: u16) -> Extras<'a> {
        Extras {
            width: width as usize,
            wide: true,
            numbers: true,
            links: None,
        }
    }

    /// The same, writing the agents' numbers or not.
    pub fn with_numbers(self, numbers: bool) -> Extras<'a> {
        Extras { numbers, ..self }
    }

    /// The same, dimming the rows of each machine `links` does not have live.
    pub fn with_links(self, links: &'a HashMap<String, LinkState>) -> Extras<'a> {
        Extras {
            links: Some(links),
            ..self
        }
    }

    /// Whether the rows of `machine`, `None` for this one, are drawn dimmed.
    fn dims(&self, machine: Option<&str>) -> bool {
        self.links.is_some_and(|links| machine_down(links, machine))
    }
}

/// The rows and the index of the one that carries the fill.
pub struct Rows {
    pub rows: Vec<ListRow>,
    /// Where the fill goes, worked out from the key that styled the row (interface spec
    /// 5.3). One answer, so the band and the brightening cannot land on different rows.
    /// `None` when no key was given, or when the filter dropped the row it named.
    pub filled: Option<usize>,
}

/// Every row, in the order drawn: this machine's projects alphabetically (interface spec
/// 12.15), then each machine's, in order of host, under a row that names it and with the
/// projects moved in by `INDENT` (decisions 0072 and 0073), with `main` first inside each
/// project and then the slots by number. `filled` is the key of
/// the row that carries the fill, which is the cursor when focus is in the box and the current
/// workspace otherwise (5.3).
///
/// The blank rows say what belongs to what. One goes before each header, and under it only
/// where `needs_gap_between` asks for one, so a project's one-line slots read as one block
/// while a workspace with a branch or a pull request is parted from its neighbours on both
/// sides. The indent on the workspace rows says the same thing a second way, for a project
/// whose rows run past the top of the box.
///
/// `filter` is matched without case against the project name, the handle, the name, the
/// branch and the pull request number, each term of it fuzzily within one of them (decision
/// record 0060); a project whose workspaces all fail it disappears with its header.
///
/// Every project holds `main`, so no header here is left without rows under it. A machine with
/// no project has its row and, after a blank row, one line that says how to add one.
pub fn rows(
    theme: &Theme,
    model: &Model,
    facts: &FactRegistry,
    filter: &str,
    filled: Option<&str>,
    extras: Extras,
    agents: Option<&AgentsView>,
) -> Rows {
    let mut out: Vec<ListRow> = Vec::new();
    // The order `navigator_agents` numbers the agents in, so the numbers run down the box:
    // this machine's projects, then each machine's under its row (decision 0072).
    let projects = model.projects_in_order();
    for project in projects.iter().filter(|p| p.machine.is_none()) {
        if !out.is_empty() {
            out.push(ListRow::blank());
        }
        out.extend(project_rows(theme, project, facts, filled, extras, agents));
    }
    // Every machine the model has, and any a project names that it does not, so a project is
    // never left out of the box.
    let mut hosts: Vec<&str> = model
        .machines
        .iter()
        .map(|m| m.host.as_str())
        .chain(projects.iter().filter_map(|p| p.machine.as_deref()))
        .collect();
    hosts.sort();
    hosts.dedup();
    for host in hosts {
        if !out.is_empty() {
            out.push(ListRow::blank());
        }
        let dims = extras.dims(Some(host));
        let dim = |row: ListRow| if dims { row.dimmed() } else { row };
        out.push(dim(machine_row(theme, host, extras.width)));
        // A blank row parts the machine's row from the projects it leads.
        out.push(ListRow::blank());
        // The projects sit in under the machine's row, so the host starts in the cell their
        // names start in. Each row builds to the room it has left and then moves in.
        let inset = Extras {
            width: extras.width.saturating_sub(INDENT),
            ..extras
        };
        let mut first = true;
        for project in projects
            .iter()
            .filter(|p| p.machine.as_deref() == Some(host))
        {
            if !first {
                out.push(ListRow::blank());
            }
            first = false;
            out.extend(
                project_rows(theme, project, facts, filled, inset, agents)
                    .into_iter()
                    .map(indented_row),
            );
        }
        if first {
            out.push(dim(add_line(theme, host, extras.width)));
        }
    }
    // The box's own filter, not a second one here: `/` keeps the same rows in the sidebar,
    // in the switcher and in M3's Agents box because one function answers for all three.
    let rows = filter_rows(&out, filter);
    let filled = filled_index(&rows, filled);
    Rows { rows, filled }
}

/// One project's rows: its header, then each workspace with the agents running in it. Every
/// row of a machine that is not live is dimmed, where it always is (decision 0069).
fn project_rows(
    theme: &Theme,
    project: &Project,
    facts: &FactRegistry,
    filled: Option<&str>,
    extras: Extras,
    agents: Option<&AgentsView>,
) -> Vec<ListRow> {
    let dims = extras.dims(project.machine.as_deref());
    let dim = |row: ListRow| if dims { row.dimmed() } else { row };
    // No mark on the header: a machine's project sits under the row that names the machine
    // (decisions 0072 and 0073).
    let mut out = vec![dim(header(theme, &project.name, None, extras.width))];
    // No blank after the header, and none between two workspaces that each say one line.
    // `needs_gap_between` is the whole rule, and `filter_rows` rebuilds to the same one.
    let mut first = true;
    for w in project.workspaces.iter() {
        let row = dim(workspace_row(theme, project, w, facts, filled, extras));
        if !first
            && out
                .last()
                .is_some_and(|above| needs_gap_between(above, &row))
        {
            out.push(ListRow::blank());
        }
        first = false;
        out.push(row);
        // The agents running in this workspace, in the order they started. Nothing
        // reorders them, so a row does not move under the reader while a state changes
        // (decision record 0030). No blank between them: they are one block under the
        // workspace they belong to, and a gap would read as a second workspace.
        out.extend(agent_rows(theme, w, agents, extras).into_iter().map(dim));
    }
    out
}

/// `<globe> devbox ╌╌╌╌╌╌╌╌╌`: the row over a machine's projects (decision 0073). The globe, a
/// blank, the host and a blank sit on a chip in `machine_background`. The chip starts in the
/// blank cell the box keeps at its left edge, so the globe stands where a project header's name
/// does, and the dashed rule, in `Rule`, runs from it to the box's edge. The globe is in
/// `dim_text` and the host in `soft_text`, the roles a machine's mark takes everywhere else, and
/// nothing is bold. A box too narrow for all of it drops the rule, then shortens the host, then
/// drops it, and the globe is the last thing to go. It is never wider than `width`.
pub(crate) fn machine_row(theme: &Theme, host: &str, width: usize) -> ListRow {
    let ground = color(theme, Role::MachineBackground);
    let chip = Style::default().bg(ground);
    let globe = chip.fg(color(theme, Role::DimText));
    let mark = display_width(MACHINE_MARK);
    // The host's room, after the globe, the blank before it and the blank after it.
    let host = truncate_with_ellipsis(host, width.saturating_sub(mark + 2));
    let mut spans: Vec<Span<'static>> = Vec::new();
    // A host cut to nothing but its ellipsis says nothing, so it goes whole.
    if !host.is_empty() && host != "…" {
        let rule = width.saturating_sub(mark + 2 + display_width(&host) + 1);
        spans.push(Span::styled(MACHINE_MARK, globe));
        spans.push(Span::styled(" ", chip));
        spans.push(Span::styled(host, host_style(theme).bg(ground)));
        spans.push(Span::styled(" ", chip));
        if rule > 0 {
            spans.push(Span::raw(" "));
            spans.push(Span::styled(
                "╌".repeat(rule),
                Style::default().fg(color(theme, Role::Rule)),
            ));
        }
    } else if mark < width {
        spans.push(Span::styled(MACHINE_MARK, globe));
        spans.push(Span::styled(" ", chip));
    } else if mark == width {
        spans.push(Span::styled(MACHINE_MARK, globe));
    }
    ListRow::machine_row(vec![Line::from(spans)]).with_lead(chip)
}

/// The line under the row of a machine that holds no project: the command that adds one,
/// in the faint colour of the box's own empty state. It takes no cursor and never wraps.
fn add_line(theme: &Theme, host: &str, width: usize) -> ListRow {
    let text = format!("{} project add {host}:<path>", domux_core::names::BIN_NAME);
    let line = Line::from(Span::styled(
        truncate_with_ellipsis(&text, width.saturating_sub(INDENT)),
        Style::default().fg(color(theme, Role::FaintText)),
    ));
    ListRow::header(vec![indented(line)])
}

/// `rows`, with the fill on the cursor when there is one, and otherwise on the workspace this
/// client is in while the filter is empty and on the row the filter matches best once it is not
/// (decision records 0059 and 0060). The rows keep their order; only the fill moves.
///
/// Typing into the switcher's field clears the cursor, so the fill lands on the best match as
/// the letters arrive and Enter opens it, the way a quick switch does. A key that moves the
/// cursor sets it again. Every surface that draws the Projects box, and `api::list` that walks
/// it, asks here, so the fill the reader sees is the row Enter acts on.
///
/// Two passes when the best match is the answer, because the row's own styling depends on
/// whether it carries the fill and which row that is is only known once the filter has run.
#[allow(clippy::too_many_arguments)]
pub fn rows_at(
    theme: &Theme,
    model: &Model,
    facts: &FactRegistry,
    filter: &str,
    cursor: Option<&str>,
    workspace: &str,
    extras: Extras,
    agents: Option<&AgentsView>,
) -> Rows {
    let key = match cursor {
        Some(cursor) => cursor.to_string(),
        None if filter.trim().is_empty() => workspace.to_string(),
        None => {
            let unfilled = rows(theme, model, facts, filter, None, extras, agents);
            match best_match(&unfilled.rows, filter) {
                Some(key) => key.to_string(),
                // Nothing matches, so there is no row to fill.
                None => return unfilled,
            }
        }
    };
    rows(theme, model, facts, filter, Some(&key), extras, agents)
}

/// `AUDREY-APP ─────────`: the name in upper case, one space, a rule to the box's edge.
/// A name too long for the box is shortened like any other (interface spec 5.6), and the
/// rule then has nothing left to draw.
///
/// Where a machine's project is named on its own, as in the agents overlay, it reads
/// `AUDREY-APP <globe> devbox ───`: the globe, U+F0AC, in the
/// header's `dim_text`, so it dims with the row, then the host in `soft_text`, one step
/// brighter, as plain text with no ground of its own. The host is written as given, because an
/// ssh name is case sensitive (decision 0069). A header too narrow for all of it is shortened
/// by `machine_label`: the host goes first, then the name is shortened, and the globe goes last.
/// The Navigator passes no machine, because the machine's row names it (decisions 0072 and 0073).
pub(crate) fn header(theme: &Theme, name: &str, machine: Option<&str>, width: usize) -> ListRow {
    let dim_text = Style::default().fg(color(theme, Role::DimText));
    let bold = dim_text.add_modifier(Modifier::BOLD);
    let name = name.to_uppercase();
    let parts = match machine {
        None => shortened(vec![(format!("{name} "), bold)], width),
        Some(host) => machine_label(
            (name, bold),
            (format!(" {MACHINE_MARK}"), dim_text),
            (format!(" {host}"), host_style(theme)),
            vec![(" ".to_string(), dim_text)],
            width,
        ),
    };
    let mut spans: Vec<Span<'static>> = parts
        .into_iter()
        .map(|(text, style)| Span::styled(text, style))
        .collect();
    let used: usize = spans.iter().map(|s| display_width(&s.content)).sum();
    spans.push(Span::styled(
        "─".repeat(width.saturating_sub(used)),
        Style::default().fg(color(theme, Role::Rule)),
    ));
    ListRow::header(vec![Line::from(spans)])
}

/// The host after a machine's mark: `soft_text`, not bold, on no ground of its own. The top bar
/// draws it so too.
pub(crate) fn host_style(theme: &Theme) -> Style {
    Style::default().fg(color(theme, Role::SoftText))
}

/// A machine's label in at most `width` cells: `name`, `mark` (the globe), `host`, then
/// `tail`. The host is the first thing to go, because the globe already says the project is a
/// machine's. Then `tail` is cut from its end, then the name is shortened from its end, down
/// to one grapheme and `…`, and the globe is the last thing to go, alone at the end, since it
/// is what tells a machine's project from a local one of the same name (decision 0069).
pub(crate) fn machine_label(
    name: (String, Style),
    mark: (String, Style),
    host: (String, Style),
    tail: Vec<(String, Style)>,
    width: usize,
) -> Vec<(String, Style)> {
    let measure = |parts: &[(String, Style)]| -> usize {
        parts.iter().map(|(text, _)| display_width(text)).sum()
    };
    let head = vec![name.clone(), mark.clone()];
    let whole: Vec<_> = head
        .iter()
        .cloned()
        .chain([host])
        .chain(tail.clone())
        .collect();
    if measure(&whole) <= width {
        return whole;
    }
    let hostless: Vec<_> = head.iter().cloned().chain(tail.clone()).collect();
    if measure(&hostless) <= width {
        return hostless;
    }
    let head_width = measure(&head);
    if head_width <= width {
        return head
            .into_iter()
            .chain(shortened(tail, width - head_width))
            .collect();
    }
    let kept = truncate_to_width(&name.0, width.saturating_sub(display_width(&mark.0) + 1));
    if !kept.trim().is_empty() {
        return vec![(format!("{kept}…"), name.1), mark];
    }
    let globe = mark.0.trim();
    if display_width(globe) <= width {
        return vec![(globe.to_string(), mark.1)];
    }
    Vec::new()
}

/// `parts` in at most `width` cells. When they do not fit, the text is cut from the end,
/// never inside a grapheme, and ends in `…` in the style of the part the cut falls in.
fn shortened(parts: Vec<(String, Style)>, width: usize) -> Vec<(String, Style)> {
    let whole: usize = parts.iter().map(|(text, _)| display_width(text)).sum();
    if whole <= width {
        return parts;
    }
    let mut out = Vec::new();
    let mut room = width.saturating_sub(1);
    for (text, style) in parts {
        let kept = truncate_to_width(&text, room);
        room -= display_width(&kept);
        if kept == text {
            out.push((kept, style));
            continue;
        }
        if width > 0 {
            out.push((format!("{kept}…"), style));
        }
        break;
    }
    out
}

fn workspace_row(
    theme: &Theme,
    project: &Project,
    w: &Workspace,
    facts: &FactRegistry,
    filled: Option<&str>,
    extras: Extras,
) -> ListRow {
    let branch = facts
        .get(&FactKey::workspace(&w.id, FACT_BRANCH))
        .map(|f| f.text.as_str());
    let pr = facts.get(&FactKey::workspace(&w.id, FACT_PR));
    let key = w.id.to_string();
    // The five fields `/` searches. Each term of the filter matches within one of them, never
    // across two, so the separator is what keeps them apart and the order is not a contract
    // (decision record 0060).
    let handle = w.handle.to_string();
    let filter_text = [
        project.name.as_str(),
        handle.as_str(),
        w.name.as_deref().unwrap_or_default(),
        branch.unwrap_or_default(),
        pr.map(|f| f.text.as_str()).unwrap_or_default(),
    ]
    .join(&FIELD_SEPARATOR.to_string());
    // The indent is the row's, not the box's, so every line of it moves together and the
    // text each line has left to spend is what is left after the indent.
    let inset = Extras {
        width: extras.width.saturating_sub(INDENT),
        ..extras
    };
    // Line 1 carries the indent itself, because the glyph of an untouched slot lives in it.
    let mut lines = vec![line1(
        theme,
        w,
        branch,
        pr.is_some(),
        filled == Some(key.as_str()),
        inset.width,
    )];
    if let Some(line) = line2(theme, w, branch, pr, inset) {
        lines.push(indented(line));
    }
    ListRow::selectable(key, filter_text, lines)
}

/// Every agent of `w`, as rows indented under its workspace. Empty when the Navigator is off,
/// which is what `agents` being `None` says.
fn agent_rows(
    theme: &Theme,
    w: &Workspace,
    agents: Option<&AgentsView>,
    extras: Extras,
) -> Vec<ListRow> {
    let Some(view) = agents else {
        return Vec::new();
    };
    let form = match extras.wide {
        true => RowForm::NestedWide,
        false => RowForm::Nested,
    };
    let width = extras.width.saturating_sub(INDENT) as u16;
    // In the order they started, which is the order of their numbers, rather than the order of
    // the view, which is the agents overlay's and moves as states change (decision records
    // 0030 and 0064).
    let mut agents: Vec<&agents_box::AgentEntry> =
        view.agents.iter().filter(|a| a.workspace == w.id).collect();
    agents.sort_by_key(|a| a.number.unwrap_or(usize::MAX));
    agents
        .into_iter()
        .map(|a| {
            indented_row(agents_box::one_row(
                theme,
                a,
                view,
                form,
                width,
                extras.numbers,
            ))
        })
        .collect()
}

/// Every line of a row moved in by `INDENT`, the way a workspace moves in under its project.
fn indented_row(row: ListRow) -> ListRow {
    row.map_lines(indented)
}

/// One line moved in by `INDENT`. A raw span rather than a styled one: it carries no colour
/// of its own, so the fill's background is the only thing it ever shows.
fn indented(line: Line<'static>) -> Line<'static> {
    let mut spans = vec![Span::raw(" ".repeat(INDENT))];
    spans.extend(line.spans);
    Line::from(spans)
}

/// What line 1 says, which decides both its colour and how it brightens under the fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Line1 {
    /// The word `main`.
    Main,
    /// `◌ workspace-2`: no name, no pull request, still on its own branch (interface spec
    /// 12.23).
    Untouched,
    /// A name, or the handle of a workspace that has a branch or a pull request, which
    /// interface spec 12.24 draws exactly as it draws a name.
    Live,
}

/// The name when there is one, else the handle, behind the row's indent. An untouched slot
/// takes the hollow glyph (interface spec 5.2), and the glyph hangs in the indent rather than
/// standing in front of the handle, so every name in the box starts in the same column
/// whether or not its row is marked. V1's switcher reads this way.
fn line1(
    theme: &Theme,
    w: &Workspace,
    branch: Option<&str>,
    has_pr: bool,
    filled: bool,
    width: usize,
) -> Line<'static> {
    let kind = if w.is_untouched(branch, has_pr) {
        Line1::Untouched
    } else if w.name.is_none() && w.handle == WorkspaceHandle::Main {
        Line1::Main
    } else {
        Line1::Live
    };
    // Both spellings are `INDENT` cells wide, which is what keeps the two kinds of row in
    // one column.
    let gutter = match kind {
        Line1::Untouched => "◌ ".to_string(),
        _ => " ".repeat(INDENT),
    };
    let style = line1_style(theme, kind, filled);
    Line::from(vec![
        Span::styled(gutter, style),
        Span::styled(truncate_with_ellipsis(&w.display_name(), width), style),
    ])
}

/// Interface spec 5.2 for the colours and 5.3 for the filled row.
///
/// 5.3 is split across two files, by design. `ListBox` draws the fill band and removes
/// `Modifier::DIM` from the filled line; it cannot do the rest, because removing the
/// dimming from a `dim_text` span leaves it `dim_text` rather than `text`, and the box
/// does not know which span is a name. So the bold and the `text` colour are decided here,
/// where the row knows what it is saying. Keep it here: a second rule for the fill in
/// `ListBox` would be a second answer to what a filled row looks like.
fn line1_style(theme: &Theme, kind: Line1, filled: bool) -> Style {
    let plain = Style::default().fg(color(
        theme,
        match kind {
            Line1::Main => Role::DimText,
            Line1::Untouched => Role::FaintText,
            Line1::Live => Role::WorkspaceName,
        },
    ));
    if !filled {
        return plain;
    }
    match kind {
        // "A name goes bold." It keeps its `workspace_name` colour, which is already bright,
        // and a handle that stands in for a name (12.24) brightens the same way the name it
        // replaced would.
        Line1::Live => plain.add_modifier(Modifier::BOLD),
        // "`main` and a slot handle go from dim to `text`."
        Line1::Main | Line1::Untouched => plain.fg(color(theme, Role::Text)),
    }
}

/// `feat/auth-cleanup · PR#212 · Consolidate auth middleware`. The branch is dropped when it
/// would only repeat line 1: a slot on its own handle, or `main` on `main`. Truncation drops
/// the title, then shortens the branch, and never the number (interface spec 5.6 and 12.16).
fn line2(
    theme: &Theme,
    w: &Workspace,
    branch: Option<&str>,
    pr: Option<&Fact>,
    extras: Extras,
) -> Option<Line<'static>> {
    let branch = branch.filter(|b| !w.branch_is_handle(b));
    let pr_text = pr.map(|f| f.text.as_str());
    if branch.is_none() && pr_text.is_none() {
        return None;
    }
    let sep_width = display_width(SEP);
    let mut spans: Vec<Span<'static>> = Vec::new();
    if let Some(branch) = branch {
        // Everything the number and its separator do not need is the branch's.
        let room = extras.width.saturating_sub(
            pr_text.map(display_width).unwrap_or(0) + if pr_text.is_some() { sep_width } else { 0 },
        );
        // With no room at all the branch is gone, not an empty span: an empty span before
        // the separator would draw the line as ` · PR#212`, which reads as a branch whose
        // name is a space.
        let text = truncate_with_ellipsis(branch, room);
        if !text.is_empty() {
            spans.push(Span::styled(
                text,
                Style::default().fg(color(theme, Role::Branch)),
            ));
        }
    }
    if let Some(pr_text) = pr_text {
        if !spans.is_empty() {
            spans.push(Span::styled(SEP, separator(theme)));
        }
        spans.push(Span::styled(
            pr_text.to_string(),
            pr_style(theme, pr.and_then(|f| f.state.as_ref())),
        ));
    }
    // The title travels in `Fact.url`: Task 7's `PullRequest::title` records the decision,
    // and the field is what the fact leads to for a fact that leads somewhere.
    if let Some(title) = pr.and_then(|f| f.url.as_deref()).filter(|_| extras.wide) {
        let used: usize = spans.iter().map(|s| display_width(&s.content)).sum();
        let room = extras.width.saturating_sub(used + sep_width);
        if room >= MIN_TITLE_WIDTH {
            spans.push(Span::styled(SEP, separator(theme)));
            spans.push(Span::styled(
                truncate_with_ellipsis(title, room),
                Style::default().fg(color(theme, Role::DimText)),
            ));
        }
    }
    Some(Line::from(spans))
}

/// V1's colours (`prStyleForState` in `picker.go`), by role: open, merged and closed each have
/// one, and a draft is `dim_text`. A state nobody reported takes the draft colour rather than a
/// guess at open.
pub fn pr_style(theme: &Theme, state: Option<&FactState>) -> Style {
    let role = match state {
        Some(FactState::Open) => Role::PrOpen,
        Some(FactState::Merged) => Role::PrMerged,
        Some(FactState::Closed) => Role::PrClosed,
        _ => Role::DimText,
    };
    Style::default().fg(color(theme, role))
}

/// ` · ` between the words on line 2.
fn separator(theme: &Theme) -> Style {
    Style::default().fg(color(theme, Role::Separator))
}

/// The index of the row whose key is `key`. `rows` calls it for the fill; the cursor calls
/// it to find where a remembered key went after a rebuild, which is a second use rather
/// than a second answer.
pub fn filled_index(rows: &[ListRow], key: Option<&str>) -> Option<usize> {
    let key = key?;
    rows.iter().position(|r| r.key.as_deref() == Some(key))
}

/// The key of the row at `index`, for `list.activate`. A header or a blank has none.
pub fn key_at(rows: &[ListRow], index: usize) -> Option<String> {
    rows.get(index).and_then(|r| r.key.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(row: &ListRow) -> String {
        row.lines[0]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect()
    }

    fn bold(span: &Span) -> bool {
        span.style.add_modifier.contains(Modifier::BOLD)
    }

    /// The whole header: the name in bold `dim_text`, the globe in `dim_text`, then the host,
    /// and only the name is bold. The globe counts one cell.
    #[test]
    fn a_machine_header_reads_name_globe_host_and_only_the_name_is_bold() {
        let theme = Theme::domux();
        let whole = header(theme, "audrey-app", Some("devbox"), 30);
        assert_eq!(text(&whole), "AUDREY-APP \u{f0ac} devbox ──────────");
        let spans = &whole.lines[0].spans;
        assert_eq!(spans[0].content, "AUDREY-APP");
        assert!(bold(&spans[0]));
        assert_eq!(spans[1].content, " \u{f0ac}");
        assert_eq!(spans[1].style.fg, Some(color(theme, Role::DimText)));
        assert!(!bold(&spans[1]));
        assert_eq!(spans[2].content, " devbox");
        assert!(!bold(&spans[2]));
    }

    /// Too narrow for the host: the host goes first, and the name and the globe stay whole.
    #[test]
    fn a_narrow_machine_header_drops_the_host_first() {
        let theme = Theme::domux();
        let row = header(theme, "audrey-app", Some("devbox"), 15);
        assert_eq!(text(&row), "AUDREY-APP \u{f0ac} ──");
        let row = header(theme, "audrey-app", Some("devbox"), 12);
        assert_eq!(text(&row), "AUDREY-APP \u{f0ac}");
    }

    /// Narrower still: the name is shortened, down to one grapheme and `…`, and the globe stays
    /// after it. Only the name is bold.
    #[test]
    fn a_narrower_machine_header_shortens_the_name_and_keeps_the_globe() {
        let theme = Theme::domux();
        let row = header(theme, "audrey-app", Some("devbox"), 11);
        assert_eq!(text(&row), "AUDREY-A… \u{f0ac}");
        assert!(bold(&row.lines[0].spans[0]));
        assert!(!bold(&row.lines[0].spans[1]));
        let row = header(theme, "audrey-app", Some("devbox"), 4);
        assert_eq!(text(&row), "A… \u{f0ac}");
    }

    /// The globe is the last thing to go: alone when not even one grapheme of the name fits
    /// beside it, and gone only when the box has no cell for it.
    #[test]
    fn the_globe_is_the_last_thing_a_machine_header_drops() {
        let theme = Theme::domux();
        let row = header(theme, "audrey-app", Some("devbox"), 3);
        assert_eq!(text(&row), "\u{f0ac}──");
        let row = header(theme, "audrey-app", Some("devbox"), 1);
        assert_eq!(text(&row), "\u{f0ac}");
        let row = header(theme, "audrey-app", Some("devbox"), 0);
        assert_eq!(text(&row), "");
    }

    /// The host is plain text in `soft_text`, one step brighter than the header: no fill, so it
    /// does not merge with the fill band of a selected row under the header, and no padding.
    #[test]
    fn the_host_is_drawn_as_plain_soft_text() {
        let theme = Theme::domux();
        let row = header(theme, "audrey-app", Some("devbox"), 30);
        let host = &row.lines[0].spans[2];
        assert_eq!(host.content, " devbox");
        assert_eq!(host.style.fg, Some(color(theme, Role::SoftText)));
        assert_eq!(host.style.bg, None);
        assert!(!bold(host));
        let width: usize = row.lines[0]
            .spans
            .iter()
            .map(|s| display_width(&s.content))
            .sum();
        assert_eq!(width, 30, "the rule ends at the box's edge");
    }

    /// The machine's row: the globe, a blank, the host and a blank on a chip, then a dashed rule
    /// to the box's edge. The chip starts one cell before the text. Only the host is bright, and
    /// nothing is bold.
    #[test]
    fn a_machine_row_reads_a_chip_with_the_globe_and_host_then_a_dashed_rule_to_the_edge() {
        let theme = Theme::domux();
        let row = machine_row(theme, "devbox", 24);
        assert_eq!(text(&row), "\u{f0ac} devbox  ╌╌╌╌╌╌╌╌╌╌╌╌╌╌");
        assert!(row.machine_row && row.key.is_none());
        let chip = Some(color(theme, Role::MachineBackground));
        assert_eq!(
            row.lead.and_then(|style| style.bg),
            chip,
            "the chip starts in the blank cell before the globe"
        );
        let spans = &row.lines[0].spans;
        assert_eq!(spans.len(), 6);
        for span in &spans[..4] {
            assert_eq!(span.style.bg, chip, "{:?}", span.content);
        }
        assert_eq!(spans[0].content, "\u{f0ac}");
        assert_eq!(spans[0].style.fg, Some(color(theme, Role::DimText)));
        assert_eq!(spans[2].content, "devbox");
        assert_eq!(spans[2].style.fg, Some(color(theme, Role::SoftText)));
        assert_eq!(
            spans[4].style.bg, None,
            "a blank parts the chip from the rule"
        );
        assert_eq!(spans[5].style.fg, Some(color(theme, Role::Rule)));
        assert_eq!(spans[5].style.bg, None);
        assert!(spans.iter().all(|s| !bold(s)));
    }

    /// Too narrow for all of it: the rule goes first, then the host is shortened, then it goes,
    /// and the globe is the last thing to go. The row is never wider than the box.
    #[test]
    fn a_narrow_machine_row_drops_the_rule_shortens_the_host_then_drops_it_and_keeps_the_globe() {
        let theme = Theme::domux();
        let at = |width: usize| text(&machine_row(theme, "devbox", width));
        assert_eq!(at(11), "\u{f0ac} devbox  ╌");
        assert_eq!(at(10), "\u{f0ac} devbox ");
        assert_eq!(at(9), "\u{f0ac} devbox ");
        assert_eq!(at(8), "\u{f0ac} devb… ");
        assert_eq!(at(5), "\u{f0ac} d… ");
        assert_eq!(at(4), "\u{f0ac} ");
        assert_eq!(at(2), "\u{f0ac} ");
        assert_eq!(at(1), "\u{f0ac}");
        assert_eq!(at(0), "");
        for width in 0..40 {
            assert!(
                display_width(&at(width)) <= width,
                "{width}: {:?}",
                at(width)
            );
        }
    }

    #[test]
    fn a_host_keeps_its_own_spelling() {
        let row = header(Theme::domux(), "notes", Some("DevBox-2"), 30);
        assert!(
            text(&row).starts_with("NOTES \u{f0ac} DevBox-2 ─"),
            "{}",
            text(&row)
        );
    }
}
