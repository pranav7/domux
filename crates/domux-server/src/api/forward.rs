//! Where a call runs when its target is a remote's (decision 0069). A change to a remote object
//! runs the remote's handler, over the link, so there is one implementation of each operation.
//! A read of the copy and a change to this machine's view run here. A claim on a remote pane is
//! refused, because a program claims its keys on the machine it runs on.

use super::Ctx;
use crate::remote::not_connected;
use domux_core::api::{
    ApiError, Method, PaneReadParams, PaneResizeParams, PaneSendKeyParams, PaneSendTextParams,
    PaneSplitParams, PaneSwapParams, PaneTargetParams, ProjectRemoveParams, TabCreateParams,
    TabRenameParams, TabTargetParams, WorkspaceClearParams, WorkspaceCreateParams,
    WorkspaceDeleteParams, WorkspaceRenameParams, WorkspaceTargetParams,
};
use domux_core::ids::ClientId;
use domux_core::remote::LinkState;
use serde::Serialize;
use serde_json::Value;

/// Where one call runs.
pub enum Routed {
    /// This server's handler runs it.
    Local,
    /// The remote's handler runs it, and the core sends it.
    Forward(Forwarded),
    /// Nobody runs it.
    Refused(ApiError),
}

/// A call for a remote's handler: every target resolved here, named in the remote's ids, and no
/// client, because a client is this server's.
pub struct Forwarded {
    pub host: String,
    pub method: String,
    pub params: Value,
    /// The client the call acts for here: the one a follow-up moves, and the one a key's failure
    /// is told to.
    pub client: Option<ClientId>,
    pub follow_up: FollowUp,
}

