//! The Agents box's rows: `[pane mark] [session name or kind] [activity]` over
//! `[kind ·] project › workspace [› tab]`, then the recap in the agents overlay (interface
//! spec 6.2 and 6.3). One grammar on every surface, written once here: the sidebar drops the
//! tab and the recap, the agents overlay keeps both, and nothing else differs.
//!
//! Nothing here reads the Model. The core looks every field up once a frame and hands over an
//! `AgentsView`, so a row cannot show a place or a word the frame did not already resolve.

use crate::render::list_box::ListRow;
use crate::render::projects_box::{self, INDENT};
use crate::render::theme::{self, color};
use chrono::{DateTime, Local};
use domux_core::facts::Fact;
use domux_core::fuzzy::FIELD_SEPARATOR;
use domux_core::ids::{AgentId, PaneId, TabId, WorkspaceId};
use domux_core::model::agent::{AgentKind, AgentState};
use domux_core::model::layout::PaneMark;
use domux_core::text::{display_width, truncate_with_ellipsis};
use domux_core::theme::{Role, Theme};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};

/// The box's title, in the sidebar and in the agents overlay both (principle 14).
pub const TITLE: &str = "Agents";
/// The waiting mark. It is the only dot there is, and a row draws it only while its agent is
/// waiting on you (decision record 0030). A ringed disc: MUX-29 made it a small dot and the
/// author asked for a bigger one, so it stops the eye without being the full circle that
/// competed with the name (decision record 0038).
pub const DOT: &str = "◉";
/// The recap's glyph.
pub const RECAP_GLYPH: &str = "※";
/// Two lines of recap, then an ellipsis (interface spec 12.20).
pub const RECAP_LINES: usize = 2;
/// Between the name and the activity on line 1. Interface spec 6.2 said two cells; the author
/// asked for one on 2026-09-11, so the glyph and the dot both sit one cell after the name
/// (decision record 0038).
const GAP: &str = " ";
/// Between the activity and what the switcher adds after it: the agent's branch and pull
/// request.
const TAIL_GAP: &str = "  ";
/// Between the branch and the pull request, as the workspace row writes them.
const TAIL_SEP: &str = " · ";
/// How much of the name the switcher keeps before the branch gives way to it. The name says
/// which agent this is, and a long branch must not push it out of the row.
const NAME_FLOOR: usize = 16;

/// The highest number a Navigator row writes: `D-1` to `D-9` open the agents numbered so, and
/// a number no key reaches is not worth the cell (decision records 0064, 0065 and 0068).
pub const MAX_NUMBER: usize = 9;

/// The corner an agent row wears under its workspace in the Navigator. Two cells, like the
/// hollow glyph on an untouched slot, so every name in the box starts in one column.
pub const NEST: &str = "└ ";

/// The cells the pane mark takes before the name: the mark, or a blank where it cannot be
/// known, then one blank (decision record 0076).
const MARK_CELLS: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowForm {
    /// The sidebar's Agents box: two lines, no tab, no recap. Retires with `[navigator]`.
    Sidebar,
    /// The agents overlay: three lines, recap included. It outlives `[navigator]`, because
    /// `leader a` opens it in both layouts (decision record 0033).
    Overlay,
    /// One line under its workspace in the Navigator's sidebar: the arrow, the name, the
    /// activity. The rows above it say the project and the workspace (decision record 0030).
    Nested,
    /// The same in the switcher, which has the width for the agent's branch and pull request
    /// and the recap.
    NestedWide,
}

impl RowForm {
    /// Whether this form nests the row under a workspace rather than listing it flat.
    fn nested(self) -> bool {
        matches!(self, RowForm::Nested | RowForm::NestedWide)
    }

    /// Whether a working or compacting row carries its word after the glyph. Only the agents
    /// overlay does. The sidebar is narrow and the turning glyph says enough there (decision
    /// record 0038), and the switcher draws the sidebar's row with the agent's branch where
    /// the word was, because the word added clutter and nothing a reader acts on (MUX-55,
    /// decision record 0061).
    fn shows_word(self) -> bool {
        matches!(self, RowForm::Overlay)
    }
}

/// One agent, with everything the row needs already looked up, so drawing touches no Model.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentEntry {
    pub id: AgentId,
    /// The name on the pane box. Wide rows show it after the tab.
    pub pane_name: Option<String>,
    pub kind: AgentKind,
    /// The session name the agent set. Absent until it does, and then the kind stands in.
    pub name: Option<String>,
    pub state: AgentState,
    pub unseen: bool,
    /// Absent when no recap arrived. An absent recap draws no line at all.
    pub recap: Option<String>,
    /// The workspace the agent runs in, which is the row the Navigator nests it under.
    pub workspace: WorkspaceId,
    /// The project the record's workspace belongs to: the header the agents overlay groups
    /// under (MUX-21). Empty when the model no longer holds the workspace, and a group with an
    /// empty name is drawn with no header rather than a blank one.
    pub project: String,
    /// The host of the machine the record is a copy of, which its project's header names, or
    /// `None` for a record of this machine (decision 0069).
    pub machine: Option<String>,
    /// Whether that machine's link is not live, which draws the row one dimming step past the
    /// rest (decision 0069).
    pub dimmed: bool,
    pub place_with_tab: String,
    pub place_without_tab: String,
    /// `workspace › tab`: what line 2 says under a project header, where the header has
    /// already said the project.
    pub place_in_project: String,
    pub last_activity_at: String,
    /// The working word this agent holds, or `""` for a state that shows none. Never read
    /// outside `working`, so a stale word cannot reach a row that must not carry one.
    pub word: &'static str,
    /// The branch the agent's own directory is on, when that is not its workspace's branch:
    /// an agent that made a worktree of its own. Absent when the agent is on its workspace's
    /// branch, because the workspace row above already says it (decision record 0061).
    pub branch: Option<String>,
    /// The pull request for `branch`. Absent whenever `branch` is.
    pub pr: Option<Fact>,
    /// The agent's place in `Model::navigator_agents`, from 1: what `#3` names. The Navigator
    /// lists a workspace's agents in this order and writes the number at the end of the row
    /// while a key opens it (decision record 0064). Absent for an agent with no row there.
    pub number: Option<usize>,
    /// The pane the agent runs in, and the tab that holds it. Absent when the model holds
    /// neither, as for a record whose pane has gone.
    pub pane: Option<PaneId>,
    pub tab: Option<TabId>,
    /// Where that pane sits in its tab's layout, which the row draws before the name. Absent
    /// when the tab's layout is not known, and then the row draws a blank cell rather than a
    /// guess (decision record 0076).
    pub mark: Option<PaneMark>,
}

/// What the renderer reads. The core builds one per frame.
#[derive(Debug, Clone)]
pub struct AgentsView {
    /// In `Model::sorted_agents` order.
    pub agents: Vec<AgentEntry>,
    /// The animation tick this frame draws: the glyph's frame (`labels::frame_at`) and where
    /// the band sits along a working word (`render::shimmer`) are both read off it. The
    /// counter is the core's, so every client on the same server draws the same frame.
    pub tick: u64,
    pub now: DateTime<Local>,
    /// The pane focused in the tab of the client this view is drawn for. The view is built
    /// once a frame with none, and `for_client` names it for each client, because each client
    /// has a tab of its own. It decides which mark is drawn in `accent` (decision record 0076).
    pub focused: Option<PaneId>,
}

impl AgentsView {
    /// No agents. What a surface that draws none passes, and what a frame with an empty list
    /// holds. No row, so no key to name.
    pub fn empty(now: DateTime<Local>) -> AgentsView {
        AgentsView {
            agents: Vec::new(),
            tick: 0,
            now,
            focused: None,
        }
    }

    /// This view as one client draws it: the same rows, with `focused` naming that client's
    /// focused pane.
    pub fn for_client(&self, focused: Option<PaneId>) -> AgentsView {
        AgentsView {
            focused,
            ..self.clone()
        }
    }

    /// Whether `a` is the other agent in the tab whose focused pane holds an agent: the half
    /// the reader is not in, whose mark is drawn in `accent` (decision record 0076).
    fn is_partner(&self, a: &AgentEntry) -> bool {
        let Some(focused) = &self.focused else {
            return false;
        };
        a.tab.is_some()
            && a.pane.as_ref() != Some(focused)
            && self
                .agents
                .iter()
                .any(|b| b.pane.as_ref() == Some(focused) && b.tab == a.tab)
    }
}

