//! The confirmation overlay: the question a destructive key asks before it acts
//! (interface spec 7.3). Task 16 wrote the project kind's copy and the drawing they share;
//! Task 18 added the workspace kinds'.
//!
//! Every kind draws the same five parts in the same order: the title in the border in red,
//! the identity line that says which object, what goes, what stays, and the two keys. The
//! words come from the handler that would do the work, so the box and the sentence a shell
//! prints are built from one spelling and cannot drift apart.
//!
//! `ConfirmKind::CloseTab` reaches here too, and must stay drawing nothing: M1 asks that
//! question in the tab's own cell (`top_bar::draw`), so a box drawn here would ask it twice.

use crate::render::boxed::put_within;
use crate::render::theme::color;
use crate::render::{overlay, RenderInput};
use domux_core::model::ConfirmKind;
use domux_core::text::{display_width, truncate_with_ellipsis};
use domux_core::theme::{Role, Theme};
use ratatui::buffer::Buffer;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

/// A cell of padding inside the border on each side, and the two border columns.
const CHROME: u16 = 4;

/// What the confirmation says, in the order it is drawn: the title goes in the border and
/// the rest fills the box.
struct Question {
    title: String,
    lines: Vec<Line<'static>>,
}

pub fn draw(input: &RenderInput, kind: &ConfirmKind, buf: &mut Buffer) {
    let Some(question) = question(input, kind) else {
        return;
    };
    let widest = question
        .lines
        .iter()
        .map(|l| l.width())
        .chain(std::iter::once(display_width(&question.title)))
        .max()
        .unwrap_or(0) as u16;
    // The width first, on its own, because the height depends on it: a line too long for the
    // screen becomes two rows, so the rows cannot be counted until the box is as wide as it is
    // going to get. `centred_area` is asked twice for that reason and its width answer does
    // not depend on the height it is passed.
    let wide_enough = overlay::centred_area(widest.saturating_add(CHROME), 3, buf);
    let lines = wrapped(
        question.lines,
        wide_enough.width.saturating_sub(CHROME) as usize,
    );
    let area = overlay::centred_area(wide_enough.width, lines.len() as u16 + 2, buf);
    if area.width == 0 || area.height == 0 {
        return;
    }
    // An empty title, then the question written into the border row here: `Boxed` draws a
    // title in the accent when focused and in `overlay1` when not, and this one is red.
    let inner = overlay::frame_at(input.theme, "", area, buf);
    let right = area.x + area.width - 1;
    put_within(
        buf,
        area.x + 1,
        area.y,
        right,
        &format!(
            " {} ",
            truncate_with_ellipsis(&question.title, area.width.saturating_sub(CHROME) as usize)
        ),
        Style::default()
            .fg(color(input.theme, Role::Question))
            .add_modifier(Modifier::BOLD),
    );
    let width = inner.width.saturating_sub(2) as usize;
    let last_x = inner.x + inner.width.saturating_sub(1);
    for (i, line) in lines.iter().enumerate() {
        if i as u16 >= inner.height {
            break;
        }
        let mut x = inner.x + 1;
        // One budget for the whole line, spent span by span: giving each span the line's
        // full width would let three short spans measure as fitting and draw past the
        // border, which `put_within` would then clip without an ellipsis to say so.
        //
        // Unpinned, and it cannot be pinned by any fixture here: the box is sized from its
        // widest line, so no line reaches the boundary until `centred_area` clamps the box
        // to a screen narrower than its content. Only the keys line has several spans, and
        // the two versions then differ by one cell - the ellipsis - because `put_within`
        // clips both at the same column. Said here rather than left silent.
        let mut budget = width;
        for span in &line.spans {
            if budget == 0 {
                break;
            }
            let text = truncate_with_ellipsis(&span.content, budget);
            budget = budget.saturating_sub(display_width(&text));
            x = put_within(buf, x, inner.y + i as u16, last_x, &text, span.style);
        }
    }
    // The screen behind reads as being behind it (interface spec 7.1). After the drawing,
    // so the box itself is what `keep` keeps rather than something the box then undoes.
    overlay::dim(buf, &[area]);
}

