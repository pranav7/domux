//! `workspace.*`: making a workspace, naming it, tying it to a worktree and deleting it.
//! domux makes no worktrees and removes none (decision 0077).

use super::{ok, Ctx};
use crate::core::CoreJob;
use crate::facts::FactRegistry;
use domux_core::api::{
    Ack, ApiError, Event, WorkspaceCreateParams, WorkspaceCreated, WorkspaceDeleteParams,
    WorkspaceFocusParams, WorkspaceInfo, WorkspaceListParams, WorkspaceRenameParams,
    WorkspaceTargetParams, WorkspaceWorktreeParams,
};
use domux_core::facts::{FactKey, FACT_BRANCH, FACT_PR};
use domux_core::ids::{ProjectId, WorkspaceId};
use domux_core::model::{
    ConfirmKind, Focus, Model, Overlay, RegionKind, RowTarget, TextInput, WorkspaceHandle,
    MAIN_CANNOT_BE_DELETED,
};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Makes an empty workspace in the project's own directory, with the lowest free untitled
/// handle, and gives it a tab with a shell in that directory (decision 0077). Nothing is made
/// on disk: the agent makes a worktree when the work needs one, and `workspace.worktree` ties
/// the workspace to it.
///
/// A key opens the new workspace's tab. A caller with a command line is answered with the
/// workspace and moves no screen. Either way the hint row says what was made.
pub fn create(ctx: &mut Ctx, p: WorkspaceCreateParams) -> Result<Value, ApiError> {
    let project = match &p.project {
        Some(name) => ctx.resolve_project_param(name)?,
        None => ctx.project_of_view()?,
    };
    let (workspace, events) = ctx.model.add_untitled(&project)?;
    ctx.events.extend(events);
    // Unreachable: `add_untitled` has just added it. Written out rather than left as an
    // `expect`, so the next reader can tell a considered choice from an oversight.
    let w = ctx
        .model
        .workspace(&workspace)
        .ok_or_else(|| ApiError::internal(format!("workspace {workspace} went as it was made")))?;
    let (handle, path) = (w.handle.to_string(), w.path.clone());
    let (_tab, pane, events) = ctx.model.create_tab(&workspace, path.clone())?;
    ctx.events.extend(events);
    ctx.pending_spawns.push(pane);
    ctx.view_dirty = true;
    if ctx.from_key {
        focus(
            ctx,
            WorkspaceFocusParams {
                workspace: workspace.to_string(),
                client: None,
            },
        )?;
    }
    ctx.set_pill(created_pill(&handle), true);
    let tabs = ctx
        .model
        .workspace(&workspace)
        .map(|w| w.tabs.len())
        .unwrap_or_default();
    ok(WorkspaceCreated {
        id: workspace,
        project,
        handle,
        path,
        tabs,
    })
}

/// What the hint row says once a workspace is made, by this machine or by a machine whose
/// workspace it is. One wording, so a key in a machine's project answers in the words a local
/// one does.
pub fn created_pill(handle: &str) -> String {
    format!("Created {handle}")
}

/// Ties the caller's workspace to a worktree of its project (decision 0077). Everything the
/// model can refuse, it refuses here, before git is asked: `main`, a workspace that has a
/// worktree already, and a plain folder. Which worktree a path is in is `git worktree list`,
/// which shells out, so the job asks it and `Core::worktree_read` applies the answer.
pub fn worktree(ctx: &mut Ctx, p: WorkspaceWorktreeParams) -> Result<Value, ApiError> {
    let workspace = ctx.resolve_workspace_param(p.workspace.as_deref())?;
    ctx.model.can_take_worktree(&workspace)?;
    let path = PathBuf::from(&p.path);
    if !path.is_absolute() {
        return Err(ApiError::invalid_params(format!(
            "{} is not a full path; give the worktree's full path",
            p.path
        )));
    }
    let root = ctx
        .model
        .project_of_workspace(&workspace)
        .map(|p| p.root.clone())
        .ok_or_else(|| ApiError::not_found(format!("workspace {workspace} is in no project")))?;
    ctx.jobs.push(CoreJob::ReadWorktrees {
        workspace,
        root,
        path,
        asked: true,
    });
    ctx.defer_reply = true;
    // Discarded: `defer_reply` means the job's answer is the caller's answer.
    ok(Ack { ok: true })
}

