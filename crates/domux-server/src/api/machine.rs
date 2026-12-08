//! `machine.*`: the machines this server reaches over ssh (decision 0069). A machine is recorded
//! in the state file, as a project is. Its link is the core's: a handler asks for a connect,
//! and the core runs it and answers the call once the link is live.

use super::{ok, Ctx};
use crate::machine::{Connect, Links};
use domux_core::api::{Ack, ApiError, MachineAddParams, MachineInfo, MachineTargetParams};
use domux_core::machine::{LinkState, DEFAULT_COMMAND};
use domux_core::model::machine::not_a_machine;
use domux_core::model::Model;
use serde_json::Value;

/// One machine as `machine.list` reports it, or `None` for a host that is no machine.
pub fn info(model: &Model, links: &Links, host: &str) -> Option<MachineInfo> {
    let machine = model.machine(host)?;
    Some(MachineInfo {
        host: machine.host.clone(),
        command: machine.command.clone(),
        state: links.state(host),
        last_line: links.last_line(host).map(str::to_string),
        projects: model
            .projects
            .iter()
            .filter(|p| p.machine.as_deref() == Some(host))
            .count(),
    })
}

/// Records the machine and connects to it in the foreground. The answer comes once the link is
/// live and the copy holds the machine's projects, or with the reason it could not be reached; a
/// machine that could not be reached stays recorded, and the server tries it again in the
/// background.
pub fn add(ctx: &mut Ctx, p: MachineAddParams) -> Result<Value, ApiError> {
    let command = p.command.unwrap_or_else(|| DEFAULT_COMMAND.to_string());
    if command.trim().is_empty() {
        return Err(ApiError::invalid_params(format!(
            "the command ssh runs on {} is empty; leave it out to run {DEFAULT_COMMAND}",
            p.host
        )));
    }
    ctx.events.extend(ctx.model.add_machine(&p.host, &command)?);
    ctx.view_dirty = true;
    connect_in_the_foreground(ctx, p.host)
}

/// Every machine, in the order the state file holds them.
pub fn list(ctx: &mut Ctx) -> Result<Value, ApiError> {
    let infos: Vec<MachineInfo> = ctx
        .model
        .machines
        .iter()
        .filter_map(|r| info(ctx.model, ctx.links, &r.host))
        .collect();
    ok(infos)
}

/// Connects in the foreground, and answers once the link is live and has sent its first tree. A
/// link that is already live answers at once.
pub fn connect(ctx: &mut Ctx, p: MachineTargetParams) -> Result<Value, ApiError> {
    if ctx.model.machine(&p.host).is_none() {
        return Err(not_a_machine(&p.host));
    }
    connect_in_the_foreground(ctx, p.host)
}

/// Forgets the machine: its link ends, and its projects, its agent records and its table of ids
/// go. Nothing on the machine changes.
pub fn remove(ctx: &mut Ctx, p: MachineTargetParams) -> Result<Value, ApiError> {
    let (panes, events) = ctx.model.remove_machine(&p.host)?;
    ctx.drop_links.push(p.host.clone());
    ctx.events.extend(events);
    ctx.events
        .extend(super::project::reseat_stranded_clients(ctx.model));
    ctx.pending_kills.extend(panes);
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

/// Connects to `machine` in the foreground when its link is not live, for a row the user
/// selected (decision 0069): a machine that is down comes back while the user watches, rather
/// than at the next background retry. A row of this machine connects nothing.
pub fn connect_if_down(ctx: &mut Ctx, machine: Option<&str>) {
    let Some(host) = machine else {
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