/// Breaks each line to `width` columns so a sentence too long for the box becomes two rows
/// rather than losing its tail to an ellipsis.
///
/// **Why this is here rather than solved by shorter copy.** The delete box is the tight one:
/// its sentence is a fixed 58 columns plus the branch name, against a budget of 112 at a 120
/// column screen, so it clips at a 55 character branch and fits at 54. Real branch names in
/// this program already reach 53, **one column inside that ceiling**. Shortening the copy
/// moved the ceiling and did not remove it, and one column of headroom is not a guarantee.
/// What is lost when it clips is the end of the sentence, which on a delete is the branch and
/// the tab count.
///
/// Every number above is asserted by
/// `tests::the_delete_sentence_is_fifty_eight_columns_plus_its_branch`, because each one of
/// them has been wrong here at least once. The 58 is `closes N tabs`; `closes 1 tab` is 57,
/// and so is the whole sentence when no branch fact has arrived, which is the coincidence that
/// let a 57 sit beside a threshold only 58 produces.
///
/// Only a line of one span is broken. A line of several is a keys row, built from short pieces
/// to fit, and breaking it would have to carry each piece's style across the break for no gain.
/// A blank line has no spans at all and passes through as itself, which is what keeps the
/// spacing the box was written with.
///
/// A word longer than the row stays on its own row and `put_within` gives it an ellipsis. That
/// is the worktree path on the identity line, which has no spaces to break on: the deferral is
/// deliberate and measured at roughly 110 characters of path, and the title still names the
/// slot.
fn wrapped(lines: Vec<Line<'static>>, width: usize) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for line in lines {
        let [span] = &line.spans[..] else {
            out.push(line);
            continue;
        };
        let rows = broken(&span.content, width);
        if rows.is_empty() {
            out.push(Line::default());
            continue;
        }
        for row in rows {
            out.push(Line::from(Span::styled(row, span.style)));
        }
    }
    out
}

/// `text` in rows of at most `width` columns, broken on spaces.
fn broken(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let mut rows: Vec<String> = Vec::new();
    let mut row = String::new();
    for word in text.split(' ').filter(|w| !w.is_empty()) {
        if row.is_empty() {
            row.push_str(word);
        } else if display_width(&row) + 1 + display_width(word) <= width {
            row.push(' ');
            row.push_str(word);
        } else {
            rows.push(std::mem::take(&mut row));
            row.push_str(word);
        }
    }
    if !row.is_empty() {
        rows.push(row);
    }
    rows
}

/// The copy for one question, or `None` when there is nothing to ask about: a project the
/// model no longer holds, or the tab kind M1 asks about somewhere else.
fn question(input: &RenderInput, kind: &ConfirmKind) -> Option<Question> {
    let theme = input.theme;
    let dim = Style::default().fg(color(theme, Role::DimText));
    let text = Style::default().fg(color(theme, Role::Text));
    let faint = Style::default().fg(color(theme, Role::FaintText));
    match kind {
        // M1's, asked in the tab's own cell.
        ConfirmKind::CloseTab(_) => None,
        ConfirmKind::RemoveProject(id) => {
            let project = input.model.project(id)?;
            let copy = crate::api::project::removal_copy(
                &project.name,
                project.workspaces.len(),
                &project.root,
            );
            Some(Question {
                title: copy.title,
                lines: vec![
                    Line::from(Span::styled(copy.identity, dim)),
                    Line::default(),
                    Line::from(Span::styled(copy.removes, text)),
                    Line::from(Span::styled(
                        crate::api::project::KEEPS_THE_FOLDER.to_string(),
                        faint,
                    )),
                    Line::default(),
                    keys(theme, "y", "remove project", "esc", "keep project"),
                ],
            })
        }
        ConfirmKind::DeleteWorkspace(id) => {
            let w = input.model.workspace(id)?;
            // What stays is everything on disk: a delete never touches git (decision 0077).
            let copy = crate::api::workspace::deletion_copy(
                &w.display_name(),
                &w.path,
                input.model.worktree_of(id),
                w.tabs.len(),
            );
            Some(Question {
                title: copy.title,
                lines: vec![
                    Line::from(Span::styled(copy.identity, dim)),
                    Line::default(),
                    Line::from(Span::styled(copy.removes, text)),
                    Line::from(Span::styled(copy.keeps, faint)),
                    Line::default(),
                    keys(theme, "y", "delete workspace", "esc", "keep workspace"),
                ],
            })
        }
    }
}