/// The agent's own working directory, offered as the worktree of its workspace when no agent
/// said so with `workspace.worktree` (decision 0077). `agent.report` calls it with the cwd a
/// hook reported. It queues the same job `worktree` does, once for each directory, and a
/// directory that is not a worktree changes nothing and says nothing.
pub fn offer_worktree(ctx: &mut Ctx, workspace: &WorkspaceId, cwd: &Path) {
    let Some(w) = ctx.model.workspace(workspace) else {
        return;
    };
    if w.path == cwd || ctx.model.can_take_worktree(workspace).is_err() {
        return;
    }
    let Some(project) = ctx.model.project_of_workspace(workspace) else {
        return;
    };
    // A machine's copy is the machine's to tie, and its paths are not this machine's.
    if project.machine.is_some() {
        return;
    }
    let root = project.root.clone();
    if !ctx
        .agents
        .worktree_offers
        .insert((workspace.clone(), cwd.to_path_buf()))
    {
        return;
    }
    ctx.jobs.push(CoreJob::ReadWorktrees {
        workspace: workspace.clone(),
        root,
        path: cwd.to_path_buf(),
        asked: false,
    });
}

/// One workspace as the API reports it: what domux decided about it, plus what it observed.
///
/// `branch`, `pr` and `pr_state` are read from the facts and each is absent when its fact is.
/// A workspace with no pull request answers `null`, never an empty string: a caller that
/// cannot tell an observation from a blank has been given a guess (principle 4).
pub fn info(
    model: &Model,
    facts: &FactRegistry,
    id: &WorkspaceId,
) -> Result<WorkspaceInfo, ApiError> {
    let project = model
        .project_of_workspace(id)
        .map(|p| p.id.clone())
        .ok_or_else(|| ApiError::not_found(format!("no workspace with id {id}")))?;
    // Unreachable: `project_of_workspace` found the project by walking to this workspace, so
    // the model holds it. Written out rather than left as an `expect` message the next
    // reader has to reason about.
    let w = model
        .workspace(id)
        .ok_or_else(|| ApiError::not_found(format!("no workspace with id {id}")))?;
    let pr = facts.get(&FactKey::workspace(id, FACT_PR));
    Ok(WorkspaceInfo {
        id: w.id.clone(),
        project,
        handle: w.handle.to_string(),
        name: w.name.clone(),
        path: w.path.clone(),
        branch: facts
            .get(&FactKey::workspace(id, FACT_BRANCH))
            .map(|f| f.text.clone()),
        pr: pr.map(|f| f.text.clone()),
        pr_state: pr.and_then(|f| f.state.as_ref().map(|s| s.to_string())),
        tabs: w.tabs.len(),
    })
}

/// Every workspace of a project, or of every project when none is named.
///
/// Listing everything is what "no project" has to mean here, because it is the answer the
/// rest of the code already promises: `Model::resolve_workspace_with` searches every project
/// and tells a caller whose target matched nothing to run `workspace list` to see them. A
/// list scoped to one project could not show what that search looked at.
///
/// The order is the model's: projects as they were added, and inside a project `main` first
/// and then the slots and the untitled workspaces in number order, which `Model::add_slot`
/// and `Model::add_untitled` keep.
pub fn list(ctx: &mut Ctx, p: WorkspaceListParams) -> Result<Value, ApiError> {
    let ids: Vec<WorkspaceId> = match &p.project {
        Some(name) => {
            let project = ctx.resolve_project_param(name)?;
            ctx.model
                .workspaces_of(&project)
                .map(|w| w.id.clone())
                .collect()
        }
        None => ctx
            .model
            .projects
            .iter()
            .flat_map(|p| p.workspaces.iter())
            .map(|w| w.id.clone())
            .collect(),
    };
    let rows: Result<Vec<WorkspaceInfo>, ApiError> = ids
        .iter()
        .map(|id| info(ctx.model, ctx.facts, id))
        .collect();
    ok(rows?)
}

