//! `project.*`: register a path, list what is registered, and let one go.

use super::{ok, Ctx};
use crate::core::CoreJob;
use domux_core::api::{
    Ack, ApiError, ProjectAddParams, ProjectAdded, ProjectInfo, ProjectRemoveParams,
    ProjectRenameParams,
};
use domux_core::ids::{AgentId, ProjectId, WorkspaceId};
use domux_core::model::{ConfirmKind, Focus, Overlay, Project, ProjectKind, RegionKind};
use domux_core::text::projects_phrase;
use serde_json::Value;
use std::path::{Path, PathBuf};

/// What a project is: a repository, or a folder domux keeps workspaces beside. The word the
/// API answers with, in one place, so `project.list` and `project.add` cannot disagree.
pub fn kind_word(kind: &ProjectKind) -> &'static str {
    match kind {
        ProjectKind::Git { .. } => "git",
        ProjectKind::Folder => "folder",
    }
}

fn default_branch_of(kind: &ProjectKind) -> Option<String> {
    match kind {
        ProjectKind::Git { default_branch } => Some(default_branch.clone()),
        ProjectKind::Folder => None,
    }
}

/// Every registered project, in the order the model holds them.
pub fn list(ctx: &mut Ctx, _p: domux_core::api::NoParams) -> Result<Value, ApiError> {
    let projects: Vec<ProjectInfo> = ctx
        .model
        .projects
        .iter()
        .map(|p| ProjectInfo {
            id: p.id.clone(),
            name: p.name.clone(),
            root: p.root.clone(),
            kind: kind_word(&p.kind).to_string(),
            default_branch: default_branch_of(&p.kind),
            workspaces: p.workspaces.len(),
            machine: p.machine.clone(),
        })
        .collect();
    ok(projects)
}

/// Registers a path and adopts the worktrees it finds beside it.
///
/// Deciding what the path is means `git rev-parse`, `git symbolic-ref` and
/// `git worktree list`. Those are forks, and nothing that forks runs on the core task,
/// however fast it is. So the handler queues the reading and the reply travels with it
/// (decision record 0006); the model change happens in `Core::project_read`, back on the
/// core task, which is also where a path that is already registered is recognised, because
/// only the job knows the canonical path.
///
/// A path is made full before anything is queued (`full_path`), so the job reads the folder the
/// caller meant and the registered root is a full path.
///
/// `machine` never reaches this handler: `forward::route` sends a call that names a machine to
/// that machine's handler, without the field.
pub fn add(ctx: &mut Ctx, p: ProjectAddParams) -> Result<Value, ApiError> {
    let path = full_path(&p.path, ctx.deps.home.as_deref()).map_err(ApiError::invalid_params)?;
    ctx.jobs.push(CoreJob::ReadProject { path });
    ctx.defer_reply = true;
    // Discarded: `defer_reply` means the job's answer is the caller's answer. A key press
    // has no caller waiting, and reads this as "the key did what it says", which is true -
    // the reading has started, and a failure reaches the hint row from `Core::answer`.
    ok(Ack { ok: true })
}

/// `path` as the full path `project.add` reads, or the sentence the caller is told when it
/// cannot be made one.
///
/// `~` alone and `~/...` are read against `home`, the home of the user the server runs as,
/// which is what every shell means by them (decision 0072). A server started with no `HOME`
/// has none, and refuses them. A laptop that registers a folder on
/// a machine does not know the machine's home, and this is how the machine reads it.
///
/// Three refusals, because a path can fail to be full in three ways that each need their own
/// advice. A blank path is no path at all, and calling it relative printed a sentence that
/// started with a space. `~name` is another user's home in a shell, which the server does not
/// guess at. A relative path is refused rather than read against the server's own directory,
/// which is wherever the command that started it was typed (decision 0041). The CLI makes what
/// a person types full before it sends it; this is the guard for every other caller.
fn full_path(path: &str, home: Option<&Path>) -> Result<PathBuf, String> {
    if path.trim().is_empty() {
        return Err(
            "project.add needs a path; give the full path of the folder to register".to_string(),
        );
    }
    let under_home = path.strip_prefix("~/");
    if path == "~" || under_home.is_some() {
        let Some(home) = home else {
            return Err(format!(
                "the server does not know its home directory, so it cannot read {path}; give the full path"
            ));
        };
        return Ok(match under_home {
            Some(rest) => home.join(rest),
            None => home.to_path_buf(),
        });
    }
    if path.starts_with('~') {
        return Err(format!(
            "{path} starts with ~ and a name, which the server does not expand; write ~/ for its home, or give the full path"
        ));
    }
    if !Path::new(path).is_absolute() {
        return Err(format!(
            "{path} is a relative path, and the server cannot tell which directory it was typed in; give the full path"
        ));
    }
    Ok(PathBuf::from(path))
}

