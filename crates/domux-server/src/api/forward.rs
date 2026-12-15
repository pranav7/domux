//! Where a call runs when its target is a machine's (decision 0069). A change to a machine's object
//! runs the machine's handler, over the link, so there is one implementation of each operation.
//! A read of the copy and a change to this machine's view run here. A claim on a machine's pane is
//! refused, because a program claims its keys on the machine it runs on.

use super::Ctx;
use crate::machine::not_connected;
use domux_core::api::{
    ApiError, Method, PaneReadParams, PaneResizeParams, PaneSendKeyParams, PaneSendTextParams,
    PaneSplitParams, PaneSwapParams, PaneTargetParams, ProjectAddParams, ProjectRemoveParams,
    ProjectRenameParams, TabCreateParams, TabRenameParams, TabTargetParams, WorkspaceCreateParams,
    WorkspaceDeleteParams, WorkspaceRenameParams, WorkspaceTargetParams, WorkspaceWorktreeParams,
};
use domux_core::ids::ClientId;
use domux_core::machine::wire::{
    AGENT_RENAME, PROJECT_ADD_HOME, PROJECT_RENAME, WORKSPACE_WORKTREE,
};
use domux_core::machine::LinkState;
use domux_core::model::machine::not_a_machine;
use serde::Serialize;
use serde_json::Value;

/// Where one call runs.
pub enum Routed {
    /// This server's handler runs it.
    Local,
    /// The machine's handler runs it, and the core sends it.
    Forward(Forwarded),
    /// Nobody runs it.
    Refused(ApiError),
}

/// A call for a machine's handler: every target resolved here, named in the machine's ids, and no
/// client, because a client is this server's.
pub struct Forwarded {
    pub host: String,
    pub method: String,
    pub params: Value,
    /// The client the call acts for here: the one a follow-up moves, and the one a key's failure
    /// is told to.
    pub client: Option<ClientId>,
    pub follow_up: FollowUp,
    /// The call moves where input lands, so input bound for the machine's panes waits for its
    /// answer.
    pub moves_input: bool,
}

/// What the handler would have done here for the calling client, which the core does once the
/// machine has answered: a call over the link acts for no client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowUp {
    None,
    /// `tab.create` selects the new tab for the calling client when it is in that workspace.
    SelectTab,
    /// `workspace.create` says `created_pill` in the calling client's hint row.
    SayCreated,
}