/// What a box with no rows to show says: the state, and the next action (principle 9).
///
/// Keyed on the filter and not on whether there are any records: a reader who has typed
/// something is being told about what they typed, and a reader who has not is being told how
/// to get a first agent. The sidebar's box and the agents overlay both call it, so an empty
/// list reads one way on both (plan assumption 22).
pub fn empty_text(filter: &str, form: RowForm) -> String {
    let filter = filter.trim();
    if !filter.is_empty() {
        return format!("No agent matches {filter:?}. esc clears the filter");
    }
    match form {
        // The Navigator's empty text is the Projects box's: an empty Navigator has no
        // projects in it, which is a bigger thing to say than having no agents.
        RowForm::Nested | RowForm::NestedWide | RowForm::Sidebar => {
            "Nothing running. Start claude or codex in a pane.".to_string()
        }
        RowForm::Overlay => "No agents yet. Start claude or codex in a pane.".to_string(),
    }
}

/// The key a row carries and the cursor acts on.
pub fn row_key(id: &AgentId) -> String {
    id.to_string()
}

/// Every agent as one `ListRow`, with one blank row between them (interface spec 6.2), and in
/// the agents overlay under a header per project (MUX-21).
///
/// The blanks are pushed here, the way `projects_box::rows` pushes its own. `ListBox` draws
/// each row's lines one after another and inserts nothing, and `filter_rows` drops these
/// blanks and rebuilds the same ones between the rows it keeps, so `/` changes what the list
/// holds and never its shape. `ListBox` owns the scrolling.
///
/// **Only the overlay groups.** The sidebar is 38 columns and its rows are already two lines
/// each; a header every few rows would spend the room the agents need, and the project is on
/// each row's own place line there. So the sidebar draws one flat list and the overlay draws
/// the same rows indented under headers, with `place_in_project` on line 2 because the header
/// above has said the project already.
///
/// **The projects come in the order their first agent does**, which is `sorted_agents` order,
/// so the project holding the agent that most wants you is the first group in the box. Sorting
/// the headers by name instead would put a waiting agent below two idle projects.
pub fn rows(theme: &Theme, view: &AgentsView, form: RowForm, width: u16) -> Vec<ListRow> {
    let mut out: Vec<ListRow> = Vec::with_capacity(view.agents.len().saturating_mul(2));
    let shown = || view.agents.iter();
    if form == RowForm::Sidebar {
        for a in shown() {
            if !out.is_empty() {
                out.push(ListRow::blank());
            }
            out.push(row(theme, a, view, form, width));
        }
        return out;
    }
    // A machine's project is a group apart from this machine's project of the same name.
    let mut groups: Vec<(&str, Option<&str>)> = Vec::new();
    for a in shown() {
        let group = (a.project.as_str(), a.machine.as_deref());
        if !groups.contains(&group) {
            groups.push(group);
        }
    }
    for (project, machine) in groups {
        // The grammar `projects_box::rows` writes and `filter_rows` rebuilds: a blank before
        // each header but the first, and none under it.
        if !out.is_empty() {
            out.push(ListRow::blank());
        }
        let indent = if project.is_empty() {
            // A record whose workspace the model no longer holds. There is no project to name,
            // so it takes no header and no indent rather than a blank one (principle 4).
            0
        } else {
            let header = projects_box::header(theme, project, machine, width as usize);
            // Dimmed with the rows under it: every record of a machine shares its link.
            let dimmed = shown()
                .any(|a| a.project == project && a.machine.as_deref() == machine && a.dimmed);
            out.push(if dimmed { header.dimmed() } else { header });
            INDENT
        };
        let mut first = true;
        for a in shown().filter(|a| a.project == project && a.machine.as_deref() == machine) {
            if !first {
                out.push(ListRow::blank());
            }
            first = false;
            let row = row(theme, a, view, form, width.saturating_sub(indent as u16));
            out.push(match indent {
                0 => row,
                _ => indented(row),
            });
        }
    }
    out
}

/// Every line of one row moved in by `INDENT`, the way `projects_box` insets a workspace under
/// its project. A raw span, so it carries no colour of its own and the fill's background is the
/// only thing it ever shows.
fn indented(row: ListRow) -> ListRow {
    row.map_lines(|line| {
        let mut spans = vec![Span::raw(" ".repeat(INDENT))];
        spans.extend(line.spans);
        Line::from(spans)
    })
}

/// One agent's row, for a caller that places it itself. `render::projects_box` uses it to put
/// an agent under the workspace it runs in, so the Navigator draws the same grammar this box
/// draws and there is still one place it is written (principle 14).
///
/// `numbers` says whether a nested row writes its number now: `ClientView::shows_agent_numbers`
/// for the client drawn. The row keeps the number's cells either way, so nothing in it moves
/// when the number comes and goes (decision record 0065).
pub fn one_row(
    theme: &Theme,
    a: &AgentEntry,
    view: &AgentsView,
    form: RowForm,
    width: u16,
    numbers: bool,
) -> ListRow {
    if form.nested() {
        return dimmed_when(a, nested_row(theme, a, view, form, width as usize, numbers));
    }
    row(theme, a, view, form, width)
}

/// `row`, dimmed when its agent's machine is not live.
fn dimmed_when(a: &AgentEntry, row: ListRow) -> ListRow {
    match a.dimmed {
        true => row.dimmed(),
        false => row,
    }
}

fn row(theme: &Theme, a: &AgentEntry, view: &AgentsView, form: RowForm, width: u16) -> ListRow {
    let width = width as usize;
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(2 + RECAP_LINES);
    lines.push(Line::from(line_one(theme, a, view, form, width)));
    lines.push(Line::from(line_two(theme, a, form, width)));
    if form == RowForm::Overlay {
        if let Some(recap) = &a.recap {
            lines.extend(
                recap_lines(theme, recap, a, width)
                    .into_iter()
                    .map(Line::from),
            );
        }
    }
    dimmed_when(
        a,
        ListRow::selectable(row_key(&a.id), filter_text(a), lines),
    )
}

/// One agent under the workspace it runs in: the arrow, the pane mark, then the name and the
/// activity (decision record 0030; artboard 9, frame 9.2 is the specification; decision record
/// 0076 adds the mark).
///
/// The place is not on it. The project is the header above and the workspace is the row above
/// that, so repeating either here is the reading MUX-21 complained of, one level deeper. What
/// the switcher adds is what the sidebar has no room for and the rows above never said: the
/// branch and pull request of an agent working in a worktree of its own, and what it did last
/// (MUX-55, decision record 0061).
fn nested_row(
    theme: &Theme,
    a: &AgentEntry,
    view: &AgentsView,
    form: RowForm,
    width: usize,
    numbers: bool,
) -> ListRow {
    let lead = display_width(NEST);
    // The number takes the row's last cell, after at least one blank, and in the corner's
    // colour: it is there for the reader who looks for it, and is not meant to be read in
    // passing (decision record 0064).
    let number = a
        .number
        .filter(|n| (1..=MAX_NUMBER).contains(n))
        .map(|n| n.to_string())
        .filter(|n| width >= lead + 2 + display_width(n));
    let number_cells = number.as_deref().map(|n| 1 + display_width(n)).unwrap_or(0);
    let room = width.saturating_sub(lead + number_cells);
    let mut first = vec![Span::styled(
        NEST,
        Style::default().fg(color(theme, Role::FaintText)),
    )];
    let tail = if form == RowForm::NestedWide {
        let name = MARK_CELLS + display_width(&label_text(a)).min(NAME_FLOOR);
        let activity: usize = activity(theme, a, view, form)
            .iter()
            .map(|s| display_width(&s.content))
            .sum();
        let activity = if activity == 0 {
            0
        } else {
            activity + display_width(GAP)
        };
        branch_and_pr(theme, a, room.saturating_sub(name + activity))
    } else {
        Vec::new()
    };
    let tail_width: usize = tail.iter().map(|s| display_width(&s.content)).sum();
    first.extend(line_one(
        theme,
        a,
        view,
        form,
        room.saturating_sub(tail_width),
    ));
    first.extend(tail);
    if let Some(n) = number.filter(|_| numbers) {
        let used: usize = first.iter().map(|s| display_width(&s.content)).sum();
        let blank = width.saturating_sub(used + display_width(&n));
        first.push(Span::raw(" ".repeat(blank)));
        first.push(Span::styled(
            n,
            Style::default().fg(color(theme, Role::FaintText)),
        ));
    }
    let mut lines = vec![Line::from(first)];
    if form == RowForm::NestedWide {
        if let Some(recap) = &a.recap {
            // The lead the arrow and the pane mark take, so the recap sits under the name.
            let lead = lead + MARK_CELLS;
            let room = width.saturating_sub(lead + number_cells);
            lines.extend(recap_lines(theme, recap, a, room).into_iter().map(|spans| {
                let mut line = vec![Span::raw(" ".repeat(lead))];
                line.extend(spans);
                Line::from(line)
            }));
        }
    }
    ListRow::selectable(row_key(&a.id), filter_text(a), lines)
}