/// This client shows `workspace` on its last focused tab, and the keys go to that tab's
/// focused pane (interface spec 5.4 and 12.26).
///
/// **It does not make a tab.** Every workspace has one because
/// `Core::ensure_every_workspace_has_a_tab` gives it one: `Core::new` runs that once and
/// `apply_side_effects` runs it as its last statement, which is after every dispatch. So that
/// invariant has one owner, and a switch that quietly repaired a workspace without a tab would
/// be a second - a repair no input could reach, and therefore no test could check. This reports
/// the invariant broken instead, naming the workspace and what should have run.
///
/// The switcher closes because switching is what it was open for. The sidebar does not: it
/// is not an overlay, the fill moves to the row that is now the current one, and the keys go
/// to the pane (interface spec 12.26).
///
/// **With nothing attached it still records the workspace** (decision record 0021). There is
/// no view to move, so it moves `last_workspace` alone, which is the field `Core::attach`
/// seats the next client from. Refusing instead is what MUX-11 reported: the attach offer of
/// decision record 0009 registers a project and then switches to it, and the switch is made
/// before there is a client to switch, so the refusal took the whole attach with it.
pub fn focus(ctx: &mut Ctx, p: WorkspaceFocusParams) -> Result<Value, ApiError> {
    let client = ctx.view_or_none();
    // Before anything is read or made. A call naming a client that is not attached must
    // change nothing rather than half of it: without this guard it would still move
    // `last_workspace` and give the target a tab and a shell on behalf of a client that does
    // not exist, and the error code would look the same either way.
    //
    // Naming a client that is gone and naming none at all are different requests, and only
    // the second one is answered without a view: a caller that named `c_9999` asked for that
    // client's screen and there is no honest way to give it one.
    if let Some(named) = &client {
        if ctx.model.client(named).is_none() {
            return Err(ApiError::not_found(format!(
                "client {named} is not attached"
            )));
        }
    }
    let target = ctx.resolve_workspace_param(Some(&p.workspace))?;
    // Unreachable: `resolve_workspace_param` answers with the id of a workspace the model
    // holds, and nothing runs between the two. Written out rather than left as an `expect`,
    // and rather than left silent, so the next reader can tell a considered choice from an
    // oversight.
    let w = ctx
        .model
        .workspace(&target)
        .ok_or_else(|| ApiError::not_found(format!("no workspace called {}", p.workspace)))?;
    // `last_tab` answers both questions at once - which tab, and whether there is one -
    // because the model keeps the two together: `create_tab` sets it, `select_tab` sets it,
    // and `close_tab` moves it to the tab that took the closed one's place, leaving it `None`
    // only when the workspace has no tabs left. So there is no fallback to `tabs.first()`
    // here: a workspace with tabs always has `last_tab` set, and a fallback that no input can
    // reach would be a second answer to a question the model already answers once.
    let tab = w.last_tab.clone().ok_or_else(|| {
        // The one owner of "every workspace has a tab" is
        // `Core::ensure_every_workspace_has_a_tab`. Reaching this means it did not run, so
        // the answer names the workspace and the thing that should have run, which is what a
        // reader can act on. Making a tab here instead would hide that and give the invariant
        // a second owner.
        ApiError::internal(format!(
            "workspace {target} has no tab; ensure_every_workspace_has_a_tab did not run for it"
        ))
    })?;
    ctx.model.last_workspace = Some(target.clone());
    let machine = ctx.model.machine_of_workspace(&target).map(str::to_string);
    super::machine::connect_if_down(ctx, machine.as_deref());
    // Everything above this line is the whole operation when nobody is attached: the
    // workspace is recorded and the client that attaches next seats there. No event, because
    // `workspace.switched` names the client it switched and there is none, and no dirty view
    // for the same reason.
    let Some(client) = client else {
        return ok(info(ctx.model, ctx.facts, &target)?);
    };
    // Nothing writes `last_tab` back, for the reason above: `tab` came from it, so the write
    // would be the identity, and an equivalent line that cannot fail is worse than no line.
    let pane = ctx.model.tab(&tab).map(|t| t.focused.clone());
    let in_switcher = ctx
        .model
        .client(&client)
        .map(|view| view.overlay == Some(Overlay::Switcher))
        .unwrap_or(false);
    if let Some(view) = ctx.model.client_mut(&client) {
        view.workspace = target.clone();
        view.tab = tab.clone();
        // The fill follows: the current row is the row of the workspace this client is in
        // (domain model 3.3), and after a switch that is the target.
        view.projects_cursor = Some(target.clone());
        if in_switcher {
            // Only the switcher, and only the top level of it. The sidebar is not an
            // overlay, so nothing here touches it and it stays open (interface spec 12.26).
            view.pop_overlay();
        }
        // Never a frame with the keys in a region nothing on the screen marks (principle 2).
        // The pane takes them, unless closing the switcher uncovered the overlay it was
        // opened over (interface spec 12.7), which is then what the reader is looking at.
        view.focus = match (&view.overlay, pane) {
            (Some(_), _) => Focus::Region(RegionKind::Overlay),
            (None, Some(pane)) => Focus::Pane(pane),
            (None, None) => view.focus.clone(),
        };
    }
    ctx.events.push(Event::WorkspaceSwitched {
        client,
        workspace: target.clone(),
        tab,
    });
    ctx.view_dirty = true;
    ok(info(ctx.model, ctx.facts, &target)?)
}