/// `1 workspace` or `2 workspaces`, so the question a reader is asked reads as a sentence.
fn workspaces_phrase(count: usize) -> String {
    match count {
        1 => "1 workspace".to_string(),
        n => format!("{n} workspaces"),
    }
}

/// What removing a project leaves alone. One sentence, written once: the API's refusal and
/// the confirmation overlay both say it, and a reader who sees one and then the other must
/// not be told two different things (principle 10, interface spec 7.3 and 12.8).
pub const KEEPS_THE_FOLDER: &str = "The folder and its worktrees stay on disk.";

/// What goes when a project is removed, as a noun phrase. The API lists it under the
/// question and the confirmation overlay puts it in a sentence, from this one spelling.
fn record_phrase(name: &str, workspaces: usize) -> String {
    format!(
        "the record of {name} and its {}",
        workspaces_phrase(workspaces)
    )
}

/// The refusal for a `project.remove` that names no project from outside a Projects box.
pub const REMOVE_NAMES_NONE: &str = "name a project to remove, or pass --all to remove every one";

/// The refusal for a `project.rename` that names no project from outside a Projects box.
pub const RENAME_NAMES_NONE: &str = "name a project to rename";

/// Gives a project a name of its own, which the Navigator, `project.list` and the resolver use
/// from then on (decision 0072). A blank name gives the project back its folder's name.
///
/// No name at all opens the name box, the way `workspace.rename` does, on the project named
/// or, with none named, on the project of the row under the cursor. That is `N` in the
/// Navigator. A shell has no cursor, so one that names no project is refused.
pub fn rename(ctx: &mut Ctx, p: ProjectRenameParams) -> Result<Value, ApiError> {
    let project = ctx.project_param_or_cursor(p.project.as_deref(), RENAME_NAMES_NONE)?;
    let Some(name) = p.name else {
        let current = ctx
            .model
            .project(&project)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        return super::workspace::open_name_box(ctx, Overlay::NameProject(project), current);
    };
    // A name that reads as a project id can never find the project it was given to:
    // `Model::resolve_project` tries ids before names, so `project remove pr_3f2a` would reach
    // the project with that id. The grammar rather than the ids held today, for the reason
    // `workspace.rename` gives for handles.
    if name.trim().parse::<ProjectId>().is_ok() {
        return Err(ApiError::invalid_params(format!(
            "{} is a project id, and an id answers first, so nothing could find this project by that name; pick another",
            name.trim()
        )));
    }
    let events = ctx.model.rename_project(&project, &name)?;
    ctx.events.extend(events);
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

/// The words `project.remove` asks its question in, on either surface.
pub struct RemovalCopy {
    /// `Remove audrey-app?`, the confirmation's title.
    pub title: String,
    /// Where the project is, which is what tells two projects of the same name apart.
    pub identity: String,
    /// `Removes the record of audrey-app and its 2 workspaces.`
    pub removes: String,
}

/// The copy for one project, from the three things it depends on.
pub fn removal_copy(name: &str, workspaces: usize, root: &Path) -> RemovalCopy {
    RemovalCopy {
        title: format!("Remove {name}?"),
        identity: root.display().to_string(),
        removes: format!("Removes {}.", record_phrase(name, workspaces)),
    }
}

/// Removes a project's records. Nothing on disk is touched (interface spec 12.8).
///
/// It asks first, on whichever surface the caller is on: a key opens the confirmation
/// overlay, and a caller with a command line is refused with the question and told to add
/// `--yes`. Both refusals leave the model exactly as they found it.
pub fn remove(ctx: &mut Ctx, p: ProjectRemoveParams) -> Result<Value, ApiError> {
    if p.all {
        return remove_all(ctx, p.yes);
    }
    // With none named, `X` in the Projects box (interface spec 7.3). The cursor is the only
    // target a key carries, and it is a target the reader can see, because the fill is on the
    // row it names. Anywhere else a removal that names nothing stays a mistake rather than
    // becoming a removal of whichever project the caller happened to be in.
    let project = ctx.project_param_or_cursor(p.project.as_deref(), REMOVE_NAMES_NONE)?;
    // Unreachable: both arms above answer with the id of a project the model holds, and
    // nothing runs between the two. Kept because the alternative is an `expect` in a
    // destructive handler, and written out rather than left silent so the next reader can
    // tell a considered choice from an oversight.
    let target = ctx
        .model
        .project(&project)
        .ok_or_else(|| ApiError::not_found(format!("no project with id {project}")))?;
    let (name, count, root) = (
        target.name.clone(),
        target.workspaces.len(),
        target.root.clone(),
    );
    if !p.yes {
        if ctx.from_key {
            let client = ctx.view()?;
            let Some(view) = ctx.model.client_mut(&client) else {
                return Err(ApiError::not_found(format!(
                    "client {client} is not attached"
                )));
            };
            view.push_overlay(Overlay::Confirm(ConfirmKind::RemoveProject(project)));
            view.focus = Focus::Region(RegionKind::Overlay);
            ctx.view_dirty = true;
            return ok(Ack { ok: true });
        }
        // `needs_confirmation` (Task 4) appends "Answer with --yes" and fills `data` with
        // the same content structured, so the CLI can lay it out as lists. There is no
        // `with_data` to chain onto `refused`.
        return Err(ApiError::needs_confirmation(
            format!(
                "Remove {name}? It has {}. {KEEPS_THE_FOLDER}",
                workspaces_phrase(count)
            ),
            vec![record_phrase(&name, count)],
            vec![format!(
                "the folder at {} and every worktree under it",
                root.display()
            )],
        ));
    }
    // Every pane under the project, before the records go. `remove_project` takes the tabs
    // and the panes with it without passing through `close_pane`, so nothing else would
    // ever kill these PTYs and the processes would outlive the project on screen.
    let doomed: Vec<domux_core::ids::PaneId> = ctx
        .model
        .workspaces_of(&project)
        .flat_map(|w| w.tabs.iter())
        .flat_map(|t| t.layout.pane_ids())
        .collect();
    // The caches of every record that is about to go, read before it goes because afterwards
    // nothing can name them. `remove_project` drops the records without passing through
    // `dismiss_agent`, so nothing else frees the working words they hold or the transcripts
    // they cached. This is the harsher of the two removal paths: a clear leaves its records
    // behind as exited, so a later dismiss reclaims what it missed, but a record removed here
    // is gone and a word lost with it is lost for the life of the server.
    let doomed_workspaces: Vec<WorkspaceId> = ctx
        .model
        .workspaces_of(&project)
        .map(|w| w.id.clone())
        .collect();
    let doomed_records: Vec<(AgentId, Option<PathBuf>)> = doomed_workspaces
        .iter()
        .flat_map(|ws| ctx.model.agents_in_workspace(ws))
        .map(|a| (a.id.clone(), a.transcript_path.clone()))
        .collect();
    ctx.events.extend(ctx.model.remove_project(&project)?);
    for (id, transcript) in &doomed_records {
        ctx.agents.forget_record(id, transcript.as_deref());
    }
    ctx.pending_kills.extend(doomed);
    let moved = reseat_stranded_clients(ctx.model);
    ctx.events.extend(moved);
    // Belt, and deliberately unpinned: `apply_side_effects` marks the view whenever it
    // killed anything, and a project always has at least one pane to kill, so no test can
    // tell this line from its absence. It stays because the day a project has no pane -
    // a workspace restored without a tab, a future kind that spawns nothing - the removal
    // must still redraw, and the cost of being wrong is a screen still showing a project
    // that is gone.
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

/// The question `--all` asks, in one place so the refusal and any later surface agree.
fn removes_everything(names: &[String]) -> String {
    format!(
        "Remove every project? There {} {}: {}. {KEEPS_THE_FOLDER}",
        if names.len() == 1 { "is" } else { "are" },
        projects_phrase(names.len()),
        names.join(", ")
    )
}

/// Lets every project on this machine go at once: the way back to an empty domux without
/// deleting the state file by hand. A machine's projects stay until you remove the machine: they
/// are the machine's, and the next tree would put them back (decision 0069).
///
/// It removes records and never files, exactly as removing one project does. What is left is
/// a server with no workspace, which is a state the screen already has words for: the
/// Projects box says "No projects yet" and names the command that ends it, and `attach`
/// offers to register the directory it was typed in. So this does not seed a replacement
/// project on the way out; inventing one would answer a different question from the one that
/// was asked.
///
/// There is no key for it and there is not going to be one. A key that removed every record
/// on the screen is not a key anybody should be one keystroke away from; the command line
/// asks first and takes `--yes`.
fn remove_all(ctx: &mut Ctx, yes: bool) -> Result<Value, ApiError> {
    let names: Vec<String> = own_projects(ctx).map(|p| p.name.clone()).collect();
    // Nothing to remove is not a failure: the caller asked for no projects and there are
    // none. It answers without asking, because a question about an empty list has no answer
    // worth giving.
    if names.is_empty() {
        return ok(Ack { ok: true });
    }
    if !yes {
        return Err(ApiError::needs_confirmation(
            removes_everything(&names),
            names
                .iter()
                .map(|name| format!("the record of {name}"))
                .collect(),
            own_projects(ctx)
                .map(|p| {
                    format!(
                        "the folder at {} and every worktree under it",
                        p.root.display()
                    )
                })
                .collect(),
        ));
    }
    let projects: Vec<ProjectId> = own_projects(ctx).map(|p| p.id.clone()).collect();
    for project in projects {
        // Every pane under the project, before the records go, for the reason the single
        // removal gives: `remove_project` takes the tabs and the panes with it without
        // passing through `close_pane`, so nothing else would ever kill these PTYs.
        let doomed: Vec<domux_core::ids::PaneId> = ctx
            .model
            .workspaces_of(&project)
            .flat_map(|w| w.tabs.iter())
            .flat_map(|t| t.layout.pane_ids())
            .collect();
        ctx.events.extend(ctx.model.remove_project(&project)?);
        ctx.pending_kills.extend(doomed);
    }
    // Nothing to reseat a client onto once the last project is gone, and `reseat_stranded_clients`
    // says so by leaving every client where it is. Called anyway, because it is the one rule
    // about a stranded client and this path must not grow a second.
    let moved = reseat_stranded_clients(ctx.model);
    ctx.events.extend(moved);
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

/// The projects this machine holds, without the copies of its machines.
fn own_projects<'a>(ctx: &'a Ctx) -> impl Iterator<Item = &'a domux_core::model::Project> {
    ctx.model.projects.iter().filter(|p| p.machine.is_none())
}

/// Leaves no client pointing at a workspace that is gone: the one it is in, and the one its
/// cursor rests on.
///
/// A client points at a workspace and a tab. Removing the project a client is in leaves it
/// pointing at neither, and a frame drawn for such a client has no tab to draw and no pane
/// to send keys to (principle 2). With no project left there is nowhere to move it, and it
/// is left where it is: `render::draw_panes` draws no panes for a tab the model does not
/// hold, which is the honest picture of a domux with nothing in it.
///
/// The cursor is the same question asked of the Projects box. A cursor on a row that has
/// just gone draws no fill at all, so `X` on the last row of a project would answer the
/// question and then leave the box with nothing marked in it. Clearing it puts the fill back
/// on the workspace the client is in, which is what the box shows when nobody has moved the
/// cursor (domain model, section 3.3).
///
/// A tree from a machine can also take a tab from a workspace that stands (decision 0069). A
/// client on such a tab moves to that workspace's remembered tab, or its first, and to the
/// first tab anywhere when the workspace has none.
///
/// A name box open on a project or a workspace that went closes, as Esc in it would
/// (`Model::close_gone_name_boxes`).
///
/// Over the model rather than over a `Ctx`, because `workspace.delete` strands a client the
/// same way and answers from the core's `Deleted` arm, where there is no `Ctx`. One rule,
/// one implementation.
pub fn reseat_stranded_clients(
    model: &mut domux_core::model::Model,
) -> Vec<domux_core::api::Event> {
    // The cursors first, and before the early return below: with the last project gone every
    // cursor is stale, and that is the case where leaving one behind lasts longest.
    let stale: Vec<domux_core::ids::ClientId> = model
        .clients
        .iter()
        .filter(|view| {
            view.projects_cursor
                .as_ref()
                .is_some_and(|w| model.workspace(w).is_none())
        })
        .map(|view| view.id.clone())
        .collect();
    for client in stale {
        if let Some(view) = model.client_mut(&client) {
            view.projects_cursor = None;
        }
    }
    let landing = model
        .projects
        .iter()
        .flat_map(|p| p.workspaces.iter())
        .flat_map(|w| w.tabs.first())
        .map(|t| t.id.clone())
        .next();
    let stranded: Vec<(domux_core::ids::ClientId, domux_core::ids::TabId)> = model
        .clients
        .iter()
        .filter(|view| model.tab(&view.tab).is_none())
        .filter_map(|view| {
            let tab = model
                .workspace(&view.workspace)
                .and_then(|w| {
                    w.last_tab
                        .clone()
                        .filter(|t| w.tabs.iter().any(|x| &x.id == t))
                        .or_else(|| w.tabs.first().map(|t| t.id.clone()))
                })
                .or_else(|| landing.clone())?;
            Some((view.id.clone(), tab))
        })
        .collect();
    let mut events = Vec::new();
    for (client, tab) in stranded {
        match model.select_tab(&client, &tab) {
            Ok(more) => events.extend(more),
            Err(e) => tracing::error!("could not seat client {client} on tab {tab}: {}", e.message),
        }
    }
    // A name box on what went draws nothing and would keep the keys. After the seating, so a
    // client the seating moved has its tab when the keys go back to its pane.
    model.close_gone_name_boxes();
    events
}

/// What `project.add` answers with: the project as it now stands, and what this call
/// adopted. Built here rather than in the core so one place decides what a project looks
/// like on the wire.
pub fn added(project: &Project, adopted: Vec<String>) -> Result<Value, ApiError> {
    let main = project
        .workspaces
        .iter()
        .find(|w| w.handle == domux_core::model::WorkspaceHandle::Main)
        .ok_or_else(|| {
            ApiError::internal(format!("project {} has no main workspace", project.name))
        })?;
    ok(ProjectAdded {
        project: project.id.clone(),
        workspace: main.id.clone(),
        name: project.name.clone(),
        root: project.root.clone(),
        kind: kind_word(&project.kind).to_string(),
        adopted,
    })
}

impl Ctx<'_> {
    /// The project an `id` or a name names. The rule is `Model::resolve_project`'s; this is
    /// the handler's way in, beside `resolve_tab_param` and `resolve_pane_param`.
    pub fn resolve_project_param(&self, target: &str) -> Result<ProjectId, ApiError> {
        self.model.resolve_project(target)
    }

    /// The project `target` names, or with none named the project of the row under the cursor
    /// (`project_of_cursor`), whose `refusal` a caller with no cursor is told.
    pub fn project_param_or_cursor(
        &self,
        target: Option<&str>,
        refusal: &str,
    ) -> Result<ProjectId, ApiError> {
        match target {
            Some(target) => self.resolve_project_param(target),
            None => self.project_of_cursor(refusal),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::full_path;
    use std::path::{Path, PathBuf};

    const HOME: &str = "/home/me";

    #[test]
    fn full_path_reads_a_lone_tilde_as_the_home() {
        assert_eq!(
            full_path("~", Some(Path::new(HOME))),
            Ok(PathBuf::from(HOME))
        );
    }

    #[test]
    fn full_path_reads_tilde_slash_against_the_home() {
        assert_eq!(
            full_path("~/code/app", Some(Path::new(HOME))),
            Ok(PathBuf::from("/home/me/code/app"))
        );
    }

    #[test]
    fn full_path_keeps_a_full_path_as_it_is() {
        assert_eq!(
            full_path("/srv/app", Some(Path::new(HOME))),
            Ok(PathBuf::from("/srv/app"))
        );
    }

    #[test]
    fn full_path_refuses_tilde_and_a_name() {
        assert!(full_path("~me/app", Some(Path::new(HOME)))
            .unwrap_err()
            .starts_with("~me/app starts with ~ and a name"));
    }

    #[test]
    fn full_path_refuses_a_relative_path() {
        assert!(full_path("code/app", Some(Path::new(HOME)))
            .unwrap_err()
            .starts_with("code/app is a relative path"));
    }

    #[test]
    fn full_path_refuses_a_tilde_when_the_server_has_no_home() {
        for path in ["~", "~/code/app"] {
            assert_eq!(
                full_path(path, None),
                Err(format!(
                    "the server does not know its home directory, so it cannot read {path}; give the full path"
                ))
            );
        }
        assert_eq!(full_path("/srv/app", None), Ok(PathBuf::from("/srv/app")));
    }

    #[test]
    fn full_path_refuses_a_blank_path() {
        assert!(full_path(" ", Some(Path::new(HOME)))
            .unwrap_err()
            .starts_with("project.add needs a path"));
    }
}
