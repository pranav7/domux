//! `pane.*`

use super::{ok, Ctx};
use crate::copy_mode::CopyMode;
use domux_core::api::{
    Ack, ApiError, PaneClaimParams, PaneInfo, PaneReadParams, PaneReadResult, PaneResizeParams,
    PaneSendKeyParams, PaneSendTextParams, PaneSplitParams, PaneSwapParams, PaneTargetParams,
    SwapResult, TabTargetParams, ZoomResult,
};
use domux_core::ids::PaneId;
use domux_core::keymap::KeyName;
use domux_term::{Emulator, KeyAction, KeyEvent, Mode, ScrollbackPos};
use serde_json::Value;

pub fn list(ctx: &mut Ctx, p: TabTargetParams) -> Result<Value, ApiError> {
    let tab = ctx.resolve_tab_param(p.tab.as_deref())?;
    let ids = ctx
        .model
        .tab(&tab)
        .map(|t| t.layout.pane_ids())
        .unwrap_or_default();
    let infos: Vec<PaneInfo> = ids.iter().filter_map(|id| ctx.pane_info(id)).collect();
    ok(infos)
}

pub fn split(ctx: &mut Ctx, p: PaneSplitParams) -> Result<Value, ApiError> {
    let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
    let cwd = p
        .cwd
        .clone()
        .or_else(|| ctx.model.pane(&pane).map(|x| x.cwd.clone()))
        .unwrap_or_default();
    let (new, events) = ctx.model.split_pane(&pane, p.dir, cwd)?;
    ctx.events.extend(events);
    ctx.pending_spawns.push(new.clone());
    ctx.view_dirty = true;
    // The new pane has no runtime yet - the core spawns it after this returns - so its
    // size reads 0x0 here. `focused` is the one field the split itself settles.
    let mut info = ctx
        .pane_info(&new)
        .ok_or_else(|| ApiError::internal("the new pane vanished"))?;
    info.focused = true;
    ok(info)
}

