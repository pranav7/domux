//! One handler per method. A keybinding, a CLI subcommand and an API request all arrive
//! here as a `Method` and leave as a `Value` or an `ApiError`.

pub mod agent;
pub mod agents;
pub mod client;
pub mod config;
pub mod focus;
pub mod forward;
pub mod list;
pub mod machine;
pub mod pane;
pub mod project;
pub mod server;
pub mod sidebar;
pub mod stay_awake;
pub mod switcher;
pub mod tab;
pub mod workspace;

use crate::client::ClientConn;
use crate::core::{CoreJob, CoreMsg};
use crate::facts::FactRegistry;
use crate::pane::PaneRuntime;
use crate::{CoreDeps, LoadedConfig};
use domux_core::api::{Ack, ApiError, Event, Method, PaneInfo};
use domux_core::ids::{ClientId, PaneId, TabId};
use domux_core::machine::wire::FocusDir;
use domux_core::model::{Direction, Model, Rect};
use domux_term::Size;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use tokio::sync::mpsc;

/// The workpanel a tab is laid out in when no client shows it. Nothing draws that tab, so
/// the number only has to be a sane terminal for geometry the caller asked about anyway.
const UNVIEWED_SIZE: Size = Size { cols: 80, rows: 24 };

/// Everything a handler may touch. Built by the core for one call.
pub struct Ctx<'a> {
    pub model: &'a mut Model,
    pub panes: &'a mut HashMap<PaneId, PaneRuntime>,
    pub clients: &'a mut HashMap<ClientId, ClientConn>,
    pub config: &'a mut LoadedConfig,
    pub deps: &'a CoreDeps,
    /// What domux observed. A handler reads a fact; it never fetches one, because a fetch
    /// shells out and a handler runs on the core task.
    pub facts: &'a FactRegistry,
    /// The caches and declarations the agent records need: working words, the transcript
    /// reader and the manifest registry. Not persisted.
    pub agents: &'a mut crate::agents::AgentsState,
    /// Whether domux is holding this machine awake, and the holder it started. A handler
    /// takes and gives back the hold through it; the child process is the server's, as a
    /// pane's is.
    pub stay_awake: &'a mut crate::stay_awake::StayAwake,
    pub core_tx: &'a mpsc::Sender<CoreMsg>,
    pub socket_path: &'a PathBuf,
    pub state_dir: &'a PathBuf,
    pub started_at: &'a str,
    /// When this server took over from an upgrade, if it did (decision 0046).
    pub upgraded_at: Option<&'a str>,
    /// When input last reached a pane from a person, for `server.info`.
    pub last_input_at: Option<&'a str>,
    /// Whether an upgrade is under way, which refuses a second.
    pub upgrading: bool,
    /// Set by `server.upgrade` to the binary it accepted. The core starts the upgrade, and
    /// the upgrade answers the caller.
    pub upgrade: Option<std::path::PathBuf>,
    /// The view the call acts on: the pressing client for a keybinding, the `client` param
    /// or the most recent client for an API call.
    pub client: Option<ClientId>,
    /// True when a key press reached this handler rather than the control API. A
    /// destructive operation asks its question on the screen for a key and answers
    /// "Answer with --yes" for a caller that has a command line (interface spec 7.3).
    pub from_key: bool,
    /// The process that made an API call, read from the socket it called on. `None` for a key
    /// press. `agent.report` walks up from it to tell a nested agent from the pane's own
    /// (decision record 0045).
    pub caller: Option<u32>,
    /// True when the call came over a link from another machine's domux (decision 0069). Such
    /// a call names its targets, and never acts for a client attached to this server.
    pub from_link: bool,
    pub events: Vec<Event>,
    /// The lines a handler wants said in the corner of the screen. The core keeps the newest
    /// and draws it for its six seconds; see `crate::toast`.
    pub toasts: Vec<crate::toast::Toast>,
    pub stop_requested: bool,
    /// Set by a handler when it changes something a frame shows. A read-only method leaves
    /// it clear, so answering `server.info` or `pane.list` does not compose a frame for
    /// every attached client.
    pub view_dirty: bool,
    /// What the core must do once the handler returns. A handler is pure over the Model and
    /// the runtime maps; spawning a process, killing one and closing a connection are the
    /// core's, so they are recorded here rather than done in place.
    pub pending_spawns: Vec<PaneId>,
    pub pending_kills: Vec<PaneId>,
    pub detach_clients: Vec<ClientId>,
    /// Set by a config reload that loaded: the respawn guard's blocks are the core's, and a
    /// new config is the signal that the shell it tripped on may be fixed.
    pub release_respawn_blocks: bool,
    /// Work that shells out, for the core to run off its own task (decision record 0006).
    pub jobs: Vec<CoreJob>,
    /// What the jobs in flight have already chosen, keyed by `CoreJob::claim`. A handler
    /// that chooses something reads this so it does not choose what another call in flight
    /// has: see `Core::claims`. Handlers only read it; the core takes and releases the
    /// claims with the jobs themselves.
    pub claims: &'a HashSet<String>,
    /// Set beside a queued job by a handler whose answer that job carries: the caller is
    /// told when the job finishes, and the value this handler returns is not the answer.
    /// The first job queued is the one that carries it.
    pub defer_reply: bool,
    /// The area each tab is laid out in on the other side of a served link (decision 0069),
    /// which `tab_area` answers for a tab no client here shows.
    pub link_areas: &'a HashMap<TabId, Rect>,
    /// The panes some served link watches, each with when a person on a link that watches it
    /// last acted (`ServedLink::active_seq`). A focus move out of one belongs to the view on
    /// the other machine, unless a client here that shows it acted more recently.
    pub link_watched: &'a HashMap<PaneId, u64>,
    /// Focus moves a program in a watched pane asked for, which the core sends to each link
    /// that watches the pane.
    pub focus_requests: Vec<(PaneId, FocusDir)>,
    /// This server's links to its machines (decision 0069). `machine.list` reads their state and
    /// `machine.remove` ends one.
    pub links: &'a mut crate::machine::Links,
    /// The links the core connects once the handler returns. One that carries the reply
    /// answers the call when the link is live, with `defer_reply` set.
    pub connects: Vec<crate::machine::Connect>,
    /// Calls whose target is a machine's, which the core sends to that machine's handler once
    /// `dispatch` returns. The first carries the reply, with `defer_reply` set.
    pub forwards: Vec<forward::Forwarded>,
    /// The links the core forgets once the handler returns: each attempt ends, and every call
    /// still waiting on it is answered.
    pub drop_links: Vec<String>,
}

