//! `remote.*`: the machines this server reaches over ssh (decision 0069). A remote is recorded
//! in the state file, as a project is. Its link is the core's: a handler asks for a connect,
//! and the core runs it and answers the call once the link is live.

use super::{ok, Ctx};
use crate::remote::{Connect, Links};
use domux_core::api::{Ack, ApiError, Event, RemoteAddParams, RemoteInfo, RemoteTargetParams};
use domux_core::ids::{ClientId, TabId};
use domux_core::model::remote::not_a_remote;
use domux_core::model::Model;
use domux_core::remote::DEFAULT_COMMAND;
use serde_json::Value;

/// One remote as `remote.list` reports it, or `None` for a host that is no remote.
pub fn info(model: &Model, links: &Links, host: &str) -> Option<RemoteInfo> {
    let remote = model.remote(host)?;
    Some(RemoteInfo {
        host: remote.host.clone(),
        command: remote.command.clone(),
        state: links.state(host),
        last_line: links.last_line(host).map(str::to_string),
        projects: model
            .projects
            .iter()
            .filter(|p| p.remote.as_deref() == Some(host))
            .count(),
    })
}

/// Records the remote and connects to it in the foreground. The answer comes once the link is
/// live, or with the reason it could not be reached; a remote that could not be reached stays
/// recorded, and the server tries it again in the background.
pub fn add(ctx: &mut Ctx, p: RemoteAddParams) -> Result<Value, ApiError> {
    let command = p.command.unwrap_or_else(|| DEFAULT_COMMAND.to_string());
    if command.trim().is_empty() {
        return Err(ApiError::invalid_params(format!(
            "the command ssh runs on {} is empty; leave it out to run {DEFAULT_COMMAND}",
            p.host
        )));
    }
    ctx.events.extend(ctx.model.add_remote(&p.host, &command)?);
    ctx.view_dirty = true;
    connect_in_the_foreground(ctx, p.host)
}

/// Every remote, in the order the state file holds them.
pub fn list(ctx: &mut Ctx) -> Result<Value, ApiError> {
    let infos: Vec<RemoteInfo> = ctx
        .model
        .remotes
        .iter()
        .filter_map(|r| info(ctx.model, ctx.links, &r.host))
        .collect();
    ok(infos)
}

/// Connects in the foreground, and answers once the link is live. A link that is already live
/// answers at once.
pub fn connect(ctx: &mut Ctx, p: RemoteTargetParams) -> Result<Value, ApiError> {
    if ctx.model.remote(&p.host).is_none() {
        return Err(not_a_remote(&p.host));
    }
    connect_in_the_foreground(ctx, p.host)
}

/// Forgets the remote: its link ends, and its projects, its agent records and its table of ids
/// go. Nothing on the remote changes.
pub fn remove(ctx: &mut Ctx, p: RemoteTargetParams) -> Result<Value, ApiError> {
    let (panes, events) = ctx.model.remove_remote(&p.host)?;
    // The task kills its ssh on its own once its queue closes, so nothing waits for it here.
    drop(ctx.links.drop_link(
        &p.host,
        &ApiError::not_found(format!("{} was removed", p.host)),
    ));
    ctx.events.extend(events);
    ctx.events.extend(reseat_clients(ctx.model));
    ctx.pending_kills.extend(panes);
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

/// Asks the core for a foreground connect that carries the answer. The value returned here is
/// not the answer, except to a key, which nobody waits on.
fn connect_in_the_foreground(ctx: &mut Ctx, host: String) -> Result<Value, ApiError> {
    ctx.connects.push(Connect {
        host,
        foreground: true,
        carries_reply: true,
    });
    ctx.defer_reply = true;
    ok(Ack { ok: true })
}

/// Moves every client off what a remote's copy no longer holds. A client whose workspace went
/// moves as `project.remove` moves one. A client whose tab went from a workspace that stands
/// moves to that workspace's remembered tab or its first, and to the first tab anywhere when
/// the workspace has none.
pub fn reseat_clients(model: &mut Model) -> Vec<Event> {
    let mut events = super::project::reseat_stranded_clients(model);
    let landing = model
        .projects
        .iter()
        .flat_map(|p| p.workspaces.iter())
        .flat_map(|w| w.tabs.first())
        .map(|t| t.id.clone())
        .next();
    let moves: Vec<(ClientId, TabId)> = model
        .clients
        .iter()
        .filter(|view| model.tab(&view.tab).is_none())
        .filter_map(|view| {
            let ws = model.workspace(&view.workspace);
            let tab = ws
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
    for (client, tab) in moves {
        match model.select_tab(&client, &tab) {
            Ok(more) => events.extend(more),
            Err(e) => tracing::error!("could not seat client {client} on tab {tab}: {}", e.message),
        }
    }
    events
}
