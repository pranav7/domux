//! `remote.*`: the machines this server reaches over ssh (decision 0069). A remote is recorded
//! in the state file, as a project is. Its link is the core's: a handler asks for a connect,
//! and the core runs it and answers the call once the link is live.

use super::{ok, Ctx};
use crate::remote::{Connect, Links};
use domux_core::api::{Ack, ApiError, RemoteAddParams, RemoteInfo, RemoteTargetParams};
use domux_core::model::remote::not_a_remote;
use domux_core::model::Model;
use domux_core::remote::{LinkState, DEFAULT_COMMAND};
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
/// live and the copy holds the remote's projects, or with the reason it could not be reached; a
/// remote that could not be reached stays recorded, and the server tries it again in the
/// background.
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

/// Connects in the foreground, and answers once the link is live and has sent its first tree. A
/// link that is already live answers at once.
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
    ctx.events
        .extend(super::project::reseat_stranded_clients(ctx.model));
    ctx.pending_kills.extend(panes);
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

/// Connects to `remote` in the foreground when its link is not live, for a row the user
/// selected (decision 0069): a remote that is down comes back while the user watches, rather
/// than at the next background retry. A row of this machine connects nothing.
pub fn connect_if_down(ctx: &mut Ctx, remote: Option<&str>) {
    let Some(host) = remote else {
        return;
    };
    if ctx.links.state(host) == LinkState::Live {
        return;
    }
    ctx.connects.push(Connect {
        host: host.to_string(),
        foreground: true,
        carries_reply: false,
    });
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