/// Gives a workspace a name, which then stands in for its handle on every row and resolves
/// it everywhere a target is taken (architecture spec 2).
///
/// A blank name clears it and the handle comes back, the rule `Model::rename_workspace`
/// holds and the one `tab.rename` follows. **No name at all is a different request**: it
/// means "ask me for one here", so it opens the name box rather than reading no name as a
/// blank one, which would clear the name of the workspace the reader was about to name.
pub fn rename(ctx: &mut Ctx, p: WorkspaceRenameParams) -> Result<Value, ApiError> {
    let target = ctx.resolve_workspace_param(p.workspace.as_deref())?;
    let Some(name) = p.name else {
        let current = ctx
            .model
            .workspace(&target)
            .and_then(|w| w.name.clone())
            .unwrap_or_default();
        return open_name_box(ctx, Overlay::NameWorkspace(target), current);
    };
    // A name that reads as a handle can never find the workspace it was given to. The handle
    // pass of `Model::resolve_workspace_with` runs before the name pass and returns as soon as
    // it has one hit, so `workspace-2` would answer with the workspace whose handle that is,
    // and the row would draw the same words in two places. Refusing here is the only place
    // that can hold the line: `workspace.delete` and `workspace.worktree` take their target
    // through that resolver, so a name nobody can resolve is a workspace deleted by mistake.
    //
    // The grammar, not a check against the handles the model holds today: a name that is free
    // now would be shadowed the moment someone made that workspace, and nothing would look
    // again.
    // A name another workspace already has is a different matter and is allowed - two projects
    // can each have an `auth` - because the resolver answers that with an ambiguity naming
    // both, rather than silently picking one.
    if WorkspaceHandle::reads_as_handle(&name) {
        return Err(ApiError::invalid_params(format!(
            "{} is a handle, and a handle answers first, so nothing could find this workspace by that name; pick another",
            name.trim()
        )));
    }
    let events = ctx.model.rename_workspace(&target, Some(name))?;
    ctx.events.extend(events);
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

/// Opens the name box `overlay` in the calling view (interface spec 7.1), with `current`, the
/// name the workspace or project has already, in it so that fixing a typo does not mean
/// retyping the whole name. `project.rename` with no name opens it on a project (decision 0072).
///
/// `leader N`, `n` on a row and `workspace name` with no argument all arrive here, because all
/// three are `workspace.rename` with no name. Which workspace they name is
/// `Ctx::workspace_of_view`'s answer, which is the row under the cursor while the keys are in
/// a Projects box and the client's own workspace otherwise.
pub(super) fn open_name_box(
    ctx: &mut Ctx,
    overlay: Overlay,
    current: String,
) -> Result<Value, ApiError> {
    let client = ctx.view()?;
    // Before anything is written: a call on behalf of a client that is not attached must
    // leave the model as it found it, and there is no screen to put a box on anyway.
    let view = ctx
        .model
        .client_mut(&client)
        .ok_or_else(|| ApiError::not_found(format!("client {client} is not attached")))?;
    view.input = TextInput::new(current);
    // The box's hint row is its own, and the result of whatever the reader did before they
    // opened it is not an answer to anything in it (interface spec 12.12). Cleared here
    // rather than on the first key in the box, so the row that opens says what the two keys
    // do rather than repeating the last thing that happened.
    view.pill = None;
    // Replaced, not stacked, when a name box is already open. `push_overlay` keeps one level
    // underneath, so a second open would put this box over the first and leave whatever the
    // first was opened over - the switcher, when `n` opened it - with nothing drawing it and
    // nothing closing it. Only a caller can reach this: a key cannot, because the open box
    // takes every key.
    if matches!(
        view.overlay,
        Some(Overlay::NameWorkspace(_) | Overlay::NameProject(_))
    ) {
        view.overlay = Some(overlay);
    } else {
        view.push_overlay(overlay);
    }
    view.focus = Focus::Region(RegionKind::Overlay);
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

/// Takes the name off, so the handle comes back. `leader n` presses it, with no prompt and no
/// question: the row redrawing with its handle is the answer (interface spec 12.9).
pub fn clear_name(ctx: &mut Ctx, p: WorkspaceTargetParams) -> Result<Value, ApiError> {
    let target = ctx.resolve_workspace_param(p.workspace.as_deref())?;
    let events = ctx.model.rename_workspace(&target, None)?;
    ctx.events.extend(events);
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

/// `1 tab` or `2 tabs`, so the question a reader is asked reads as a sentence.
fn tabs_phrase(count: usize) -> String {
    match count {
        1 => "1 tab".to_string(),
        n => format!("{n} tabs"),
    }
}

/// The words `workspace.delete` asks its question in, on either surface. One builder, so the
/// confirmation on the screen and the one a shell prints cannot drift apart (principle 10,
/// interface spec 7.3 and 12.22). A delete never touches git (decision 0077), so what stays
/// is everything on disk.
pub struct DeletionCopy {
    /// `Delete auth cleanup?`, the confirmation's title and the question's first sentence.
    pub title: String,
    /// Where the workspace works, in full: the one line that tells two `untitled`s apart.
    pub identity: String,
    /// `Closes 1 tab and ends what runs there.`
    pub removes: String,
    /// What stays, without the path, for a surface that draws `identity` over it.
    pub keeps: String,
    /// The same content as lists, for `ApiError::needs_confirmation`.
    pub removes_list: Vec<String>,
    pub keeps_list: Vec<String>,
}

impl DeletionCopy {
    /// The whole question in one sentence, for a caller that shows messages rather than
    /// laying out lists. It names the worktree in full, because nothing above it does.
    pub fn question(&self) -> String {
        let keeps = match self.keeps_list.first() {
            Some(kept) => format!("{} stay on disk.", capitalised(kept)),
            None => NOTHING_ON_DISK.to_string(),
        };
        format!("{} {} {keeps}", self.title, self.removes)
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// What a delete of a workspace with a worktree keeps: the worktree and its branch, for the
/// agent or for git to remove (decision 0077).
pub const WORKTREE_STAYS: &str = "The worktree and its branch stay on disk.";

/// What a delete of a workspace with no worktree keeps: it worked in the project's own
/// directory, which a delete does not reach.
pub const NOTHING_ON_DISK: &str = "Nothing on disk changes.";

/// The copy for one delete. `worktree` is the workspace's worktree, `None` for one that works
/// in its project's own directory.
pub fn deletion_copy(
    name: &str,
    path: &Path,
    worktree: Option<&Path>,
    tabs: usize,
) -> DeletionCopy {
    let tabs = tabs_phrase(tabs);
    DeletionCopy {
        title: format!("Delete {name}?"),
        identity: path.display().to_string(),
        removes: format!("Closes {tabs} and ends what runs there."),
        keeps: match worktree {
            Some(_) => WORKTREE_STAYS.to_string(),
            None => NOTHING_ON_DISK.to_string(),
        },
        removes_list: vec![format!("the workspace and its {tabs}")],
        keeps_list: worktree
            .map(|w| vec![format!("the worktree at {} and its branch", w.display())])
            .unwrap_or_default(),
    }
}

/// Removes a workspace and its tabs, and ends what runs in them (interface spec 7.3, 12.22).
/// It never touches git: a worktree the workspace worked in stays on disk with its branch, a
/// carried over `workspace-N` slot's included (decision 0077).
///
/// It asks first on whichever surface the caller is on, and it asks every time: a key opens
/// the confirmation overlay, and a caller with a command line is refused with the question
/// and told to add `--yes`. Both refusals leave the model as they found it.
pub fn delete(ctx: &mut Ctx, p: WorkspaceDeleteParams) -> Result<Value, ApiError> {
    let target = match p.workspace.as_deref() {
        Some(named) => ctx.resolve_workspace_param(Some(named))?,
        // `D` in a Projects box (interface spec 7.3). The cursor is the only target a key
        // carries, and it is a target the reader can see, because the fill is on the row it
        // names. Anywhere else a delete that names nothing stays a mistake rather than
        // becoming a delete of whichever workspace the caller happened to be in.
        None => ctx.workspace_of_cursor()?,
    };
    // Unreachable: both arms answer with the id of a workspace the model holds. Written out
    // rather than left as an `expect` in a handler that removes things.
    let w = ctx
        .model
        .workspace(&target)
        .ok_or_else(|| ApiError::not_found(format!("no workspace with id {target}")))?;
    if w.handle == WorkspaceHandle::Main {
        return Err(ApiError::refused(MAIN_CANNOT_BE_DELETED));
    }
    let name = w.display_name();
    // Every pane under the workspace, before the record goes: `remove_workspace` takes the
    // tabs and the panes with it without passing through `close_pane`, so nothing else would
    // end these programs.
    let doomed: Vec<domux_core::ids::PaneId> =
        w.tabs.iter().flat_map(|t| t.layout.pane_ids()).collect();
    let copy = deletion_copy(&name, &w.path, ctx.model.worktree_of(&target), w.tabs.len());
    if !p.yes {
        if ctx.from_key {
            return ask(ctx, ConfirmKind::DeleteWorkspace(target));
        }
        // `needs_confirmation` appends "Answer with --yes" to the message and puts the same
        // content in `data` as lists, so the sentence and the lists cannot disagree.
        return Err(ApiError::needs_confirmation(
            copy.question(),
            copy.removes_list,
            copy.keeps_list,
        ));
    }
    // The caches of every record that goes with the workspace, read now because afterwards
    // nothing can name them.
    let records: Vec<(domux_core::ids::AgentId, Option<PathBuf>)> = ctx
        .model
        .agents_in_workspace(&target)
        .into_iter()
        .map(|a| (a.id.clone(), a.transcript_path.clone()))
        .collect();
    let (_, events) = ctx.model.remove_workspace(&target)?;
    ctx.events.extend(events);
    for (id, transcript) in &records {
        ctx.agents.forget_record(id, transcript.as_deref());
    }
    ctx.pending_kills.extend(doomed);
    // A client that was in the workspace now points at one the model does not hold. Same rule
    // and same code as `project.remove`, which strands clients the same way.
    let moved = super::project::reseat_stranded_clients(ctx.model);
    ctx.events.extend(moved);
    ctx.set_pill(format!("Deleted {name}"), true);
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

/// Puts the question on the screen the key was pressed on and gives it the keys.
///
/// `push_overlay`, not an assignment: the switcher is the one place a destructive key can be
/// pressed while something else is open, and the reader has to get back to it
/// (interface spec 12.7). `input::pop_confirmation` is the other half.
fn ask(ctx: &mut Ctx, kind: ConfirmKind) -> Result<Value, ApiError> {
    let client = ctx.view()?;
    // Reachable, and tested: `Core::run_action` never checks that the client id it is handed
    // is attached, so a key press can arrive carrying one the model has dropped.
    //
    // It is **not** `Ctx::view`'s fallback that this guards, which an earlier version of this
    // comment claimed. `view` is `self.client.clone().or_else(most_recent_client)` and
    // `run_action` always passes `Some(client)`, so on the only path `ask` is reachable from
    // the `or_else` never evaluates. What the refusal buys is that a lookup miss is answered
    // instead of passed over: a handler that resolved a dropped id to some other view would
    // put a question about a workspace nobody named on that reader's screen, and answer `ok`
    // on behalf of a client that is not there.
    let Some(view) = ctx.model.client_mut(&client) else {
        return Err(ApiError::not_found(format!(
            "client {client} is not attached"
        )));
    };
    view.push_overlay(Overlay::Confirm(kind));
    view.focus = Focus::Region(RegionKind::Overlay);
    // Equivalent, and left in on purpose. `Core::key` marks the view after every `route_key`
    // and `ask` is reachable only behind `from_key`, so no frame depends on this line and no
    // test can tell it from its absence. It stays because `api::project::remove` writes the
    // same line on the same path, and one of the two opening a question without saying the
    // screen changed would be the odd one out the day either becomes reachable another way.
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

impl Ctx<'_> {
    /// The workspace a `workspace` param names, or the calling view's workspace.
    ///
    /// The branch pass is why this lives on `Ctx` rather than on the model: `domux-core` has
    /// no fact registry, so `resolve_workspace_with` takes the branch of a workspace as a
    /// lookup and the server hands it one that reads the facts. That is what lets a call
    /// from a shell on branch `feat/auth-cleanup` name its workspace without an id.
    pub fn resolve_workspace_param(
        &self,
        workspace: Option<&str>,
    ) -> Result<WorkspaceId, ApiError> {
        match workspace {
            Some(target) => self.model.resolve_workspace_with(target, &|id| {
                self.facts
                    .get(&FactKey::workspace(id, FACT_BRANCH))
                    .map(|f| f.text.clone())
            }),
            None => self.workspace_of_view(),
        }
    }

    /// The workspace the calling client is in - or, while its keys are in a Projects box, the
    /// row its cursor is on.
    ///
    /// That one rule is what makes `leader N` and `n` on a row the same operation (interface
    /// spec 7.1). Neither key carries a target, so the answer has to come from where the keys
    /// are, and `projects_cursor` is the model's own answer to "the row the keys act on". It
    /// is also the key both renderers fill their row from, so the workspace this names is the
    /// one the reader can see the fill on.
    ///
    /// `list::in_a_projects_box` rather than the focus kind: the keys are in the switcher's
    /// box whenever the switcher is open, whatever `focus` holds after an overlay over it
    /// closed, and they are in the sidebar's only while the sidebar is actually showing.
    /// Asking the question `list.*` asks keeps the box the cursor belongs to and the box the
    /// keys are in one answer. The Agents box holds the same keys and is not one of these:
    /// `projects_cursor` names no row the reader can see while the agents overlay is open.
    ///
    /// One state has no fill to point at: a filter that dropped the cursor's row. This still
    /// answers with that row, where `list.activate` refuses. Switching would move the reader
    /// to a workspace the box is not showing; the name box puts the handle in its own title,
    /// so it says which workspace it is naming whether or not a row is drawn for it.
    pub fn workspace_of_view(&self) -> Result<WorkspaceId, ApiError> {
        let client = self.view()?;
        let view = self
            .model
            .client(&client)
            .ok_or_else(|| ApiError::not_found(format!("client {client} is not attached")))?;
        // The Navigator's cursor rests on either kind of row, and only a workspace row answers
        // here: `leader N` on an agent row names the workspace that agent runs in, which is the
        // row above it and the one this client would rename anyway (decision record 0030).
        let cursor = match self.config.config.navigator.enabled {
            true => view.navigator_cursor.as_ref().and_then(|c| match c {
                RowTarget::Workspace(w) => Some(w.clone()),
                RowTarget::Agent(a) => self.model.agent(a).map(|a| a.workspace.clone()),
            }),
            false => view.projects_cursor.clone(),
        };
        match cursor {
            Some(cursor) if super::list::in_a_projects_box(self, &client) => Ok(cursor),
            _ => Ok(view.workspace.clone()),
        }
    }

    /// The project of the row the cursor is on, for a call that named none and must not
    /// guess.
    ///
    /// `project_of_view` falls back to the caller's own project, which is right for creating
    /// a workspace and wrong for removing one: a shell that typed `project remove` with
    /// nothing after it would then take away the project it happens to be in. So this refuses
    /// unless the keys are in a Projects box, where the row is on the screen with the fill on
    /// it, and names the two ways to ask in the refusal.
    ///
    /// `refusal` is the sentence for a caller with no cursor, which names the way to ask.
    pub fn project_of_cursor(&self, refusal: &str) -> Result<ProjectId, ApiError> {
        let client = self.view()?;
        if !super::list::in_a_projects_box(self, &client) {
            return Err(ApiError::invalid_params(refusal));
        }
        self.project_of_view()
    }

    /// The workspace of the row the cursor is on, for a delete that named none.
    ///
    /// `workspace_of_view` falls back to the caller's own workspace, which is right for
    /// naming one and wrong for deleting one: a shell that typed `workspace delete` with
    /// nothing after it would then remove the workspace it is standing in, tabs
    /// and all. So this refuses unless the keys are in a Projects box, where the row is on
    /// the screen with the fill on it, and names the way to ask in the refusal.
    ///
    /// The same rule as `project_of_cursor`, and for the same reason. `D` is the key it
    /// exists for (MUX-50).
    pub fn workspace_of_cursor(&self) -> Result<WorkspaceId, ApiError> {
        let client = self.view()?;
        if !super::list::in_a_projects_box(self, &client) {
            return Err(ApiError::invalid_params("name a workspace to delete"));
        }
        self.workspace_of_view()
    }

    /// The project the calling client is looking at, for a call that named none.
    pub fn project_of_view(&self) -> Result<ProjectId, ApiError> {
        let workspace = self.workspace_of_view()?;
        self.model
            .project_of_workspace(&workspace)
            .map(|p| p.id.clone())
            .ok_or_else(|| {
                ApiError::not_found(format!(
                    "workspace {workspace} is in no project; name the project"
                ))
            })
    }
}