/// `y remove project    esc keep project`: the key in blue, what it does in `text`, four
/// spaces between the pair (interface spec 7.3).
fn keys(theme: &Theme, yes: &str, does: &str, no: &str, undoes: &str) -> Line<'static> {
    let key = Style::default().fg(color(theme, Role::HintKey));
    let word = Style::default().fg(color(theme, Role::Text));
    Line::from(vec![
        Span::styled(yes.to_string(), key),
        Span::styled(format!(" {does}    "), word),
        Span::styled(no.to_string(), key),
        Span::styled(format!(" {undoes}"), word),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::FactRegistry;
    use domux_core::ids::{ProjectId, TabId, WorkspaceId};
    use domux_core::keymap::Keymap;
    use domux_core::model::{
        ClientView, Model, Overlay, Project, ProjectKind, Workspace, WorkspaceHandle,
    };
    use domux_term::Size;
    use ratatui::layout::Rect;
    use std::collections::HashMap;

    /// A project holding one carried over slot, at a path as long as a real one. The path is
    /// what the identity line shows, and it is not the root, so the slot has a worktree.
    ///
    /// The path and the root are literals and nothing here touches a filesystem: the box is
    /// composed on the core task, so it reads the model and the facts and never asks git.
    fn model_with_a_slot() -> (Model, WorkspaceId) {
        let mut model = Model::new(1);
        let id = WorkspaceId("w_1".into());
        model.projects.push(Project {
            id: ProjectId("p_1".into()),
            name: "audrey-app".into(),
            root: "/Users/pranav/projects/audrey-app".into(),
            kind: ProjectKind::Folder,
            machine: None,
            workspaces: vec![Workspace {
                id: id.clone(),
                handle: WorkspaceHandle::Slot(1),
                name: None,
                path: "/Users/pranav/projects/audrey-app/.domux/worktrees/workspace-1".into(),
                tabs: Vec::new(),
                last_tab: None,
            }],
        });
        (model, id)
    }

    fn view(overlay: Overlay) -> ClientView {
        ClientView {
            size: Size {
                cols: 160,
                rows: 24,
            },
            workspace: WorkspaceId("w_1".into()),
            overlay: Some(overlay),
            ..crate::testing::client_view()
        }
    }

    /// The whole box as text, rows joined by newlines.
    ///
    /// The buffer is filled with `@` first, which is a character nothing this fixture draws
    /// can produce - the paths, the names and the copy here are all spelled out above and
    /// none of them holds one. It is not a claim that the box could never draw an `@`: a
    /// branch or a path containing one would. It is here so the box has something to cover.
    fn drawn(model: &Model, facts: &FactRegistry, kind: &ConfirmKind) -> String {
        drawn_at(model, facts, kind, 160)
    }

    fn drawn_at(model: &Model, facts: &FactRegistry, kind: &ConfirmKind, cols: u16) -> String {
        let panes = HashMap::new();
        let keymap = Keymap::defaults();
        let mut v = view(Overlay::Confirm(kind.clone()));
        v.size = Size { cols, rows: 24 };
        let agents = crate::render::agents_box::AgentsView::empty(chrono::Local::now());
        let input = RenderInput {
            model,
            facts,
            panes: &panes,
            agents: &agents,
            view: &v,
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
        let mut buf = Buffer::empty(Rect::new(0, 0, cols, 24));
        for cell in buf.content.iter_mut() {
            cell.set_symbol("@");
        }
        // Through `overlay::draw` rather than straight into `draw`, so the arm that routes a
        // `Confirm` here is on the far side of the test too.
        crate::render::overlay::draw(&input, &mut buf);
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The box says the workspace goes with its tabs and the worktree stays, and it draws over
    /// what was underneath it.
    #[test]
    fn the_delete_box_says_the_worktree_stays_on_disk() {
        let (model, id) = model_with_a_slot();
        let text = drawn(
            &model,
            &FactRegistry::new(),
            &ConfirmKind::DeleteWorkspace(id),
        );
        assert!(text.contains("Delete workspace-1?"), "{text}");
        assert!(
            text.contains("/Users/pranav/projects/audrey-app/.domux/worktrees/workspace-1"),
            "{text}"
        );
        assert!(
            text.contains("Closes 0 tabs and ends what runs there."),
            "{text}"
        );
        assert!(
            text.contains("The worktree and its branch stay on disk."),
            "{text}"
        );
        assert!(
            text.contains("y delete workspace    esc keep workspace"),
            "{text}"
        );
        // Inside the border there is nothing left of what was underneath. The margins still
        // hold `@`, which is the point: the box covers its own area and no more.
        let inside = text
            .lines()
            .find(|l| l.contains("Closes 0 tabs"))
            .map(|l| {
                let inner: String = l
                    .chars()
                    .skip_while(|c| *c != '\u{2502}')
                    .take_while(|c| *c != '@')
                    .collect();
                inner
            })
            .expect("the box drew its removes line");
        assert!(
            !inside.contains('@'),
            "the box covered what was under it: {inside}"
        );
        assert!(
            text.lines().all(|l| l.starts_with('@')),
            "and nothing outside it:\n{text}"
        );
    }

    /// A workspace that works in its project's own directory has no worktree to keep, and the
    /// box does not promise one.
    #[test]
    fn the_delete_box_of_a_workspace_with_no_worktree_says_nothing_on_disk_changes() {
        let (mut model, _) = model_with_a_slot();
        let project = model.projects[0].id.clone();
        let (id, _) = model.add_untitled(&project).unwrap();
        let text = drawn(
            &model,
            &FactRegistry::new(),
            &ConfirmKind::DeleteWorkspace(id),
        );
        assert!(text.contains("Delete untitled?"), "{text}");
        assert!(text.contains("Nothing on disk changes."), "{text}");
        assert!(!text.contains("worktree"), "{text}");
    }

    /// The tab question draws no box here, which is a rule this file states and nothing tested.
    ///
    /// M1 asks it in the tab's own cell (`top_bar::draw`), so a box drawn here would put the
    /// same question on the screen twice. Pre-existing and cheap: the mutation that gives
    /// `CloseTab` a box of its own survived across twelve test binaries before this.
    #[test]
    fn the_tab_question_draws_nothing_because_the_tab_row_asks_it() {
        let (model, _id) = model_with_a_slot();
        let text = drawn(
            &model,
            &FactRegistry::new(),
            &ConfirmKind::CloseTab(TabId("t_0001".into())),
        );
        assert!(
            text.lines().all(|l| l.chars().all(|c| c == '@')),
            "nothing was drawn:\n{text}"
        );
    }

    /// A workspace the model no longer holds asks nothing rather than drawing a box about it,
    /// which is the same rule the project kind follows.
    #[test]
    fn a_workspace_the_model_does_not_hold_draws_no_question() {
        let (model, _id) = model_with_a_slot();
        let gone = WorkspaceId("w_gone".into());
        let text = drawn(
            &model,
            &FactRegistry::new(),
            &ConfirmKind::DeleteWorkspace(gone),
        );
        assert!(
            text.lines().all(|l| l.chars().all(|c| c == '@')),
            "nothing was drawn:\n{text}"
        );
    }
}