/// What the handler would have done here for the calling client, which the core does once the
/// remote has answered: a call over the link acts for no client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowUp {
    None,
    /// `tab.create` selects the new tab for the calling client when it is in that workspace.
    SelectTab,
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
            let host = ctx.model.remote_of_workspace(&ws);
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
                ctx.model.remote_of_tab(&tab),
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
                ctx.model.remote_of_tab(&tab),
                method,
                params,
                FollowUp::None,
            )
        }
        PaneSplit(p) => {
            let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
            let params = PaneSplitParams {
                pane: Some(pane.to_string()),
                client: None,
                ..p.clone()
            };
            forward(
                ctx,
                ctx.model.remote_of_pane(&pane),
                method,
                params,
                FollowUp::None,
            )
        }
        PaneClose(p) | PaneClear(p) => {
            let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
            let params = PaneTargetParams {
                pane: Some(pane.to_string()),
                client: None,
            };
            forward(
                ctx,
                ctx.model.remote_of_pane(&pane),
                method,
                params,
                FollowUp::None,
            )
        }
        PaneResize(p) => {
            let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
            let params = PaneResizeParams {
                pane: Some(pane.to_string()),
                client: None,
                ..p.clone()
            };
            forward(
                ctx,
                ctx.model.remote_of_pane(&pane),
                method,
                params,
                FollowUp::None,
            )
        }
        PaneSwap(p) => {
            let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
            let params = PaneSwapParams {
                pane: Some(pane.to_string()),
                client: None,
                ..p.clone()
            };
            forward(
                ctx,
                ctx.model.remote_of_pane(&pane),
                method,
                params,
                FollowUp::None,
            )
        }
        PaneSendText(p) => {
            let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
            let params = PaneSendTextParams {
                pane: Some(pane.to_string()),
                client: None,
                ..p.clone()
            };
            forward(
                ctx,
                ctx.model.remote_of_pane(&pane),
                method,
                params,
                FollowUp::None,
            )
        }
        PaneSendKey(p) => {
            let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
            let params = PaneSendKeyParams {
                pane: Some(pane.to_string()),
                client: None,
                ..p.clone()
            };
            forward(
                ctx,
                ctx.model.remote_of_pane(&pane),
                method,
                params,
                FollowUp::None,
            )
        }
        PaneRead(p) => {
            let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
            let params = PaneReadParams {
                pane: Some(pane.to_string()),
                client: None,
                ..p.clone()
            };
            forward(
                ctx,
                ctx.model.remote_of_pane(&pane),
                method,
                params,
                FollowUp::None,
            )
        }
        PaneClaimPassthrough(p) | PaneReleasePassthrough(p) => {
            // A pane that does not resolve is the handler's to refuse, in its own words.
            let Ok(pane) = ctx.model.resolve_pane(&p.pane) else {
                return Ok(Routed::Local);
            };
            Ok(match ctx.model.remote_of_pane(&pane) {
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
                ..p.clone()
            };
            let host = ctx.model.remote_of_project(&project);
            forward(ctx, host, method, params, FollowUp::None)
        }
        WorkspaceClear(p) => {
            let ws = ctx.resolve_workspace_param(p.workspace.as_deref())?;
            if asks_here(ctx, p.yes) {
                return Ok(Routed::Local);
            }
            let params = WorkspaceClearParams {
                workspace: Some(ws.to_string()),
                yes: p.yes,
            };
            let host = ctx.model.remote_of_workspace(&ws);
            forward(ctx, host, method, params, FollowUp::None)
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
            let host = ctx.model.remote_of_workspace(&ws);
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
            let host = ctx.model.remote_of_workspace(&ws);
            forward(ctx, host, method, params, FollowUp::None)
        }
        WorkspaceClearName(p) => {
            let ws = ctx.resolve_workspace_param(p.workspace.as_deref())?;
            let params = WorkspaceTargetParams {
                workspace: Some(ws.to_string()),
            };
            let host = ctx.model.remote_of_workspace(&ws);
            forward(ctx, host, method, params, FollowUp::None)
        }
        // Every project at once is this machine's own: `remove_all` leaves the copies to their
        // remotes.
        ProjectRemove(p) if p.all => Ok(Routed::Local),
        ProjectRemove(p) => {
            let project = match p.project.as_deref() {
                Some(target) => ctx.resolve_project_param(target)?,
                None => ctx.project_of_cursor()?,
            };
            if asks_here(ctx, p.yes) {
                return Ok(Routed::Local);
            }
            let params = ProjectRemoveParams {
                project: Some(project.to_string()),
                yes: p.yes,
                all: false,
            };
            let host = ctx.model.remote_of_project(&project);
            forward(ctx, host, method, params, FollowUp::None)
        }
        // Lists and agent reads answer from the copy. A selection, a focus, a zoom and copy mode
        // change this machine's view, and the core sends the focus and the zoom of a remote tab
        // after the batch. The rest is this server's own.
        ServerInfo(_) | ServerStop(_) | ServerUpgrade(_) | EventsSubscribe(_) | LinkOpen(_)
        | ConfigReload(_) | ClientDetach(_) | Help(_) | TabList(_) | TabSelect(_) | PaneList(_)
        | PaneFocus(_) | PaneZoom(_) | PaneCopyMode(_) | FocusLeft(_) | FocusRight(_)
        | FocusUp(_) | FocusDown(_) | FocusLast(_) | FocusRegion(_) | FocusPane(_)
        | FocusNextRegion(_) | ProjectList(_) | ProjectAdd(_) | WorkspaceList(_)
        | WorkspaceFocus(_) | SwitcherOpen(_) | SwitcherClose(_) | SidebarToggle(_)
        | SidebarShow(_) | SidebarHide(_) | ListDown(_) | ListUp(_) | ListActivate(_)
        | ListFilter(_) | AgentList(_) | AgentGet(_) | AgentSelf(_) | AgentReport(_)
        | AgentFocus(_) | AgentSend(_) | AgentRead(_) | AgentWait(_) | AgentsOpen(_)
        | AgentsClose(_) | StayAwakeEnable(_) | StayAwakeDisable(_) | StayAwakeToggle(_)
        | RemoteAdd(_) | RemoteList(_) | RemoteConnect(_) | RemoteRemove(_) => Ok(Routed::Local),
    }
}

/// Whether a destructive call asks its question here first: a key with no consent yet. The
/// question is asked on the screen the key was pressed on, and the call its answer sends carries
/// the `yes` to the remote.
fn asks_here(ctx: &Ctx, yes: bool) -> bool {
    ctx.from_key && !yes
}

/// The call for `host`'s handler, or `Local` when the target is this machine's. The link
/// must be live. `params` names its targets in local ids and has no client; the ids go out as
/// the remote's, and nothing else in the params is rewritten.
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
    }
    ctx.model.ids_to_remote(host, &mut params)?;
    Ok(Routed::Forward(Forwarded {
        host: host.to_string(),
        method: method.name().to_string(),
        params,
        client: ctx.view_or_none(),
        follow_up,
    }))
}