impl Ctx<'_> {
    /// The client a view method acts on, or `not_found` when none is attached.
    pub fn view(&self) -> Result<ClientId, ApiError> {
        self.view_or_none().ok_or_else(|| {
            ApiError::not_found(format!(
                "no client is attached; run {} to attach one",
                domux_core::names::BIN_NAME
            ))
        })
    }

    /// The same client `view` names, and `None` rather than an error when there is nobody to
    /// name. Only for a method that has something to do with no client attached: today that
    /// is `workspace.focus`, which records the workspace for the client that attaches next
    /// (decision record 0021). Everything else asks `view` and refuses.
    ///
    /// A call over a link has no client here, so this answers `None` for one.
    pub fn view_or_none(&self) -> Option<ClientId> {
        if self.from_link {
            return None;
        }
        self.client
            .clone()
            .or_else(|| self.model.most_recent_client())
    }

    /// The tab a `tab` param names (number, id or name in the view's workspace), or the
    /// view's current tab. A call over a link has no view and names its tab by id.
    pub fn resolve_tab_param(&self, tab: Option<&str>) -> Result<TabId, ApiError> {
        if self.from_link {
            if let Some(id) = tab.and_then(|t| t.parse::<TabId>().ok()) {
                if self.model.tab(&id).is_some() {
                    return Ok(id);
                }
            }
        }
        let client = self.view()?;
        let view = self
            .model
            .client(&client)
            .ok_or_else(|| ApiError::not_found(format!("client {client} is not attached")))?;
        match tab {
            Some(t) => self.model.resolve_tab(&view.workspace, t),
            None => Ok(view.tab.clone()),
        }
    }

    /// The pane a `pane` param names, or the view's focused pane.
    pub fn resolve_pane_param(&self, pane: Option<&str>) -> Result<PaneId, ApiError> {
        match pane {
            Some(p) => self.model.resolve_pane(p),
            None => {
                let client = self.view()?;
                self.model
                    .client_tab(&client)
                    .map(|t| t.focused.clone())
                    .ok_or_else(|| ApiError::not_found(format!("client {client} has no tab")))
            }
        }
    }

    /// The workpanel area of the client used last on `tab`. When no client here shows it, the
    /// area a served link laid it out in, so a pane resized over a link moves by the other
    /// machine's cells, and 80x24 when no link sent one. The same rectangle
    /// `render::draw_panes` draws and `Core::sync_pane_sizes` sizes for.
    pub fn tab_area(&self, tab: &TabId) -> Rect {
        crate::render::latest_among(self.model, tab)
            .or_else(|| self.link_areas.get(tab).copied())
            .unwrap_or_else(|| crate::render::tab_workpanel(self.model, tab, UNVIEWED_SIZE))
    }

    /// Types bytes into a pane's shell, as if they had been typed at the keyboard.
    ///
    /// In place rather than through a list the core drains afterwards. `pending_spawns` and
    /// `pending_kills` exist because starting and killing a process needs the core's spawner;
    /// a write needs nothing a handler does not already hold, and a second mechanism for it
    /// would be a second place to look for where a pane's input comes from.
    ///
    /// One lookup and one message for every handler that types into a pane, so `pane.send_text`
    /// and `agent.resume` cannot come to disagree about what a pane with no terminal is called.
    pub fn write_to_pane(&mut self, pane: &PaneId, bytes: &[u8]) -> Result<(), ApiError> {
        let runtime = self
            .panes
            .get_mut(pane)
            .ok_or_else(|| ApiError::not_found(format!("pane {pane} has no terminal")))?;
        runtime.write(bytes);
        Ok(())
    }

    /// Puts one line of result in the calling client's hint row or footer (interface spec 7.3
    /// and 12.12).
    ///
    /// The rule itself is `core::set_pill`, which `Core::set_pill` also calls: this is that
    /// pill from inside a handler, where `Core::set_pill` is the same one for an answer that
    /// arrives after the handler has returned. A call with no client draws nothing, which is
    /// the honest outcome - a pill is a place on a screen, and a caller with no screen has
    /// already been answered by its reply.
    pub fn set_pill(&mut self, text: String, ok: bool) {
        let at = self.deps.clock.now().to_rfc3339();
        let client = self.client.clone();
        if crate::core::set_pill(self.model, client.as_ref(), text, ok, &at) {
            self.view_dirty = true;
        }
    }

    /// A pane as the API reports it. `cols` and `rows` are its emulator's, which is the
    /// screen its program believes it has, so a pane with no runtime reports 0x0 rather
    /// than a size nothing is drawing.
    pub fn pane_info(&self, pane: &PaneId) -> Option<PaneInfo> {
        let p = self.model.pane(pane)?;
        let loc = self.model.pane_location(pane)?;
        let tab = self.model.tab(&loc.tab)?;
        let size = self
            .panes
            .get(pane)
            .map(|r| r.size())
            .unwrap_or(Size { cols: 0, rows: 0 });
        Some(PaneInfo {
            id: p.id.clone(),
            tab: loc.tab.clone(),
            cwd: p.cwd.clone(),
            command: p.command.clone(),
            title: p.title.clone(),
            pid: p.pid,
            focused: tab.focused == *pane,
            zoomed: tab.zoomed.as_ref() == Some(pane),
            copy_mode: p.copy_mode,
            cols: size.cols,
            rows: size.rows,
        })
    }
}