/// `  feature/eng-533 · PR#1287` after the activity, in the switcher only, in `room` cells.
///
/// The workspace row's colours and its order. The branch gives way first and the number never
/// does: with no room for the number the whole tail is dropped rather than drawn in part. An
/// agent on its workspace's branch has no `branch` here, so the row adds nothing.
fn branch_and_pr(theme: &Theme, a: &AgentEntry, room: usize) -> Vec<Span<'static>> {
    let Some(branch) = &a.branch else {
        return Vec::new();
    };
    let pr = a.pr.as_ref();
    let pr_width = pr
        .map(|f| display_width(TAIL_SEP) + display_width(&f.text))
        .unwrap_or(0);
    let fixed = display_width(TAIL_GAP) + pr_width;
    if room <= fixed {
        return Vec::new();
    }
    let branch = truncate_with_ellipsis(branch, room - fixed);
    if branch.is_empty() {
        return Vec::new();
    }
    let mut spans = vec![
        Span::raw(TAIL_GAP),
        Span::styled(branch, Style::default().fg(color(theme, Role::Branch))),
    ];
    if let Some(pr) = pr {
        spans.push(Span::styled(
            TAIL_SEP,
            Style::default().fg(color(theme, Role::Separator)),
        ));
        spans.push(Span::styled(
            pr.text.clone(),
            projects_box::pr_style(theme, pr.state.as_ref()),
        ));
    }
    spans
}

/// What `/` matches: the session name when there is one, the kind, the place, the pane's
/// name, and the agent's own branch and pull request when it has them. Each field can carry a match on its own, so `codex` finds every codex and `auth` finds
/// the workspace (interface spec 6.8). A term of the filter matches within one field and never
/// across two, as it does in the Projects box (decision record 0060).
fn filter_text(a: &AgentEntry) -> String {
    let fields: Vec<&str> = a
        .name
        .as_deref()
        .into_iter()
        .chain([a.kind.as_str(), a.place_with_tab.as_str()])
        .chain(a.pane_name.as_deref())
        .chain(a.branch.as_deref())
        .chain(a.pr.as_ref().map(|f| f.text.as_str()))
        .collect();
    fields.join(&FIELD_SEPARATOR.to_string())
}

/// `[mark] [name] [activity]`, one space between each. The name is what gives way when the row
/// is too narrow: the mark is one cell and the activity says what the agent is doing and is
/// short.
///
/// No leading dot. A dot is drawn only while the agent is waiting, and `activity` puts it in
/// the slot the glyph would have taken, because a waiting agent draws no glyph and a mark in
/// front of the name would push that name out of the column every other row keeps it in
/// (decision record 0030).
fn line_one(
    theme: &Theme,
    a: &AgentEntry,
    view: &AgentsView,
    form: RowForm,
    width: usize,
) -> Vec<Span<'static>> {
    let label = label_text(a);
    let activity = activity(theme, a, view, form);
    let activity_width: usize = activity.iter().map(|s| display_width(&s.content)).sum();
    let lead = if activity.is_empty() {
        0
    } else {
        display_width(GAP)
    };
    let room = width.saturating_sub(MARK_CELLS + lead + activity_width);
    let mut spans = pane_mark(theme, a, view);
    spans.push(Span::styled(
        truncate_with_ellipsis(&label, room),
        label_style(theme, a, form),
    ));
    if !activity.is_empty() {
        spans.push(Span::raw(GAP));
        spans.extend(activity);
    }
    spans
}

/// The pane mark and the blank after it: where the agent's pane sits in its tab, in `dim_text`,
/// or in `accent` on the other agent of the tab whose focused pane holds an agent. A blank cell
/// when the layout is not known (decision record 0076).
fn pane_mark(theme: &Theme, a: &AgentEntry, view: &AgentsView) -> Vec<Span<'static>> {
    let role = if view.is_partner(a) {
        Role::Accent
    } else {
        Role::DimText
    };
    vec![
        Span::styled(
            a.mark.map(PaneMark::glyph).unwrap_or(" "),
            Style::default().fg(color(theme, role)),
        ),
        Span::raw(" "),
    ]
}

/// The session name, or the kind standing in for one.
fn label_text(a: &AgentEntry) -> String {
    a.name
        .clone()
        .unwrap_or_else(|| a.kind.as_str().to_string())
}

/// The name in `text` bold, a kind standing in for one in the agent's colour, and both
/// `faint_text` on an unknown row (interface spec 6.2).
///
/// The Navigator's two nested forms are the exception: they have no second line to say the
/// kind on the way `line_two` does, so there a name keeps the kind's colour too, and a rename
/// never erases which kind is running (MUX-42, and MUX-55 for the switcher).
fn label_style(theme: &Theme, a: &AgentEntry, form: RowForm) -> Style {
    match a.state {
        AgentState::Unknown => Style::default().fg(color(theme, Role::FaintText)),
        _ if a.name.is_some() && !form.nested() => Style::default()
            .fg(color(theme, Role::Text))
            .add_modifier(Modifier::BOLD),
        _ => Style::default()
            .fg(theme::agent_color(theme, a.kind))
            .add_modifier(Modifier::BOLD),
    }
}

/// Which of the two dot roles a waiting row draws in: red while you have not looked at the
/// agent's pane, grey once you have (decision record 0052).
///
/// The dot itself is the state's, so it stands for as long as the agent is stopped. The colour
/// is `unseen`'s, and `unseen` clears when the agent's pane is focused or when input reaches it,
/// which is what "you have seen this" means everywhere else in domux.
fn waiting_dot_role(a: &AgentEntry) -> Role {
    if a.unseen {
        Role::WaitingDot
    } else {
        Role::WaitingDotSeen
    }
}

/// What the row says after the name, and the only place a state is written down.
///
/// One slot, five answers. Working turns the star beside its word and compacting breathes an
/// arrow beside its own, or either alone where the form has no room for a word. Waiting is the
/// dot, and it is the only dot in the box: the agent has asked you something and is stopped
/// until you answer. Idle says nothing, because nothing is happening and "idle" would be a word
/// for the absence of one (principle 5). Unknown says so, because an agent domux can see and
/// cannot hear is a fact worth reporting rather than a quiet row.
fn activity(theme: &Theme, a: &AgentEntry, view: &AgentsView, form: RowForm) -> Vec<Span<'static>> {
    match a.state {
        AgentState::Working => working(
            view.tick,
            Span::styled(
                crate::agents::labels::frame_at(view.tick),
                Style::default().fg(theme::agent_color(theme, a.kind)),
            ),
            form.shows_word().then_some(a.word),
            theme::agent_shimmer(theme, a.kind),
        ),
        AgentState::Compacting => working(
            view.tick,
            Span::styled(
                crate::agents::labels::COMPACTING_GLYPH,
                Style::default()
                    .fg(theme::compacting_breath(theme)
                        .at(crate::render::shimmer::breath(view.tick))),
            ),
            form.shows_word().then_some("Compacting"),
            theme::compacting_shimmer(theme),
        ),
        AgentState::Waiting => vec![Span::styled(
            DOT,
            Style::default().fg(color(theme, waiting_dot_role(a))),
        )],
        AgentState::Unknown => vec![Span::styled(
            "unknown",
            Style::default().fg(color(theme, Role::FaintText)),
        )],
        AgentState::Idle => Vec::new(),
    }
}

/// `✶ Percolating…` or `↓ Compacting…`: the glyph, already styled by the caller, then the word
/// and the ellipsis it is drawn with, under a bright band that runs along them (MUX-26, V1's
/// `shimmerText`). With no word, the glyph alone.
///
/// One span per grapheme, because each one is lit differently. Every caller measures a row by
/// summing `display_width` over its spans, so a word split this way measures what the same
/// word in one span measured.
fn working(
    tick: u64,
    glyph: Span<'static>,
    word: Option<&str>,
    band: theme::Shimmer,
) -> Vec<Span<'static>> {
    use unicode_segmentation::UnicodeSegmentation;
    let mut spans = vec![glyph];
    let Some(word) = word else {
        return spans;
    };
    let text = format!("{word}…");
    let lit: Vec<&str> = text.graphemes(true).collect();
    spans.reserve(lit.len() + 1);
    spans.push(Span::raw(" "));
    for (i, g) in lit.iter().enumerate() {
        let colour = band.at(crate::render::shimmer::lit(lit.len(), i, tick));
        spans.push(Span::styled(g.to_string(), Style::default().fg(colour)));
    }
    spans
}