pub fn close(ctx: &mut Ctx, p: PaneTargetParams) -> Result<Value, ApiError> {
    let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
    let (panes, _, events) = ctx.model.close_pane(&pane)?;
    ctx.events.extend(events);
    ctx.pending_kills.extend(panes);
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

pub fn focus(ctx: &mut Ctx, p: PaneTargetParams) -> Result<Value, ApiError> {
    let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
    let loc = ctx
        .model
        .pane_location(&pane)
        .ok_or_else(|| ApiError::not_found(format!("pane {pane} does not exist")))?;
    // A call over a link focuses the pane in its tab and moves no view: the view is on the other
    // machine.
    if !ctx.from_link {
        let client = ctx.view()?;
        if ctx.model.client(&client).is_some_and(|c| c.tab != loc.tab) {
            let events = ctx.model.select_tab(&client, &loc.tab)?;
            ctx.events.extend(events);
        }
    }
    let events = ctx.model.focus_pane(&pane)?;
    ctx.events.extend(events);
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

pub fn zoom(ctx: &mut Ctx, p: PaneTargetParams) -> Result<Value, ApiError> {
    let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
    let loc = ctx
        .model
        .pane_location(&pane)
        .ok_or_else(|| ApiError::not_found(format!("pane {pane} does not exist")))?;
    if ctx
        .model
        .tab(&loc.tab)
        .map(|t| t.focused != pane)
        .unwrap_or(true)
    {
        let events = ctx.model.focus_pane(&pane)?;
        ctx.events.extend(events);
    }
    let events = ctx.model.toggle_zoom(&loc.tab)?;
    ctx.events.extend(events);
    ctx.view_dirty = true;
    ok(ZoomResult {
        zoomed: ctx.model.tab(&loc.tab).and_then(|t| t.zoomed.clone()),
    })
}

/// Enters copy mode on the pane, or leaves it when already in it. Task 19 gives `CopyMode`
/// its keys; here it only exists.
pub fn copy_mode(ctx: &mut Ctx, p: PaneTargetParams) -> Result<Value, ApiError> {
    let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
    let rt = ctx
        .panes
        .get_mut(&pane)
        .ok_or_else(|| ApiError::not_found(format!("pane {pane} has no terminal")))?;
    if rt.copy.take().is_none() {
        let cursor = rt.emulator.cursor();
        rt.copy = Some(CopyMode::new(rt.emulator.size(), (cursor.row, cursor.col)));
    }
    let on = rt.copy.is_some();
    rt.dirty = true;
    ctx.model.set_pane_copy_mode(&pane, on);
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

/// What `clear(1)` writes: cursor home, erase the screen, erase the scrollback. The three
/// together are what "clear" means, and the third is the one a terminfo without `E3` leaves
/// out, which is how a clear comes to leave history behind.
const CLEARS_THE_PANE: &[u8] = b"\x1b[H\x1b[2J\x1b[3J";

/// Empties the pane: its screen and its scrollback, with nothing left to scroll back to.
///
/// The bytes go to the pane's own emulator and never to its program, which is the whole
/// point of having this as well as the `clear` command. A shell whose line editor is holding
/// rubbish - the reply to a device attributes query that arrived at the prompt, which is
/// what a binary file printed to a terminal does - will not run `clear` when you type it,
/// because what you typed is not what it has. This key does not ask the program for
/// anything.
///
/// The alternate screen is refused. There is no scrollback to erase there, and the screen
/// belongs to a full screen program that will not know to redraw it: clearing would leave the
/// reader looking at a blank pane with a live editor behind it (principle 2).
///
/// Copy mode ends, because the history it was walking is what this just took away.
pub fn clear(ctx: &mut Ctx, p: PaneTargetParams) -> Result<Value, ApiError> {
    let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
    let rt = ctx
        .panes
        .get_mut(&pane)
        .ok_or_else(|| ApiError::not_found(format!("pane {pane} has no terminal")))?;
    if rt.emulator.mode_active(Mode::AltScreen) {
        return Err(ApiError::refused(format!(
            "pane {pane} is running a full screen program, which owns its screen; there is no scrollback to clear"
        )));
    }
    rt.feed(CLEARS_THE_PANE);
    let was_in_copy_mode = rt.copy.take().is_some();
    if was_in_copy_mode {
        ctx.model.set_pane_copy_mode(&pane, false);
    }
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

pub fn resize(ctx: &mut Ctx, p: PaneResizeParams) -> Result<Value, ApiError> {
    let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
    let loc = ctx
        .model
        .pane_location(&pane)
        .ok_or_else(|| ApiError::not_found(format!("pane {pane} does not exist")))?;
    let area = ctx.tab_area(&loc.tab);
    // The bool `resize_pane` returns says an ancestor split owned the axis, not that the
    // geometry moved, so it is deliberately not reported. `Ack.ok` means the call ran.
    ctx.model.resize_pane(&pane, p.dir, p.cells, area)?;
    ctx.view_dirty = true;
    ok(Ack { ok: true })
}

/// Trades the pane's place with its neighbour, as tmux's `swap-pane` does. `Model::swap_pane`
/// has the rules; this measures the workpanel the way `pane.resize` and a focus move do, so a
/// direction names the pane the reader sees there.
pub fn swap(ctx: &mut Ctx, p: PaneSwapParams) -> Result<Value, ApiError> {
    let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
    let loc = ctx
        .model
        .pane_location(&pane)
        .ok_or_else(|| ApiError::not_found(format!("pane {pane} does not exist")))?;
    let area = ctx.tab_area(&loc.tab);
    let (with, events) = ctx.model.swap_pane(&pane, p.dir, area)?;
    ctx.view_dirty |= with.is_some();
    ctx.events.extend(events);
    ok(SwapResult { with })
}

/// Writes the text as typed. `\n` becomes `\r`, which is what Enter sends.
pub fn send_text(ctx: &mut Ctx, p: PaneSendTextParams) -> Result<Value, ApiError> {
    let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
    ctx.write_to_pane(&pane, p.text.replace('\n', "\r").as_bytes())?;
    seen_by_input(ctx, &pane);
    ok(Ack { ok: true })
}

pub fn send_key(ctx: &mut Ctx, p: PaneSendKeyParams) -> Result<Value, ApiError> {
    let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
    let name = KeyName::parse(&p.key).map_err(ApiError::invalid_params)?;
    let rt = ctx
        .panes
        .get_mut(&pane)
        .ok_or_else(|| ApiError::not_found(format!("pane {pane} has no terminal")))?;
    let mut out = Vec::new();
    rt.emulator.encode_key(
        &KeyEvent {
            key: name.key,
            mods: name.mods,
            action: KeyAction::Press,
        },
        &mut out,
    );
    rt.write(&out);
    seen_by_input(ctx, &pane);
    ok(Ack { ok: true })
}

/// Input reached `pane`, so the agent there has been seen (interface spec 6.5). The rule
/// itself is `Model::clear_unseen_for_pane`; this records what it produced, as `Core`'s own
/// `seen_by_input` does for a key press and a paste.
///
/// These two methods are input in the same sense a keystroke is: a caller with a command line
/// typing into a pane is the only way an agent can be answered from a script, and the dot
/// means "something changed since you last looked" whichever surface did the looking.
fn seen_by_input(ctx: &mut Ctx, pane: &PaneId) {
    let cleared = ctx.model.clear_unseen_for_pane(pane);
    ctx.view_dirty |= !cleared.is_empty();
    ctx.events.extend(cleared);
}

/// The last `lines` lines ending at the cursor's row (default: as many as the screen has
/// rows), scrollback included. Rows below the cursor are blank and are not content.
///
/// `lines` is counted in screen rows, because that is what the range is built from; the text
/// that comes back is in logical lines, because `text_in_range` rejoins a line the screen
/// wrapped. So a pane whose output wrapped answers with fewer lines than were asked for, which
/// is the right answer for a caller that wants what was written rather than how it was drawn.
pub fn read(ctx: &mut Ctx, p: PaneReadParams) -> Result<Value, ApiError> {
    let pane = ctx.resolve_pane_param(p.pane.as_deref())?;
    let rt = ctx
        .panes
        .get_mut(&pane)
        .ok_or_else(|| ApiError::not_found(format!("pane {pane} has no terminal")))?;
    let size = rt.emulator.size();
    let end = rt.emulator.scrollback_len() + rt.emulator.cursor().row as usize;
    let lines = p.lines.unwrap_or(size.rows as usize).max(1).min(end + 1);
    // A read the emulator could not make is reported as the failure it is. Empty text is a
    // pane with nothing on it, and the caller may not be left to guess which it got.
    let text = rt
        .emulator
        .text_in_range(
            ScrollbackPos {
                row: end + 1 - lines,
                col: 0,
            },
            ScrollbackPos {
                row: end,
                col: size.cols.saturating_sub(1),
            },
        )
        .ok_or_else(|| ApiError::internal(format!("pane {pane} could not be read")))?;
    ok(PaneReadResult {
        text: text.trim_end_matches('\n').to_string(),
    })
}

/// `pane.claim_passthrough`: the calling process takes the passthrough keys in `pane` while
/// it is in the pane's foreground process group (decision 0054).
pub fn claim_passthrough(ctx: &mut Ctx, p: PaneClaimParams) -> Result<Value, ApiError> {
    let pid = claimant(ctx)?;
    let pane = ctx.model.resolve_pane(&p.pane)?;
    let deps = ctx.deps;
    let runtime = ctx
        .panes
        .get_mut(&pane)
        .ok_or_else(|| ApiError::not_found(format!("pane {pane} has no terminal")))?;
    runtime
        .claims
        .claim(pid, |held| deps.inspector.is_alive(held));
    ok(Ack { ok: true })
}

/// `pane.release_passthrough`: the calling process gives the keys in `pane` back.
pub fn release_passthrough(ctx: &mut Ctx, p: PaneClaimParams) -> Result<Value, ApiError> {
    let pid = claimant(ctx)?;
    let pane = ctx.model.resolve_pane(&p.pane)?;
    let runtime = ctx
        .panes
        .get_mut(&pane)
        .ok_or_else(|| ApiError::not_found(format!("pane {pane} has no terminal")))?;
    runtime.claims.release(pid);
    ok(Ack { ok: true })
}

/// The process a claim belongs to: the one at the other end of the socket. A key press has
/// none, so a key bound to either method is refused.
fn claimant(ctx: &Ctx) -> Result<u32, ApiError> {
    ctx.caller.ok_or_else(|| {
        ApiError::refused(
            "only a program in the pane can claim or release its keys, over the socket",
        )
    })
}