/// Every method, one arm each. No catch-all: a method added to the table in
/// `domux_core::api` fails to compile here until it has a handler.
///
/// A method declared before its handler answers `unavailable` from a stub arm at the end of
/// the match, and every such arm is on the register: `STILL_UNBUILT` in
/// `crate::core::tests`, which two tests there enforce from both directions. Building one
/// without deleting its line fails `only_the_expected_methods_still_answer_unavailable`, and
/// a stub added anywhere in this function - joined into an or-pattern or standing alone,
/// here or elsewhere - without a matching `STILL_UNBUILT` line fails
/// `every_unavailable_arm_in_dispatch_is_listed_in_still_unbuilt`. Both key off the words
/// "is not built yet", so a stub's message has to end in them.
///
/// The register is M2's (see `fed6573`, which removed the catch-all that used to answer for
/// a method with no handler, and `2d4d3a4`, which put those words back as a declared block):
/// Tasks 12 to 19 emptied it, which was the end state it was built to reach. M3 declares its
/// thirteen methods in one commit and fills them in over Tasks 10 to 18, so it is carrying
/// again, and it is what stops one of those methods from reaching the cut-over unbuilt and
/// unnoticed.
///
/// `workspace.resume` was never on the register and never needed to come off it. M2 gave it a
/// handler that refused in its own words about agents rather than in the register's, and M3
/// replaced that handler with the real resume; both directions key off the words "is not built
/// yet", so a method that refuses in words of its own stays off either way.
///
/// A call whose target is a machine's never reaches the match: `forward::route` sends it to the
/// machine's handler (decision 0069).
pub fn dispatch(method: Method, ctx: &mut Ctx) -> Result<Value, ApiError> {
    match forward::route(&method, ctx)? {
        forward::Routed::Local => {}
        forward::Routed::Refused(e) => return Err(e),
        forward::Routed::Forward(call) => {
            ctx.forwards.push(call);
            ctx.defer_reply = true;
            // Discarded, as a job's handler value is: the machine's answer is the caller's. A key
            // has nobody waiting, and a failure reaches its hint row when the reply arrives.
            return ok(Ack { ok: true });
        }
    }
    use Method::*;
    match method {
        ServerInfo(_) => server::info(ctx),
        ServerStop(_) => server::stop(ctx),
        ServerUpgrade(p) => server::upgrade(ctx, p),
        EventsSubscribe(_) => Err(ApiError::invalid_params(
            "events.subscribe only works on a control API connection, where it turns the connection into a stream",
        )),
        LinkOpen(_) => Err(ApiError::invalid_params(
            "link.open only works on a control API connection, where it turns the connection into a link",
        )),
        ConfigReload(_) => config::reload(ctx),
        ClientDetach(p) => client::detach(ctx, p),
        Help(p) => client::help(ctx, p),
        TabList(p) => tab::list(ctx, p),
        TabCreate(p) => tab::create(ctx, p),
        TabRename(p) => tab::rename(ctx, p),
        TabClearName(p) => tab::clear_name(ctx, p),
        TabClose(p) => tab::close(ctx, p),
        TabSelect(p) => tab::select(ctx, p),
        PaneList(p) => pane::list(ctx, p),
        PaneSplit(p) => pane::split(ctx, p),
        PaneClose(p) => pane::close(ctx, p),
        PaneFocus(p) => pane::focus(ctx, p),
        PaneZoom(p) => pane::zoom(ctx, p),
        PaneCopyMode(p) => pane::copy_mode(ctx, p),
        PaneResize(p) => pane::resize(ctx, p),
        PaneSwap(p) => pane::swap(ctx, p),
        PaneSendText(p) => pane::send_text(ctx, p),
        PaneSendKey(p) => pane::send_key(ctx, p),
        PaneRead(p) => pane::read(ctx, p),
        PaneClear(p) => pane::clear(ctx, p),
        PaneClaimPassthrough(p) => pane::claim_passthrough(ctx, p),
        PaneReleasePassthrough(p) => pane::release_passthrough(ctx, p),
        FocusLeft(p) => focus::step(ctx, p, Direction::Left),
        FocusRight(p) => focus::step(ctx, p, Direction::Right),
        FocusUp(p) => focus::step(ctx, p, Direction::Up),
        FocusDown(p) => focus::step(ctx, p, Direction::Down),
        FocusLast(p) => focus::last(ctx, p),
        FocusRegion(p) => focus::region(ctx, p),
        FocusPane(p) => focus::pane(ctx, p),
        SidebarToggle(p) => sidebar::toggle(ctx, p),
        SidebarShow(p) => sidebar::show(ctx, p),
        SidebarHide(p) => sidebar::hide(ctx, p),
        SwitcherOpen(p) => switcher::open(ctx, p),
        SwitcherClose(p) => switcher::close(ctx, p),
        ProjectList(p) => project::list(ctx, p),
        ProjectAdd(p) => project::add(ctx, p),
        ProjectRemove(p) => project::remove(ctx, p),
        ProjectRename(p) => project::rename(ctx, p),
        WorkspaceCreate(p) => workspace::create(ctx, p),
        WorkspaceClear(p) => workspace::clear(ctx, p),
        WorkspaceDelete(p) => workspace::delete(ctx, p),
        WorkspaceList(p) => workspace::list(ctx, p),
        WorkspaceFocus(p) => workspace::focus(ctx, p),
        WorkspaceRename(p) => workspace::rename(ctx, p),
        WorkspaceClearName(p) => workspace::clear_name(ctx, p),
        ListDown(p) => list::down(ctx, p),
        ListUp(p) => list::up(ctx, p),
        ListActivate(p) => list::activate(ctx, p),
        ListFilter(p) => list::filter(ctx, p),
        // M3's verbs are declared before their handlers, so every caller reads one shape of
        // this API from the first commit of the milestone. Each names what it is waiting for
        // and ends in the register's words, which is what puts it on `STILL_UNBUILT`: the
        // task that builds one replaces its arm and deletes its line there, and the register
        // fails if either half is forgotten.
        AgentList(p) => agent::list(ctx, p),
        AgentGet(p) => agent::get(ctx, p),
        AgentSelf(p) => agent::self_(ctx, p),
        AgentReport(p) => agent::report(ctx, p),
        AgentFocus(p) => agent::focus(ctx, p),
        AgentSend(_) => Err(ApiError::unavailable(
            "domux has no messaging between agents, so agent.send is not built yet",
        )),
        AgentRead(_) => Err(ApiError::unavailable(
            "domux has no messaging between agents, so agent.read is not built yet",
        )),
        AgentWait(_) => Err(ApiError::unavailable(
            "domux has no messaging between agents, so agent.wait is not built yet",
        )),
        AgentsOpen(p) => agents::open(ctx, p),
        AgentsClose(p) => agents::close(ctx, p),
        FocusNextRegion(p) => focus::next_region(ctx, p),
        StayAwakeEnable(_) => stay_awake::enable(ctx),
        StayAwakeDisable(_) => stay_awake::disable(ctx),
        StayAwakeToggle(_) => stay_awake::toggle(ctx),
        MachineAdd(p) => machine::add(ctx, p),
        MachineList(_) => machine::list(ctx),
        MachineConnect(p) => machine::connect(ctx, p),
        MachineRemove(p) => machine::remove(ctx, p),
    }
}

pub fn ok<T: serde::Serialize>(value: T) -> Result<Value, ApiError> {
    serde_json::to_value(value).map_err(|e| ApiError::internal(e.to_string()))
}