/// Where `method` runs. Every target is resolved through the resolver its handler uses, so a
/// call names the same object whichever machine runs it.
///
/// One arm for each method and no catch-all, so a new method does not compile until someone
/// says where it runs.
pub fn route(method: &Method, ctx: &Ctx) -> Result<Routed, ApiError> {
    use Method::*;
    match method {
        TabCreate(p) => {
            let ws = super::tab::workspace_param(ctx, p.workspace.as_deref())?;
            let params = TabCreateParams {
                workspace: Some(ws.to_string()),
                client: None,
                ..p.clone()
            };
            let host = ctx.model.machine_of_workspace(&ws);
            forward(ctx, host, method, params, FollowUp::SelectTab)
        }
        // With no name it opens the prompt here, and saving the prompt sends the named call.
        TabRename(p) if p.name.is_none() => Ok(Routed::Local),
        TabRename(p) => {
            let tab = ctx.resolve_tab_param(p.tab.as_deref())?;
            let params = TabRenameParams {
                tab: Some(tab.to_string()),
                name: p.name.clone(),
                client: None,
            };
            forward(
                ctx,
                ctx.model.machine_of_tab(&tab),
                method,
                params,
                FollowUp::None,
            )
        }
        TabClearName(p) | TabClose(p) => {
            let tab = ctx.resolve_tab_param(p.tab.as_deref())?;
            let params = TabTargetParams {
                tab: Some(tab.to_string()),
                client: None,
            };
            forward(
                ctx,
                ctx.model.machine_of_tab(&tab),
                method,
                params,
                FollowUp::None,
            )
        }
        PaneSplit(p) => on_pane(ctx, method, p.pane.as_deref(), |pane| PaneSplitParams {
            pane,
            client: None,
            ..p.clone()
        }),
        PaneClose(p) | PaneClear(p) => on_pane(ctx, method, p.pane.as_deref(), |pane| {
            PaneTargetParams { pane, client: None }
        }),
        PaneResize(p) => on_pane(ctx, method, p.pane.as_deref(), |pane| PaneResizeParams {
            pane,
            client: None,
            ..p.clone()
        }),
        PaneSwap(p) => on_pane(ctx, method, p.pane.as_deref(), |pane| PaneSwapParams {
            pane,
            client: None,
            ..p.clone()
        }),
        PaneSendText(p) => on_pane(ctx, method, p.pane.as_deref(), |pane| PaneSendTextParams {
            pane,
            client: None,
            ..p.clone()
        }),
        PaneSendKey(p) => on_pane(ctx, method, p.pane.as_deref(), |pane| PaneSendKeyParams {
            pane,
            client: None,
            ..p.clone()
        }),
        PaneRead(p) => on_pane(ctx, method, p.pane.as_deref(), |pane| PaneReadParams {
            pane,
            client: None,
            ..p.clone()
        }),
        PaneClaimPassthrough(p) | PaneReleasePassthrough(p) => {
            // A pane that does not resolve is the handler's to refuse, in its own words.
            let Ok(pane) = ctx.model.resolve_pane(&p.pane) else {
                return Ok(Routed::Local);
            };
            Ok(match ctx.model.machine_of_pane(&pane) {
                Some(host) => Routed::Refused(ApiError::refused(format!(
                    "pane {pane} is on {host}; a program there claims its keys on {host}"
                ))),
                None => Routed::Local,
            })
        }
        WorkspaceCreate(p) => {
            let project = match &p.project {
                Some(name) => ctx.resolve_project_param(name)?,
                None => ctx.project_of_view()?,
            };
            let params = WorkspaceCreateParams {
                project: Some(project.to_string()),
                client: None,
            };
            let host = ctx.model.machine_of_project(&project);
            forward(ctx, host, method, params, FollowUp::SayCreated)
        }
        WorkspaceDelete(p) => {
            let ws = match p.workspace.as_deref() {
                Some(named) => ctx.resolve_workspace_param(Some(named))?,
                None => ctx.workspace_of_cursor()?,
            };
            if asks_here(ctx, p.yes) {
                return Ok(Routed::Local);
            }
            let params = WorkspaceDeleteParams {
                workspace: Some(ws.to_string()),
                ..p.clone()
            };
            let host = ctx.model.machine_of_workspace(&ws);
            forward(ctx, host, method, params, FollowUp::None)
        }
        // With no name it opens the name box here, and saving the box sends the named call.
        WorkspaceRename(p) if p.name.is_none() => Ok(Routed::Local),
        WorkspaceRename(p) => {
            let ws = ctx.resolve_workspace_param(p.workspace.as_deref())?;
            let params = WorkspaceRenameParams {
                workspace: Some(ws.to_string()),
                name: p.name.clone(),
                client: None,
            };
            let host = ctx.model.machine_of_workspace(&ws);
            forward(ctx, host, method, params, FollowUp::None)
        }
        WorkspaceClearName(p) => {
            let ws = ctx.resolve_workspace_param(p.workspace.as_deref())?;
            let params = WorkspaceTargetParams {
                workspace: Some(ws.to_string()),
            };
            let host = ctx.model.machine_of_workspace(&ws);
            forward(ctx, host, method, params, FollowUp::None)
        }
        // The worktree is on the machine that holds the workspace, and so is the git that
        // lists it (decision 0077). An older machine cannot take one on and is told so here.
        WorkspaceWorktree(p) => {
            let ws = ctx.resolve_workspace_param(p.workspace.as_deref())?;
            let host = ctx.model.machine_of_workspace(&ws);
            if let Some(refused) = cannot(
                ctx,
                host,
                WORKSPACE_WORKTREE,
                "tie a workspace to a worktree",
            ) {
                return Ok(refused);
            }
            let params = WorkspaceWorktreeParams {
                workspace: Some(ws.to_string()),
                path: p.path.clone(),
            };
            forward(ctx, host, method, params, FollowUp::None)
        }
        // Every project at once is this machine's own: `remove_all` leaves the copies to their
        // machines.
        ProjectRemove(p) if p.all => Ok(Routed::Local),
        ProjectRemove(p) => {
            let refusal = super::project::REMOVE_NAMES_NONE;
            let project = ctx.project_param_or_cursor(p.project.as_deref(), refusal)?;
            if asks_here(ctx, p.yes) {
                return Ok(Routed::Local);
            }
            let params = ProjectRemoveParams {
                project: Some(project.to_string()),
                yes: p.yes,
                all: false,
            };
            let host = ctx.model.machine_of_project(&project);
            forward(ctx, host, method, params, FollowUp::None)
        }
        // A machine that cannot rename is told so before its box opens. With no name the box
        // opens here, and saving it sends the named call.
        ProjectRename(p) => {
            let refusal = super::project::RENAME_NAMES_NONE;
            let project = ctx.project_param_or_cursor(p.project.as_deref(), refusal)?;
            let host = ctx.model.machine_of_project(&project);
            if let Some(refused) = cannot(ctx, host, PROJECT_RENAME, "rename a project") {
                return Ok(refused);
            }
            if p.name.is_none() {
                return Ok(Routed::Local);
            }
            let params = ProjectRenameParams {
                project: Some(project.to_string()),
                name: p.name.clone(),
                client: None,
            };
            forward(ctx, host, method, params, FollowUp::None)
        }
        // A folder on a machine is registered by the machine's handler, which reads `~` against
        // its own home. An older machine refuses `~` in words about its own rules, so that is
        // refused here, and a full path, which works there, is offered. The CLI writes
        // `devbox:code/app` as `~/code/app`, so the words are about the home and not about `~`.
        ProjectAdd(p) => {
            let Some(host) = p.machine.as_deref() else {
                return Ok(Routed::Local);
            };
            if ctx.model.machine(host).is_none() {
                return Err(not_a_machine(host));
            }
            if p.path.starts_with('~') {
                let full = match p.path.strip_prefix("~/") {
                    Some(rest) => format!("/home/<you>/{rest}"),
                    None => "/home/<you>".to_string(),
                };
                let instead = format!("give the full path, as {host}:{full}");
                let doing = "read a path under its home";
                if let Some(refused) =
                    ctx.links
                        .lacks_unless(host, PROJECT_ADD_HOME, doing, Some(&instead))
                {
                    return Ok(Routed::Refused(refused));
                }
            }
            let params = ProjectAddParams {
                path: p.path.clone(),
                client: None,
                machine: None,
            };
            forward(ctx, Some(host), method, params, FollowUp::None)
        }
        // The record is the machine's, and so is the hook that tells the agent its name
        // (decision 0078). A missing pane is the handler's to refuse, in its own words.
        AgentRename(p) => {
            let host = p
                .pane
                .as_ref()
                .and_then(|pane| ctx.model.machine_of_pane(pane));
            if let Some(refused) = cannot(ctx, host, AGENT_RENAME, "name an agent's session") {
                return Ok(refused);
            }
            forward(ctx, host, method, p, FollowUp::None)
        }
        // Lists and agent reads answer from the copy. A selection, a focus, a zoom and copy mode
        // change this machine's view, and the core sends the focus and the zoom of a machine's tab
        // after the batch. The rest is this server's own.
        ServerInfo(_) | ServerStop(_) | ServerUpgrade(_) | EventsSubscribe(_) | LinkOpen(_)
        | ConfigReload(_) | ClientDetach(_) | Help(_) | TabList(_) | TabSelect(_) | PaneList(_)
        | PaneFocus(_) | PaneZoom(_) | PaneCopyMode(_) | FocusLeft(_) | FocusRight(_)
        | FocusUp(_) | FocusDown(_) | FocusLast(_) | FocusRegion(_) | FocusPane(_)
        | FocusNextRegion(_) | ProjectList(_) | WorkspaceList(_) | WorkspaceFocus(_)
        | SwitcherOpen(_) | SwitcherClose(_) | SidebarToggle(_) | SidebarShow(_)
        | SidebarHide(_) | ListDown(_) | ListUp(_) | ListActivate(_) | ListFilter(_)
        | AgentList(_) | AgentGet(_) | AgentSelf(_) | AgentReport(_) | AgentFocus(_)
        | AgentSend(_) | AgentRead(_) | AgentWait(_) | AgentsOpen(_) | AgentsClose(_)
        | StayAwakeEnable(_) | StayAwakeDisable(_) | StayAwakeToggle(_) | MachineAdd(_)
        | MachineList(_) | MachineConnect(_) | MachineRemove(_) => Ok(Routed::Local),
    }
}