/// `[kind] · [place] › [pane]`, or the place and pane when line 1 showed the kind.
///
/// The two flat forms only. A nested row's place is the rows above it (decision record 0030).
fn line_two(theme: &Theme, a: &AgentEntry, form: RowForm, width: usize) -> Vec<Span<'static>> {
    let place = match form {
        // The header above the row has already said the project (MUX-21).
        RowForm::Overlay => &a.place_in_project,
        _ => &a.place_without_tab,
    };
    let place_style = Style::default().fg(color(
        theme,
        match form {
            RowForm::Overlay => Role::DimText,
            _ => Role::FaintText,
        },
    ));
    let mut spans = Vec::new();
    let mut room = width;
    if a.name.is_some() {
        let kind = a.kind.as_str();
        let sep = " · ";
        room = room.saturating_sub(display_width(kind) + display_width(sep));
        spans.push(Span::styled(
            kind,
            Style::default().fg(theme::agent_color(theme, a.kind)),
        ));
        spans.push(Span::styled(
            sep,
            Style::default().fg(color(theme, Role::Separator)),
        ));
    }
    let pane = match form {
        RowForm::Overlay => a.pane_name.as_deref(),
        _ => None,
    };
    let suffix = pane.map(|pane| format!(" › {pane}"));
    let place_room = room.saturating_sub(suffix.as_deref().map(display_width).unwrap_or(0));
    spans.push(Span::styled(
        truncate_with_ellipsis(place, place_room),
        place_style,
    ));
    if let Some(suffix) = suffix {
        spans.push(Span::styled(
            suffix,
            Style::default().fg(color(theme, Role::DimText)),
        ));
    }
    spans
}

/// `※ ` and the recap, wrapping onto a second line indented two spaces (interface spec 12.20).
/// A recap of nothing but spaces draws no line at all rather than an empty one.
fn recap_lines(
    theme: &Theme,
    recap: &str,
    a: &AgentEntry,
    width: usize,
) -> Vec<Vec<Span<'static>>> {
    // Both lines carry a two-cell lead: the glyph and its space, then the indent that lines
    // the wrap up under it.
    let indent = "  ";
    let room = width.saturating_sub(display_width(indent));
    let style = Style::default()
        .fg(recap_color(theme, a))
        .add_modifier(Modifier::ITALIC);
    wrap(recap, room)
        .into_iter()
        .enumerate()
        .map(|(i, text)| {
            let lead = if i == 0 {
                Span::styled(format!("{RECAP_GLYPH} "), style)
            } else {
                Span::raw(indent)
            };
            vec![lead, Span::styled(text, style)]
        })
        .collect()
}

/// `recap` while the agent is working, waiting, compacting or unseen; `recap_seen` once you
/// have seen it (interface spec 6.2).
fn recap_color(theme: &Theme, a: &AgentEntry) -> Color {
    let busy = matches!(
        a.state,
        AgentState::Working | AgentState::Waiting | AgentState::Compacting
    );
    if a.unseen || busy {
        color(theme, Role::Recap)
    } else {
        color(theme, Role::RecapSeen)
    }
}