/// A call on one pane: the pane the handler would act on, resolved here, written into the params
/// `build` makes from its id.
fn on_pane<P: Serialize>(
    ctx: &Ctx,
    method: &Method,
    pane: Option<&str>,
    build: impl FnOnce(Option<String>) -> P,
) -> Result<Routed, ApiError> {
    let pane = ctx.resolve_pane_param(pane)?;
    let params = build(Some(pane.to_string()));
    forward(
        ctx,
        ctx.model.machine_of_pane(&pane),
        method,
        params,
        FollowUp::None,
    )
}

/// Whether a call moves where input lands: input typed after it belongs in the pane it leaves
/// focused, so input bound for the machine's panes waits for its answer. A slow call that moves
/// nothing, such as `workspace.create`, holds no input.
fn moves_input(method: &Method) -> bool {
    matches!(
        method,
        Method::PaneSplit(_)
            | Method::PaneClose(_)
            | Method::PaneSwap(_)
            | Method::TabCreate(_)
            | Method::TabClose(_)
    )
}

/// The refusal for a call `host` cannot run, given before it is sent (decision 0072). An older
/// machine would refuse it itself, as an unknown method or in words about its own rules, which
/// send the reader the wrong way. `capability` is what the machine's hello has to name, and
/// `doing` says what the call does, as in "rename a project". A project of this machine, and
/// a machine whose link is not live, are not refused here.
fn cannot(ctx: &Ctx, host: Option<&str>, capability: &str, doing: &str) -> Option<Routed> {
    let refusal = ctx.links.lacks(host?, capability, doing)?;
    Some(Routed::Refused(refusal))
}

/// Whether a destructive call asks its question here first: a key with no consent yet. The
/// question is asked on the screen the key was pressed on, and the call its answer sends carries
/// the `yes` to the machine.
fn asks_here(ctx: &Ctx, yes: bool) -> bool {
    ctx.from_key && !yes
}

/// The call for `host`'s handler, or `Local` when the target is this machine's. The link
/// must be live. `params` names its targets in local ids and has no client; the ids go out as
/// the machine's, and nothing else in the params is rewritten.
///
/// A field left out goes out absent rather than `null`. The params are part of the link
/// (decision 0069), and the machine may be an older build whose params deny a field this build
/// added: a field the caller did not give must not be what refuses the call there.
fn forward(
    ctx: &Ctx,
    host: Option<&str>,
    method: &Method,
    params: impl Serialize,
    follow_up: FollowUp,
) -> Result<Routed, ApiError> {
    let Some(host) = host else {
        return Ok(Routed::Local);
    };
    if ctx.links.state(host) != LinkState::Live {
        return Ok(Routed::Refused(not_connected(
            host,
            ctx.links.last_line(host),
        )));
    }
    let mut params = serde_json::to_value(params).map_err(|e| ApiError::internal(e.to_string()))?;
    if let Value::Object(map) = &mut params {
        map.remove("client");
        map.retain(|_, value| !value.is_null());
    }
    ctx.model.ids_to_machine(host, &mut params)?;
    Ok(Routed::Forward(Forwarded {
        host: host.to_string(),
        method: method.name().to_string(),
        params,
        client: ctx.view_or_none(),
        follow_up,
        moves_input: moves_input(method),
    }))
}