/// `text` broken on spaces into at most `RECAP_LINES` lines of `room` cells. The last line
/// takes everything that is left and ends in an ellipsis, so a long recap never stops
/// mid-sentence with no mark that it was cut.
fn wrap(text: &str, room: usize) -> Vec<String> {
    if room == 0 {
        return Vec::new();
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    let mut lines: Vec<String> = Vec::new();
    let mut at = 0;
    while at < words.len() && lines.len() + 1 < RECAP_LINES {
        let mut line = String::new();
        while let Some(word) = words.get(at) {
            let candidate = if line.is_empty() {
                (*word).to_string()
            } else {
                format!("{line} {word}")
            };
            if display_width(&candidate) > room {
                break;
            }
            line = candidate;
            at += 1;
        }
        if line.is_empty() {
            // One word wider than the whole line. The last line takes it and cuts it, which
            // is the only thing that fits.
            break;
        }
        lines.push(line);
    }
    if at < words.len() {
        lines.push(truncate_with_ellipsis(&words[at..].join(" "), room));
    }
    lines
}

/// `12 min ago`, the way the artboard writes it. Both sides are instants, so a record stamped
/// in one offset and a clock reading in another still measure the same distance apart.
///
/// A timestamp that will not parse reads as nothing, never as `0 min ago` (principle 4).
pub fn relative_time(then: &str, now: DateTime<Local>) -> String {
    let Ok(then) = DateTime::parse_from_rfc3339(then) else {
        return String::new();
    };
    match now.timestamp() - then.timestamp() {
        // A stamp in the future falls here too, so a clock that runs ahead reads as
        // `just now` rather than a negative age.
        s if s < 60 => "just now".to_string(),
        s if s < 3600 => format!("{} min ago", s / 60),
        s if s < 86_400 => format!("{} h ago", s / 3600),
        s => format!("{} d ago", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::list_box::filter_rows;
    use domux_core::facts::FactState;
    use domux_core::ids::AgentId;
    use domux_core::model::agent::{AgentKind, AgentState};
    use ratatui::style::Modifier;

    /// The frame's clock as an instant, not a wall-clock reading, so every row below reads
    /// the same whatever timezone the suite runs in.
    fn now() -> chrono::DateTime<chrono::Local> {
        chrono::DateTime::parse_from_rfc3339("2026-09-04T14:32:00+00:00")
            .unwrap()
            .with_timezone(&chrono::Local)
    }

    /// One agent, with the place and recap the view would have looked up.
    fn entry(state: AgentState, name: Option<&str>, kind: AgentKind) -> AgentEntry {
        AgentEntry {
            id: AgentId("a_5e21".into()),
            pane_name: None,
            kind,
            name: name.map(String::from),
            state,
            unseen: false,
            recap: Some(
                "Replaced three session checks with one guard in auth/middleware.go.".into(),
            ),
            workspace: WorkspaceId("w_c3a1".into()),
            project: "audrey-app".into(),
            machine: None,
            dimmed: false,
            place_with_tab: "audrey-app › auth cleanup › pr1".into(),
            place_without_tab: "audrey-app › auth cleanup".into(),
            place_in_project: "auth cleanup › pr1".into(),
            last_activity_at: "2026-09-04T14:20:00+00:00".into(),
            word: "Percolating",
            branch: None,
            pr: None,
            number: None,
            pane: Some(PaneId("p_0001".into())),
            tab: Some(TabId("t_0001".into())),
            mark: Some(PaneMark::Whole),
        }
    }

    fn view(entries: Vec<AgentEntry>) -> AgentsView {
        AgentsView {
            agents: entries,
            // `frame_at(4)` is `✶`, the glyph every row below is written against.
            tick: 4,
            now: now(),
            focused: None,
        }
    }

    /// The agents overlay's rows that carry a key, built to `width` cells of text and with the
    /// group indent taken off.
    ///
    /// The grouping is one thing and the row grammar is another, and every test below but the
    /// two that name grouping is about the grammar. So the header and the indent are added by
    /// `rows` and taken off here, and a test that asks what a working row says reads the same
    /// string it read before MUX-21 put a project over it.
    fn overlay_rows(v: &AgentsView, width: u16) -> Vec<ListRow> {
        rows(Theme::domux(), v, RowForm::Overlay, width + INDENT as u16)
            .into_iter()
            .filter(|r| r.key.is_some())
            .map(|r| {
                r.map_lines(|line| {
                    let mut spans = line.spans;
                    if spans.first().is_some_and(|s| s.content == "  ") {
                        spans.remove(0);
                    }
                    Line::from(spans)
                })
            })
            .collect()
    }

    /// The row's lines as plain text, for reading a failure.
    fn text(row: &ListRow) -> Vec<String> {
        row.lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|s| s.content.to_string())
                    .collect::<String>()
            })
            .collect()
    }

    #[test]
    fn a_working_named_agent_reads_name_then_glyph_and_word_over_the_place_and_recap() {
        let v = view(vec![entry(
            AgentState::Working,
            Some("auth-cleanup"),
            AgentKind::Claude,
        )]);
        let rows = overlay_rows(&v, 72);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            text(&rows[0]),
            vec![
                "■ auth-cleanup ✶ Percolating…",
                "claude · auth cleanup › pr1",
                "※ Replaced three session checks with one guard in auth/middleware.go.",
            ]
        );
        let name = &rows[0].lines[0].spans[2];
        assert_eq!(name.content, "auth-cleanup");
        assert_eq!(
            name.style.fg,
            Some(Color::Rgb(0xcd, 0xd6, 0xf4)),
            "a name reads in text; the overlay says the kind on line 2 instead (MUX-42)"
        );
        assert!(name.style.add_modifier.contains(Modifier::BOLD), "and bold");
        let two = &rows[0].lines[1].spans;
        assert_eq!(
            two[0].style.fg,
            Some(Color::Rgb(0xde, 0x73, 0x56)),
            "the kind's own colour"
        );
        assert_eq!(
            two[1].style.fg,
            Some(Color::Rgb(0x45, 0x47, 0x5a)),
            "the separator"
        );
        assert_eq!(
            two[2].style.fg,
            Some(Color::Rgb(0x7f, 0x84, 0x9c)),
            "the place in the agents overlay"
        );
    }

    /// The number a key opens sits in the row's last cell, in the corner's faint colour, and a
    /// number past what a key reaches is not drawn (decision record 0064).
    #[test]
    fn a_numbered_agent_row_ends_in_its_number_in_the_faint_colour() {
        let mut a = entry(AgentState::Idle, Some("auth-cleanup"), AgentKind::Claude);
        a.number = Some(3);
        let v = view(vec![a]);
        for form in [RowForm::Nested, RowForm::NestedWide] {
            let row = one_row(Theme::domux(), &v.agents[0], &v, form, 30, true);
            let line = &text(&row)[0];
            assert_eq!(line, &format!("└ ■ auth-cleanup{}3", " ".repeat(13)));
            assert_eq!(display_width(line), 30, "{form:?}: the row's whole width");
            let digit = row.lines[0].spans.last().unwrap();
            assert_eq!(
                digit.style.fg,
                Some(color(Theme::domux(), Role::FaintText)),
                "{form:?}"
            );
        }
        // A long name gives way to the number, not the other way round.
        let mut a = entry(
            AgentState::Idle,
            Some("a-session-name-far-too-long-for-the-row"),
            AgentKind::Claude,
        );
        a.number = Some(9);
        let v = view(vec![a]);
        let row = one_row(Theme::domux(), &v.agents[0], &v, RowForm::Nested, 20, true);
        assert_eq!(text(&row)[0], "└ ■ a-session-nam… 9");
        let mut a = entry(AgentState::Idle, Some("auth-cleanup"), AgentKind::Claude);
        a.number = Some(10);
        let v = view(vec![a]);
        let row = one_row(Theme::domux(), &v.agents[0], &v, RowForm::Nested, 30, true);
        assert_eq!(text(&row)[0], "└ ■ auth-cleanup", "no key reaches 10");
    }

    /// While the number is not shown its cells stay, so a name the number shortened is the
    /// same name with the number gone, and nothing moves when the reader presses cmd (decision
    /// record 0065).
    #[test]
    fn a_hidden_number_keeps_its_cells() {
        let mut a = entry(
            AgentState::Idle,
            Some("a-session-name-far-too-long-for-the-row"),
            AgentKind::Claude,
        );
        a.number = Some(9);
        let v = view(vec![a]);
        for form in [RowForm::Nested, RowForm::NestedWide] {
            let shown = one_row(Theme::domux(), &v.agents[0], &v, form, 20, true);
            let hidden = one_row(Theme::domux(), &v.agents[0], &v, form, 20, false);
            assert_eq!(text(&shown)[0], "└ ■ a-session-nam… 9", "{form:?}");
            assert_eq!(text(&hidden)[0], "└ ■ a-session-nam…", "{form:?}");
        }
    }

    /// MUX-42: the default Navigator sidebar row (`RowForm::Nested`) has no second line and no
    /// tail, so it was the one surface with nothing left once a renamed agent went idle: no
    /// glyph, no colour, nothing to say which kind it was.
    #[test]
    fn a_renamed_idle_agent_keeps_its_kind_colour_in_the_nested_row() {
        let v = view(vec![entry(
            AgentState::Idle,
            Some("auth-cleanup"),
            AgentKind::Codex,
        )]);
        let row = one_row(Theme::domux(), &v.agents[0], &v, RowForm::Nested, 72, true);
        let label = &row.lines[0].spans[3];
        assert_eq!(label.content, "auth-cleanup");
        assert_eq!(
            label.style.fg,
            Some(Color::Rgb(0x89, 0xb4, 0xfa)),
            "the kind's colour survives the rename, even idle in the default Navigator row"
        );
    }

    #[test]
    fn an_unnamed_agent_puts_the_kind_on_line_1_and_the_place_alone_on_line_2() {
        let v = view(vec![entry(AgentState::Working, None, AgentKind::Codex)]);
        let rows = overlay_rows(&v, 72);
        assert_eq!(text(&rows[0])[0], "■ codex ✶ Percolating…");
        assert_eq!(
            text(&rows[0])[1],
            "auth cleanup › pr1",
            "the project is on the header, not on the row (MUX-21)"
        );
        let label = &rows[0].lines[0].spans[2];
        assert_eq!(label.content, "codex");
        assert_eq!(
            label.style.fg,
            Some(Color::Rgb(0x89, 0xb4, 0xfa)),
            "a kind standing in"
        );
        assert!(
            label.style.add_modifier.contains(Modifier::BOLD),
            "and bold"
        );
    }

    #[test]
    fn the_sidebar_form_drops_the_tab_the_recap_and_the_word() {
        let v = view(vec![entry(
            AgentState::Working,
            Some("auth-cleanup"),
            AgentKind::Claude,
        )]);
        let rows = rows(Theme::domux(), &v, RowForm::Sidebar, 36);
        assert_eq!(
            text(&rows[0]),
            vec!["■ auth-cleanup ✶", "claude · audrey-app › auth cleanup"]
        );
        assert_eq!(
            rows[0].lines[1].spans[2].style.fg,
            Some(Color::Rgb(0x6c, 0x70, 0x86)),
            "the sidebar's place is dimmer than the agents overlay's"
        );
    }

    #[test]
    fn waiting_and_idle_rows_carry_no_state_word() {
        for (state, line) in [
            (AgentState::Waiting, "■ auth-cleanup ◉"),
            (AgentState::Idle, "■ auth-cleanup"),
        ] {
            let v = view(vec![entry(state, Some("auth-cleanup"), AgentKind::Claude)]);
            assert_eq!(text(&overlay_rows(&v, 72)[0])[0], line, "{state}");
        }
    }

    #[test]
    fn compacting_reads_its_own_arrow_and_word_in_its_own_colours() {
        let v = view(vec![entry(
            AgentState::Compacting,
            Some("auth-cleanup"),
            AgentKind::Claude,
        )]);
        let rows = overlay_rows(&v, 72);
        assert_eq!(text(&rows[0])[0], "■ auth-cleanup ↓ Compacting…");
        let spans = &rows[0].lines[0].spans;
        assert!(
            spans.iter().all(|s| s.content != DOT),
            "compacting draws no dot; the arrow and the word say it"
        );
        // The mark and its blank, the name, the gap, the arrow and its space, then one span per
        // character of "Compacting…".
        let word: Vec<Option<Color>> = spans[6..].iter().map(|s| s.style.fg).collect();
        assert_eq!(
            word,
            lit_by(
                theme::Shimmer {
                    dim: (0x6f, 0x6f, 0xcf),
                    bright: (0xd8, 0xd8, 0xff)
                },
                word.len(),
                4
            )
        );
    }

    /// MUX-48: a compacting row draws a down arrow that holds still while its colour breathes,
    /// where a working row turns the star. In the sidebar, where neither carries a word, that
    /// is what tells the two apart. The breath runs from the band's dim end through the
    /// `compacting` colour to its bright end and back, in every form.
    #[test]
    fn a_compacting_arrow_stands_still_and_breathes_through_its_three_colours() {
        let arrow_at = |tick: u64, form: RowForm| {
            let mut v = view(vec![entry(
                AgentState::Compacting,
                Some("auth-cleanup"),
                AgentKind::Claude,
            )]);
            v.tick = tick;
            let row = one_row(Theme::domux(), &v.agents[0], &v, form, 72, true);
            let arrow = row.lines[0]
                .spans
                .iter()
                .find(|s| s.content == "↓")
                .unwrap_or_else(|| panic!("an arrow at tick {tick} in {form:?}: {:?}", text(&row)))
                .clone();
            arrow.style.fg
        };
        let quarter = crate::render::shimmer::BREATH_TICKS / 4;
        for form in [
            RowForm::Nested,
            RowForm::NestedWide,
            RowForm::Sidebar,
            RowForm::Overlay,
        ] {
            assert_eq!(
                arrow_at(0, form),
                Some(Color::Rgb(0x6f, 0x6f, 0xcf)),
                "{form:?}: the dim end first"
            );
            assert_eq!(
                arrow_at(quarter, form),
                Some(Color::Rgb(0xaf, 0xaf, 0xff)),
                "{form:?}: the compacting colour a quarter of a breath in"
            );
            assert_eq!(
                arrow_at(quarter * 2, form),
                Some(Color::Rgb(0xd8, 0xd8, 0xff)),
                "{form:?}: the bright end half way"
            );
            assert_eq!(
                arrow_at(quarter * 3, form),
                Some(Color::Rgb(0xaf, 0xaf, 0xff)),
                "{form:?}: the compacting colour on the way back"
            );
        }
    }

    /// The colours a band gives a word of `len` characters at `tick`, which is what a working
    /// row draws it in.
    fn lit_by(band: theme::Shimmer, len: usize, tick: u64) -> Vec<Option<Color>> {
        (0..len)
            .map(|i| Some(band.at(crate::render::shimmer::lit(len, i, tick))))
            .collect()
    }

    /// The band runs along the word, so no two characters in a row are lit the same and the
    /// whole word is somewhere between the two ends of the kind's own band (MUX-26).
    ///
    /// The glyph is not in it: it is the kind's colour, and the band would take it out of the
    /// column of colour every other glyph on the screen stands in.
    #[test]
    fn a_working_word_is_lit_by_a_band_that_moves_with_the_tick() {
        let word_of = |tick: u64| {
            let mut v = view(vec![entry(
                AgentState::Working,
                Some("auth-cleanup"),
                AgentKind::Claude,
            )]);
            v.tick = tick;
            let rows = overlay_rows(&v, 72);
            let spans = rows[0].lines[0].spans.clone();
            // The mark and its blank, the name, the gap, the glyph and its space, then one span
            // per character of "Percolating…".
            (
                spans[4].style.fg,
                spans[6..].iter().map(|s| s.style.fg).collect::<Vec<_>>(),
            )
        };
        // Tick 10 has the band in the middle of a twelve character word, which is where it
        // has characters on both sides of it to be brighter than.
        let (glyph, word) = word_of(10);
        assert_eq!(
            glyph,
            Some(Color::Rgb(0xde, 0x73, 0x56)),
            "the glyph is the kind's colour"
        );
        assert_eq!(word.len(), 12, "one span per character of Percolating…");
        assert_eq!(
            word,
            lit_by(
                theme::Shimmer {
                    dim: (0xb8, 0x5e, 0x47),
                    bright: (0xff, 0xc9, 0xb0)
                },
                12,
                10
            ),
            "the word is lit by the kind's band"
        );
        assert!(
            word.iter().collect::<std::collections::HashSet<_>>().len() > 3,
            "and not all of it the same: {word:?}"
        );
        assert_ne!(
            word,
            word_of(11).1,
            "a tick later the band has moved along it"
        );
    }

    #[test]
    fn an_unknown_row_stands_the_kind_in_dimmed_and_says_unknown() {
        let mut e = entry(AgentState::Unknown, None, AgentKind::Claude);
        e.recap = None;
        let v = view(vec![e]);
        let rows = overlay_rows(&v, 72);
        assert_eq!(
            text(&rows[0]),
            vec!["■ claude unknown", "auth cleanup › pr1"]
        );
        let label = &rows[0].lines[0].spans[2];
        assert_eq!(label.content, "claude");
        assert_eq!(
            label.style.fg,
            Some(Color::Rgb(0x6c, 0x70, 0x86)),
            "the kind stands in dimmed, not in its own colour"
        );
    }

    /// The two sidebar forms and the switcher draw a working or compacting row's glyph without
    /// its word; the agents overlay keeps the word (decision records 0038 and 0061). The glyph
    /// is the same in every form: the star's frame while working, the arrow while compacting
    /// (decision record 0050).
    #[test]
    fn the_navigator_forms_draw_the_glyph_alone_and_the_agents_overlay_keeps_the_word() {
        for (state, glyph, word) in [
            (AgentState::Working, "✶", "Percolating…"),
            (AgentState::Compacting, "↓", "Compacting…"),
        ] {
            let v = view(vec![entry(state, Some("auth-cleanup"), AgentKind::Claude)]);
            let first = |form: RowForm| {
                text(&one_row(Theme::domux(), &v.agents[0], &v, form, 72, true))[0].clone()
            };
            assert_eq!(
                first(RowForm::Nested),
                format!("└ ■ auth-cleanup {glyph}"),
                "{state}"
            );
            assert_eq!(
                first(RowForm::Sidebar),
                format!("■ auth-cleanup {glyph}"),
                "{state}"
            );
            assert_eq!(
                first(RowForm::Overlay),
                format!("■ auth-cleanup {glyph} {word}"),
                "{state}"
            );
            assert_eq!(
                first(RowForm::NestedWide),
                format!("└ ■ auth-cleanup {glyph}"),
                "{state}: the switcher dropped the word too (MUX-55)"
            );
        }
    }

    fn a_pull_request(state: FactState) -> Fact {
        Fact::new(
            "PR#1287",
            Some(state),
            "2026-09-04T14:30:00+00:00",
            std::time::Duration::from_secs(600),
        )
    }

    /// The switcher says the branch and pull request of an agent working in a worktree of its
    /// own, where the kind, the tab and the pane used to be. A name keeps the kind's colour, as
    /// it does in the sidebar (MUX-55, decision record 0061).
    #[test]
    fn the_switcher_row_says_the_agent_s_own_branch_and_pull_request_after_the_glyph() {
        let mut e = entry(
            AgentState::Working,
            Some("audit-planning"),
            AgentKind::Claude,
        );
        e.pane_name = Some("claude".into());
        e.branch = Some("feature/eng-533-session-polish".into());
        e.pr = Some(a_pull_request(FactState::Open));
        let v = view(vec![e]);
        let row = one_row(
            Theme::domux(),
            &v.agents[0],
            &v,
            RowForm::NestedWide,
            80,
            true,
        );
        assert_eq!(
            text(&row)[0],
            "└ ■ audit-planning ✶  feature/eng-533-session-polish · PR#1287"
        );
        let spans = &row.lines[0].spans;
        let theme = Theme::domux();
        assert_eq!(
            spans[3].style.fg,
            Some(theme::agent_color(theme, AgentKind::Claude)),
            "a name keeps the kind's colour, since nothing else on the row says the kind"
        );
        let branch = spans
            .iter()
            .find(|s| s.content.starts_with("feature/"))
            .unwrap();
        assert_eq!(branch.style.fg, Some(color(theme, Role::Branch)));
        let pr = spans.iter().find(|s| s.content == "PR#1287").unwrap();
        assert_eq!(pr.style.fg, Some(color(theme, Role::PrOpen)));
        assert!(
            !text(&row)[0].contains("claude"),
            "no kind, tab or pane on the row: {:?}",
            text(&row)[0]
        );
        assert!(
            row.filter_text.contains("feature/eng-533-session-polish")
                && row.filter_text.contains("pr#1287"),
            "/ finds an agent by its branch and its number: {}",
            row.filter_text
        );
    }

    /// An agent on its workspace's branch has no branch of its own to say, and the row adds
    /// nothing after the glyph.
    #[test]
    fn an_agent_on_its_workspace_s_branch_adds_nothing_after_the_glyph() {
        let v = view(vec![entry(AgentState::Idle, None, AgentKind::Codex)]);
        let row = one_row(
            Theme::domux(),
            &v.agents[0],
            &v,
            RowForm::NestedWide,
            80,
            true,
        );
        assert_eq!(text(&row)[0], "└ ■ codex");
    }

    /// A narrow switcher shortens the branch first, keeps the number whole, keeps the start of
    /// the name, and drops the tail entirely before it would draw the number in part.
    #[test]
    fn a_long_branch_gives_way_before_the_name_and_the_number() {
        let mut e = entry(
            AgentState::Waiting,
            Some("audit-planning-phase"),
            AgentKind::Claude,
        );
        e.branch = Some("feature/eng-533-537-538-session-polish".into());
        e.pr = Some(a_pull_request(FactState::Draft));
        let v = view(vec![e]);
        let at = |width: u16| {
            text(&one_row(
                Theme::domux(),
                &v.agents[0],
                &v,
                RowForm::NestedWide,
                width,
                true,
            ))[0]
                .clone()
        };
        let row = at(48);
        assert!(
            row.starts_with("└ ■ audit-planning-… ◉  feature/") && row.ends_with("… · PR#1287"),
            "{row:?}"
        );
        assert!(row.contains("feature/"), "{row:?}");
        assert!(display_width(&row) <= 48, "{row:?}");
        let narrow = at(24);
        assert!(
            !narrow.contains("PR#"),
            "no room for the number, so no tail: {narrow:?}"
        );
        assert!(narrow.starts_with("└ ■ audit-planning"), "{narrow:?}");
    }

    /// A dot is drawn only while an agent is waiting on you (decision record 0030). Every other
    /// state draws none: working and compacting say themselves with the glyph and the word, idle
    /// has nothing to report, and unknown says so in a word.
    ///
    /// The colour is `unseen`'s: red until you have looked at the agent's pane, grey after
    /// (decision record 0052). An agent that is still stopped keeps its dot either way, so the
    /// row never reads as idle while the agent is blocked.
    #[test]
    fn a_dot_is_drawn_for_waiting_and_for_no_other_state() {
        const RED: Color = Color::Rgb(0xf3, 0x8b, 0xa8);
        const GREY: Color = Color::Rgb(0x6c, 0x70, 0x86);
        let cases = [
            (AgentState::Waiting, true, Some(RED)),
            (AgentState::Waiting, false, Some(GREY)),
            (AgentState::Working, false, None),
            (AgentState::Idle, true, None),
            (AgentState::Idle, false, None),
            (AgentState::Compacting, false, None),
            (AgentState::Unknown, false, None),
        ];
        for (state, unseen, want) in cases {
            let mut e = entry(state, Some("x"), AgentKind::Claude);
            e.unseen = unseen;
            let rows = overlay_rows(&view(vec![e]), 72);
            let spans = &rows[0].lines[0].spans;
            let dot = spans.iter().find(|s| s.content == DOT);
            assert_eq!(dot.is_some(), want.is_some(), "{state} unseen={unseen}");
            if let Some(dot) = dot {
                assert_eq!(dot.style.fg, want, "{state} unseen={unseen}");
                assert_ne!(
                    spans[0].content, DOT,
                    "the dot follows the name rather than leading the row"
                );
            }
        }
    }

    #[test]
    fn a_recap_wraps_onto_a_second_line_indented_two_spaces_and_stops_at_two() {
        let mut e = entry(AgentState::Idle, Some("auth-cleanup"), AgentKind::Claude);
        e.recap = Some("Replaced three session checks with one guard in auth middleware and then rewrote the token refresh path so the retry budget is shared across every caller of the client".into());
        let v = view(vec![e]);
        let rows = overlay_rows(&v, 60);
        let lines = text(&rows[0]);
        assert_eq!(lines.len(), 4, "name, place, recap, wrapped recap");
        assert!(lines[2].starts_with("※ "));
        assert!(
            lines[3].starts_with("  "),
            "the wrap is indented two spaces: {:?}",
            lines[3]
        );
        assert!(
            lines[3].ends_with('…'),
            "a recap longer than two lines ends in an ellipsis: {:?}",
            lines[3]
        );
        for l in &lines {
            assert!(
                domux_core::text::display_width(l) <= 60,
                "{l:?} is wider than the box"
            );
        }
    }

    #[test]
    fn a_recap_is_brighter_until_it_is_seen() {
        let mut e = entry(AgentState::Waiting, Some("x"), AgentKind::Claude);
        e.unseen = true;
        let bright = overlay_rows(&view(vec![e.clone()]), 72);
        assert_eq!(
            bright[0].lines[2].spans[1].style.fg,
            Some(Color::Rgb(0xdd, 0xca, 0xf7))
        );
        assert!(
            bright[0].lines[2].spans[1]
                .style
                .add_modifier
                .contains(Modifier::ITALIC),
            "a recap is italic"
        );
        let mut seen = e.clone();
        seen.state = AgentState::Idle;
        seen.unseen = false;
        let dim = overlay_rows(&view(vec![seen]), 72);
        assert_eq!(
            dim[0].lines[2].spans[1].style.fg,
            Some(Color::Rgb(0xa6, 0xad, 0xc8))
        );
        // Unseen carries the brightness on its own, on a state that would not: an idle row
        // you have not looked at yet reads the same as a waiting one.
        let mut idle_unseen = e.clone();
        idle_unseen.state = AgentState::Idle;
        let bright_idle = overlay_rows(&view(vec![idle_unseen]), 72);
        assert_eq!(
            bright_idle[0].lines[2].spans[1].style.fg,
            Some(Color::Rgb(0xdd, 0xca, 0xf7))
        );
    }

    #[test]
    fn relative_time_reads_the_way_the_artboard_writes_it() {
        let n = now();
        assert_eq!(relative_time("2026-09-04T14:32:00+00:00", n), "just now");
        assert_eq!(relative_time("2026-09-04T14:31:10+00:00", n), "just now");
        assert_eq!(relative_time("2026-09-04T14:31:00+00:00", n), "1 min ago");
        assert_eq!(relative_time("2026-09-04T14:20:00+00:00", n), "12 min ago");
        assert_eq!(relative_time("2026-09-04T11:32:00+00:00", n), "3 h ago");
        assert_eq!(relative_time("2026-09-02T14:32:00+00:00", n), "2 d ago");
        assert_eq!(relative_time("not a timestamp", n), "");
        // A hook stamped by a clock that runs ahead reads as `just now`, not a negative age.
        assert_eq!(relative_time("2026-09-04T14:40:00+00:00", n), "just now");
        // Both sides of the hour and of the day, so an off-by-one at either edge fails.
        assert_eq!(relative_time("2026-09-04T13:32:01+00:00", n), "59 min ago");
        assert_eq!(relative_time("2026-09-04T13:32:00+00:00", n), "1 h ago");
        assert_eq!(relative_time("2026-09-03T14:32:01+00:00", n), "23 h ago");
        assert_eq!(relative_time("2026-09-03T14:32:00+00:00", n), "1 d ago");
    }

    #[test]
    fn a_long_name_and_place_are_cut_by_grapheme_and_never_overflow_the_sidebar() {
        let mut e = entry(
            AgentState::Working,
            Some("漢字 a very long session name 👍🏽 indeed"),
            AgentKind::Claude,
        );
        e.place_without_tab = "a-very-long-project-name › a very long workspace name".into();
        // 34, which is `list_box::content_width` of the sidebar's 38: the border takes a
        // column each side and the box's pad takes another, and the drawing cuts anything
        // wider, so a row built to 36 would be cut by the drawing rather than laid out.
        let rows = rows(Theme::domux(), &view(vec![e]), RowForm::Sidebar, 34);
        for l in text(&rows[0]) {
            assert!(domux_core::text::display_width(&l) <= 34, "{l:?}");
        }
    }

    #[test]
    fn every_row_leads_with_its_pane_mark_then_its_name_and_carries_the_agents_id_as_its_key() {
        let v = view(vec![entry(AgentState::Idle, None, AgentKind::Opencode)]);
        let rows = overlay_rows(&v, 72);
        assert_eq!(rows[0].key.as_deref(), Some("a_5e21"));
        assert!(
            rows[0].filter_text.contains("opencode"),
            "the kind is what / matches when there is no name: {}",
            rows[0].filter_text
        );
        assert_eq!(
            rows[0].lines[0].spans[0].content, "■",
            "the pane mark leads"
        );
        assert_eq!(
            rows[0].lines[0].spans[2].content, "opencode",
            "then the label, and an idle row draws nothing after it"
        );
        assert_eq!(text(&rows[0])[0], "■ opencode");
    }

    #[test]
    fn two_agents_of_one_project_sit_under_one_header_with_a_blank_between_them() {
        let first = entry(AgentState::Waiting, Some("auth-cleanup"), AgentKind::Claude);
        let mut second = entry(AgentState::Idle, Some("billing-export"), AgentKind::Codex);
        second.id = AgentId("a_9c04".into());
        second.place_with_tab = "audrey-app › billing export › pr2".into();
        second.place_in_project = "billing export › pr2".into();
        let rows = rows(
            Theme::domux(),
            &view(vec![first, second]),
            RowForm::Overlay,
            72,
        );
        assert_eq!(rows.len(), 4, "a header, two agents and the blank between");
        assert!(
            rows[0].key.is_none(),
            "the header rests no cursor on itself"
        );
        assert!(text(&rows[0])[0].starts_with("AUDREY-APP "));
        assert_eq!(rows[1].key.as_deref(), Some("a_5e21"));
        assert_eq!(text(&rows[1])[0], "  ■ auth-cleanup ◉", "indented under it");
        assert!(rows[2].is_blank(), "{:?}", text(&rows[2]));
        assert_eq!(rows[3].key.as_deref(), Some("a_9c04"));
        assert_eq!(text(&rows[3])[0], "  ■ billing-export");
        // `/` changes what the list holds and never its shape: the filter drops these blanks
        // and rebuilds the same ones between the rows it keeps, header included.
        let both = filter_rows(&rows, "audrey-app");
        assert_eq!(both.len(), 4, "both agents still read the same way");
        assert_eq!(both[1].key.as_deref(), Some("a_5e21"));
        assert_eq!(both[3].key.as_deref(), Some("a_9c04"));
        let one = filter_rows(&rows, "billing");
        assert_eq!(
            one.len(),
            2,
            "one match keeps the header that names its place"
        );
        assert!(one[0].key.is_none());
        assert_eq!(one[1].key.as_deref(), Some("a_9c04"));
    }

    #[test]
    fn wide_rows_name_the_pane_after_the_tab() {
        let mut agent = entry(AgentState::Idle, None, AgentKind::Codex);
        agent.pane_name = Some("node".into());
        let view = view(vec![agent]);
        let wide = overlay_rows(&view, 72);
        assert_eq!(text(&wide[0])[1], "auth cleanup › pr1 › node");
        assert!(wide[0].filter_text.contains("node"));

        let narrow = rows(Theme::domux(), &view, RowForm::Sidebar, 34);
        assert_eq!(text(&narrow[0])[1], "audrey-app › auth cleanup");
    }

    /// Two projects are two groups, and the group order is the row order: the project holding
    /// the agent that most wants you comes first, not the one whose name sorts first.
    #[test]
    fn each_project_is_a_group_and_the_groups_follow_the_row_order() {
        let mut waiting = entry(AgentState::Waiting, Some("auth-cleanup"), AgentKind::Claude);
        waiting.project = "zebra-app".into();
        waiting.place_in_project = "main › pr1".into();
        let mut idle = entry(AgentState::Idle, Some("billing-export"), AgentKind::Codex);
        idle.id = AgentId("a_9c04".into());
        idle.project = "audrey-app".into();
        idle.place_in_project = "main › pr2".into();
        let rows = rows(
            Theme::domux(),
            &view(vec![waiting, idle]),
            RowForm::Overlay,
            72,
        );
        assert_eq!(rows.len(), 5, "two headers, two agents, one blank between");
        assert!(text(&rows[0])[0].starts_with("ZEBRA-APP "));
        assert_eq!(rows[1].key.as_deref(), Some("a_5e21"));
        assert!(rows[2].is_blank());
        assert!(text(&rows[3])[0].starts_with("AUDREY-APP "));
        assert_eq!(rows[4].key.as_deref(), Some("a_9c04"));
    }

    /// The sidebar draws one flat list: 38 columns have no room for a header every few rows,
    /// and each row's own place line names the project there.
    #[test]
    fn the_sidebar_draws_no_headers_and_no_indent() {
        let mut second = entry(AgentState::Idle, Some("billing-export"), AgentKind::Codex);
        second.id = AgentId("a_9c04".into());
        let first = entry(AgentState::Waiting, Some("auth-cleanup"), AgentKind::Claude);
        let rows = rows(
            Theme::domux(),
            &view(vec![first, second]),
            RowForm::Sidebar,
            34,
        );
        assert_eq!(rows.len(), 3, "two agents and the blank between them");
        assert_eq!(text(&rows[0])[0], "■ auth-cleanup ◉");
        assert_eq!(text(&rows[0])[1], "claude · audrey-app › auth cleanup");
    }

    /// A record whose workspace the model no longer holds has no project to head it, so its
    /// rows take no header and no indent rather than an empty one (principle 4).
    #[test]
    fn a_record_with_no_project_takes_no_header() {
        let mut e = entry(AgentState::Idle, Some("orphan"), AgentKind::Claude);
        e.project = String::new();
        let rows = rows(Theme::domux(), &view(vec![e]), RowForm::Overlay, 72);
        assert_eq!(rows.len(), 1);
        assert_eq!(text(&rows[0])[0], "■ orphan");
    }

    #[test]
    fn a_recap_that_ends_on_the_second_line_carries_no_ellipsis() {
        let mut e = entry(AgentState::Idle, Some("auth-cleanup"), AgentKind::Claude);
        e.recap = Some(
            "Replaced three session checks with one guard in auth middleware and then \
             rewrote the token refresh"
                .into(),
        );
        let lines = text(&overlay_rows(&view(vec![e]), 60)[0]);
        assert_eq!(lines.len(), 4);
        assert_eq!(
            lines[2],
            "※ Replaced three session checks with one guard in auth"
        );
        assert_eq!(lines[3], "  middleware and then rewrote the token refresh");
    }
    /// A row whose tab layout is not known draws a blank cell where the mark goes, so the name
    /// keeps its column and nothing is guessed (decision record 0076).
    #[test]
    fn pane_mark_is_a_blank_cell_when_the_layout_is_not_known() {
        let mut e = entry(AgentState::Idle, Some("auth-cleanup"), AgentKind::Claude);
        e.mark = None;
        let v = view(vec![e]);
        let row = one_row(Theme::domux(), &v.agents[0], &v, RowForm::Nested, 30, true);
        assert_eq!(text(&row)[0], "└   auth-cleanup");
        assert_eq!(text(&overlay_rows(&v, 72)[0])[0], "  auth-cleanup");
    }

    /// Each mark is the glyph of where its pane sits, in `dim_text`, and the other agent of the
    /// tab whose focused pane holds an agent draws its mark in `accent` (decision record 0076).
    #[test]
    fn pane_mark_is_accent_only_on_the_other_agent_of_the_focused_pane_s_tab() {
        let pane = |id: &str| Some(PaneId(id.into()));
        let mut left = entry(AgentState::Idle, Some("left"), AgentKind::Claude);
        left.pane = pane("p_0001");
        left.mark = Some(PaneMark::Left);
        let mut right = entry(AgentState::Idle, Some("right"), AgentKind::Codex);
        right.id = AgentId("a_0002".into());
        right.pane = pane("p_0002");
        right.mark = Some(PaneMark::Right);
        let mut other = entry(AgentState::Idle, Some("other"), AgentKind::Claude);
        other.id = AgentId("a_0003".into());
        other.pane = pane("p_0003");
        other.tab = Some(TabId("t_0002".into()));
        let theme = Theme::domux();
        let mark_of = |v: &AgentsView, i: usize| {
            let row = one_row(theme, &v.agents[i], v, RowForm::Nested, 30, true);
            row.lines[0].spans[1].clone()
        };
        let unfocused = view(vec![left.clone(), right.clone(), other.clone()]);
        let focused = unfocused.for_client(pane("p_0002"));
        assert_eq!(mark_of(&focused, 0).content, "◧");
        assert_eq!(mark_of(&focused, 1).content, "◨");
        assert_eq!(
            mark_of(&focused, 0).style.fg,
            Some(color(theme, Role::Accent)),
            "the other half of the focused tab"
        );
        assert_eq!(
            mark_of(&focused, 1).style.fg,
            Some(color(theme, Role::DimText)),
            "the focused agent's own mark"
        );
        assert_eq!(
            mark_of(&focused, 2).style.fg,
            Some(color(theme, Role::DimText)),
            "an agent in another tab"
        );
        for i in 0..3 {
            assert_eq!(
                mark_of(&unfocused, i).style.fg,
                Some(color(theme, Role::DimText)),
                "no focused pane, no accent"
            );
        }
        // A focused pane that holds no agent accents nothing, though its tab holds two.
        let empty = unfocused.for_client(pane("p_0009"));
        assert_eq!(
            mark_of(&empty, 0).style.fg,
            Some(color(theme, Role::DimText))
        );
    }

    /// The switcher's recap sits under the name, past the corner and the pane mark.
    #[test]
    fn the_switcher_recap_sits_under_the_name_after_the_pane_mark() {
        let v = view(vec![entry(
            AgentState::Idle,
            Some("auth-cleanup"),
            AgentKind::Claude,
        )]);
        let row = one_row(
            Theme::domux(),
            &v.agents[0],
            &v,
            RowForm::NestedWide,
            80,
            true,
        );
        let lines = text(&row);
        assert_eq!(lines[0], "└ ■ auth-cleanup");
        assert!(lines[1].starts_with("    ※ Replaced"), "{:?}", lines[1]);
    }
}
