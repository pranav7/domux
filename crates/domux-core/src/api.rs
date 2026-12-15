//! The control API's wire types: errors, events, and (Task 8) requests, responses and methods.

use crate::facts::FactKey;
use crate::ids::{AgentId, ClientId, PaneId, ProjectId, TabId, WorkspaceId};
use crate::keymap::Action;
use crate::machine::LinkState;
use crate::model::{AgentKind, AgentSource, AgentState, Direction, Focus, RegionKind, SwapDir};
use crate::names::BIN_NAME;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::PathBuf;

/// Stable error codes. Fixed by roadmap section 5.4; never add one without updating it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    NotFound,
    Ambiguous,
    InvalidParams,
    /// The operation is not allowed, for example deleting `main`.
    Refused,
    /// The state changed underneath the caller.
    Conflict,
    /// A dependency such as `gh`, the network, or a not-yet-built feature is missing.
    Unavailable,
    /// A pane or workspace is occupied.
    Busy,
    Internal,
}

/// An API error. Messages follow design principle 9: name the state, the object, and the
/// next action, in one sentence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
#[error("{code:?}: {message}")]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl ApiError {
    fn new(code: ErrorCode, message: impl Into<String>) -> ApiError {
        ApiError {
            code,
            message: message.into(),
            data: None,
        }
    }
    pub fn not_found(m: impl Into<String>) -> ApiError {
        ApiError::new(ErrorCode::NotFound, m)
    }
    pub fn ambiguous(m: impl Into<String>, candidates: Vec<String>) -> ApiError {
        ApiError {
            code: ErrorCode::Ambiguous,
            message: m.into(),
            data: Some(Value::from(candidates)),
        }
    }
    /// A destructive operation asking for consent. `question` names the object and its
    /// consequence; `removes` and `keeps` are the lists a caller prints under it. The
    /// message is the whole thing in one sentence for a caller that only shows messages,
    /// and `data` is the same content structured for one that can lay it out.
    pub fn needs_confirmation(
        question: impl Into<String>,
        removes: Vec<String>,
        keeps: Vec<String>,
    ) -> ApiError {
        let question = question.into();
        ApiError {
            code: ErrorCode::Refused,
            message: format!("{question} Answer with --yes"),
            data: Some(
                serde_json::json!({ "confirmation": question, "removes": removes, "keeps": keeps }),
            ),
        }
    }
    pub fn invalid_params(m: impl Into<String>) -> ApiError {
        ApiError::new(ErrorCode::InvalidParams, m)
    }
    pub fn refused(m: impl Into<String>) -> ApiError {
        ApiError::new(ErrorCode::Refused, m)
    }
    pub fn conflict(m: impl Into<String>) -> ApiError {
        ApiError::new(ErrorCode::Conflict, m)
    }
    pub fn unavailable(m: impl Into<String>) -> ApiError {
        ApiError::new(ErrorCode::Unavailable, m)
    }
    pub fn busy(m: impl Into<String>) -> ApiError {
        ApiError::new(ErrorCode::Busy, m)
    }
    pub fn internal(m: impl Into<String>) -> ApiError {
        ApiError::new(ErrorCode::Internal, m)
    }
}

/// Everything the server tells subscribers. Serialized as `{"event": "<ns>.<past tense>", ...}`.
/// M1 adds the server, client, config, tab and pane events; M2 to M4 add theirs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "event")]
pub enum Event {
    #[serde(rename = "server.started")]
    ServerStarted { version: String, socket: PathBuf },
    #[serde(rename = "server.stopping")]
    ServerStopping,
    #[serde(rename = "client.attached")]
    ClientAttached { client: ClientId },
    #[serde(rename = "client.detached")]
    ClientDetached { client: ClientId },
    #[serde(rename = "config.reloaded")]
    ConfigReloaded { error: Option<String> },
    // The project, workspace, switcher, sidebar and list events of M2.
    #[serde(rename = "project.added")]
    ProjectAdded {
        project: ProjectId,
        name: String,
        root: PathBuf,
    },
    #[serde(rename = "project.removed")]
    ProjectRemoved { project: ProjectId, name: String },
    /// The name the project has now, which is its folder's name after a blank rename.
    #[serde(rename = "project.renamed")]
    ProjectRenamed { project: ProjectId, name: String },
    #[serde(rename = "workspace.created")]
    WorkspaceCreated {
        project: ProjectId,
        workspace: WorkspaceId,
        handle: String,
        path: PathBuf,
    },
    /// The workspace took on a worktree, so its new panes open at `path` (decision 0077).
    #[serde(rename = "workspace.took_worktree")]
    WorkspaceTookWorktree {
        workspace: WorkspaceId,
        path: PathBuf,
    },
    #[serde(rename = "workspace.deleted")]
    WorkspaceDeleted {
        project: ProjectId,
        workspace: WorkspaceId,
        handle: String,
        /// True when the workspace record went because its path was gone, not because
        /// someone deleted it.
        pruned: bool,
    },
    #[serde(rename = "workspace.renamed")]
    WorkspaceRenamed {
        workspace: WorkspaceId,
        name: Option<String>,
    },
    #[serde(rename = "workspace.switched")]
    WorkspaceSwitched {
        client: ClientId,
        workspace: WorkspaceId,
        tab: TabId,
    },
    #[serde(rename = "fact.updated")]
    FactUpdated { key: FactKey, present: bool },
    #[serde(rename = "sidebar.toggled")]
    SidebarToggled { client: ClientId, open: bool },
    #[serde(rename = "tab.created")]
    TabCreated { workspace: WorkspaceId, tab: TabId },
    #[serde(rename = "tab.renamed")]
    TabRenamed { tab: TabId, name: Option<String> },
    #[serde(rename = "tab.closed")]
    TabClosed { workspace: WorkspaceId, tab: TabId },
    #[serde(rename = "tab.selected")]
    TabSelected { client: ClientId, tab: TabId },
    #[serde(rename = "pane.spawned")]
    PaneSpawned {
        tab: TabId,
        pane: PaneId,
        cwd: PathBuf,
    },
    #[serde(rename = "pane.exited")]
    PaneExited { pane: PaneId, status: Option<i32> },
    #[serde(rename = "pane.closed")]
    PaneClosed { tab: TabId, pane: PaneId },
    #[serde(rename = "pane.focused")]
    PaneFocused { tab: TabId, pane: PaneId },
    #[serde(rename = "pane.resized")]
    PaneResized { pane: PaneId, cols: u16, rows: u16 },
    #[serde(rename = "pane.zoomed")]
    PaneZoomed { tab: TabId, pane: Option<PaneId> },
    /// `pane` and `with` traded places in `tab`'s layout. Two panes of one size that swap
    /// resize nothing, so this is the only event that says the layout changed.
    #[serde(rename = "pane.swapped")]
    PaneSwapped {
        tab: TabId,
        pane: PaneId,
        with: PaneId,
    },
    // The agent events of M3.
    #[serde(rename = "agent.created")]
    AgentCreated {
        agent: AgentId,
        kind: AgentKind,
        pane: Option<PaneId>,
        source: AgentSource,
    },
    #[serde(rename = "agent.state_changed")]
    AgentStateChanged {
        agent: AgentId,
        from: AgentState,
        to: AgentState,
    },
    #[serde(rename = "agent.recap_changed")]
    AgentRecapChanged {
        agent: AgentId,
        recap: Option<String>,
    },
    /// A session ended and its record went with it (decision record 0030). The pane it was
    /// on travels here because the record no longer holds one to look up.
    #[serde(rename = "agent.exited")]
    AgentExited {
        agent: AgentId,
        pane: Option<PaneId>,
    },
    #[serde(rename = "stay_awake.changed")]
    StayAwakeChanged { on: bool },
    #[serde(rename = "agent.unseen_changed")]
    AgentUnseenChanged { agent: AgentId, unseen: bool },
    // The machine events of decision 0069. `machine` is the host.
    #[serde(rename = "machine.added")]
    MachineAdded { machine: String },
    #[serde(rename = "machine.removed")]
    MachineRemoved { machine: String },
    /// A tree from the machine changed the copy. Sent once per tree, not once per object.
    #[serde(rename = "machine.updated")]
    MachineUpdated { machine: String },
    #[serde(rename = "machine.state")]
    MachineState { machine: String, state: LinkState },
}

/// Builds `Event::NAMES` and `Event::name` from one list, so a variant cannot exist
/// without a name to answer with. The match has no catch-all: a variant added to `Event`
/// above without a line added here fails to compile with "non-exhaustive patterns"
/// instead of quietly leaving `events.subscribe` unable to filter on it.
macro_rules! event_names {
    ( $( $pat:pat => $name:literal ),* $(,)? ) => {
        impl Event {
            /// The event names of this build, in declaration order. Used by
            /// `events.subscribe` filters and by the schema.
            pub const NAMES: &'static [&'static str] = &[ $( $name, )* ];

            pub fn name(&self) -> &'static str {
                match self {
                    $( $pat => $name, )*
                }
            }
        }
    };
}

event_names! {
    Event::ServerStarted { .. } => "server.started",
    Event::ServerStopping => "server.stopping",
    Event::ClientAttached { .. } => "client.attached",
    Event::ClientDetached { .. } => "client.detached",
    Event::ConfigReloaded { .. } => "config.reloaded",
    Event::ProjectAdded { .. } => "project.added",
    Event::ProjectRemoved { .. } => "project.removed",
    Event::ProjectRenamed { .. } => "project.renamed",
    Event::WorkspaceCreated { .. } => "workspace.created",
    Event::WorkspaceTookWorktree { .. } => "workspace.took_worktree",
    Event::WorkspaceDeleted { .. } => "workspace.deleted",
    Event::WorkspaceRenamed { .. } => "workspace.renamed",
    Event::WorkspaceSwitched { .. } => "workspace.switched",
    Event::FactUpdated { .. } => "fact.updated",
    Event::SidebarToggled { .. } => "sidebar.toggled",
    Event::TabCreated { .. } => "tab.created",
    Event::TabRenamed { .. } => "tab.renamed",
    Event::TabClosed { .. } => "tab.closed",
    Event::TabSelected { .. } => "tab.selected",
    Event::PaneSpawned { .. } => "pane.spawned",
    Event::PaneExited { .. } => "pane.exited",
    Event::PaneClosed { .. } => "pane.closed",
    Event::PaneFocused { .. } => "pane.focused",
    Event::PaneResized { .. } => "pane.resized",
    Event::PaneZoomed { .. } => "pane.zoomed",
    Event::PaneSwapped { .. } => "pane.swapped",
    Event::AgentCreated { .. } => "agent.created",
    Event::AgentStateChanged { .. } => "agent.state_changed",
    Event::AgentRecapChanged { .. } => "agent.recap_changed",
    Event::AgentExited { .. } => "agent.exited",
    Event::AgentUnseenChanged { .. } => "agent.unseen_changed",
    Event::StayAwakeChanged { .. } => "stay_awake.changed",
    Event::MachineAdded { .. } => "machine.added",
    Event::MachineRemoved { .. } => "machine.removed",
    Event::MachineUpdated { .. } => "machine.updated",
    Event::MachineState { .. } => "machine.state",
}

impl Event {
    /// True when `filter` (a list of names or `ns.*` globs) admits this event. An empty
    /// filter admits everything.
    pub fn matches(&self, filter: &[String]) -> bool {
        if filter.is_empty() {
            return true;
        }
        let name = self.name();
        filter.iter().any(|f| match f.strip_suffix(".*") {
            Some(ns) => name.starts_with(ns) && name[ns.len()..].starts_with('.'),
            None => f == name,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Request {
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Response {
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
}

impl Response {
    pub fn ok(id: Value, result: Value) -> Response {
        Response {
            id,
            result: Some(result),
            error: None,
        }
    }
    pub fn err(id: Value, error: ApiError) -> Response {
        Response {
            id,
            result: None,
            error: Some(error),
        }
    }
}

/// Every params struct: JSON in, positional args in.
pub trait Params: Sized + serde::de::DeserializeOwned + JsonSchema {
    /// Builds the params from an action's positional arguments. The default accepts none.
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        if args.is_empty() {
            serde_json::from_value(Value::Object(Default::default()))
                .map_err(|e| ApiError::invalid_params(e.to_string()))
        } else {
            Err(ApiError::invalid_params(format!(
                "this method takes no positional arguments, got {args:?}"
            )))
        }
    }
}

fn arg<T: std::str::FromStr>(args: &[String], i: usize, what: &str) -> Result<T, ApiError>
where
    T::Err: std::fmt::Display,
{
    let s = args
        .get(i)
        .ok_or_else(|| ApiError::invalid_params(format!("missing {what} (argument {})", i + 1)))?;
    s.parse::<T>()
        .map_err(|e| ApiError::invalid_params(format!("{what} {s:?}: {e}")))
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoParams {}
impl Params for NoParams {}

/// Confirms that a request completed without an API error.
///
/// `ok` never reports whether state changed. In particular, do not copy the return value from
/// `Model::resize_pane` into this field. That value only says an ancestor with the requested axis
/// owned the resize request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Ack {
    pub ok: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ClientParams {
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for ClientParams {}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SubscribeParams {
    #[serde(default)]
    pub filter: Vec<String>,
}
impl Params for SubscribeParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(SubscribeParams {
            filter: args.to_vec(),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TabListParams {
    #[serde(default)]
    pub workspace: Option<String>,
}
impl Params for TabListParams {}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TabCreateParams {
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub client: Option<ClientId>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// The tab's name, for a caller that already knows it. `None` leaves the tab with its
    /// number, which is what every key and every other caller wants.
    ///
    /// It exists because `tab.rename` resolves its target inside the calling client's
    /// workspace, so a caller with no view cannot name a tab it just made somewhere else,
    /// and because a name is not always an afterthought: in V1's session file a window and
    /// its name are one fact, and splitting them into two calls is V2's artefact rather
    /// than something the caller meant (found by Task 23).
    #[serde(default)]
    pub name: Option<String>,
}
impl Params for TabCreateParams {}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TabRenameParams {
    #[serde(default)]
    pub tab: Option<String>,
    /// `None` opens the prompt in the calling view; `Some("")` clears the name.
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for TabRenameParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(TabRenameParams {
            tab: None,
            name: if args.is_empty() {
                None
            } else {
                Some(args.join(" "))
            },
            client: None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TabTargetParams {
    #[serde(default)]
    pub tab: Option<String>,
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for TabTargetParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(TabTargetParams {
            tab: args.first().cloned(),
            client: None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TabSelectParams {
    pub tab: String,
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for TabSelectParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(TabSelectParams {
            tab: arg::<String>(args, 0, "tab")?,
            client: None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneTargetParams {
    #[serde(default)]
    pub pane: Option<String>,
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for PaneTargetParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(PaneTargetParams {
            pane: args.first().cloned(),
            client: None,
        })
    }
}

/// The pane a program claims the passthrough keys in, or gives them back from (decision
/// 0054). Required: a program claims for the pane it runs in, which `DOMUX_PANE` names. The
/// process that claims is the caller, read from the socket, so no param names one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneClaimParams {
    pub pane: String,
}
impl Params for PaneClaimParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(PaneClaimParams {
            pane: arg::<String>(args, 0, "pane")?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneSplitParams {
    #[serde(default)]
    pub pane: Option<String>,
    pub dir: Direction,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for PaneSplitParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(PaneSplitParams {
            pane: None,
            dir: arg(args, 0, "direction")?,
            cwd: None,
            client: None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneResizeParams {
    #[serde(default)]
    pub pane: Option<String>,
    pub dir: Direction,
    pub cells: u16,
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for PaneResizeParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(PaneResizeParams {
            pane: None,
            dir: arg(args, 0, "direction")?,
            cells: arg(args, 1, "cells")?,
            client: None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneSwapParams {
    #[serde(default)]
    pub pane: Option<String>,
    pub dir: SwapDir,
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for PaneSwapParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(PaneSwapParams {
            pane: None,
            dir: arg(args, 0, "direction")?,
            client: None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneSendTextParams {
    #[serde(default)]
    pub pane: Option<String>,
    pub text: String,
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for PaneSendTextParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(PaneSendTextParams {
            pane: None,
            text: args.join(" "),
            client: None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneSendKeyParams {
    #[serde(default)]
    pub pane: Option<String>,
    /// A key name as in domux.toml: `Enter`, `C-c`, `S-Left`.
    pub key: String,
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for PaneSendKeyParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(PaneSendKeyParams {
            pane: None,
            key: arg::<String>(args, 0, "key")?,
            client: None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneReadParams {
    #[serde(default)]
    pub pane: Option<String>,
    /// Lines from the bottom, scrollback included. Default: the visible rows.
    ///
    /// Screen rows, and the answer can hold fewer lines than that: a line the screen wrapped is
    /// returned as the one line it was written as, so a wrapped URL reads back as a URL rather
    /// than as two halves. The count bounds what is read, not what comes back.
    #[serde(default)]
    pub lines: Option<usize>,
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for PaneReadParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(PaneReadParams {
            pane: None,
            lines: args.first().map(|_| arg(args, 0, "lines")).transpose()?,
            client: None,
        })
    }
}

/// A move of the focus. With `pane` it is a program handing focus back from that pane, and
/// the move happens only while that pane has the keys (decision 0054). A key sends no pane.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FocusStepParams {
    #[serde(default)]
    pub pane: Option<String>,
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for FocusStepParams {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FocusRegionParams {
    pub region: RegionKind,
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for FocusRegionParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        let name = arg::<String>(args, 0, "region")?;
        let region = serde_json::from_value(Value::String(name.clone())).map_err(|_| {
            ApiError::invalid_params(format!(
                "region {name:?}: expected overlay, switcher, agents_overlay, sidebar_projects or sidebar_agents"
            ))
        })?;
        Ok(FocusRegionParams {
            region,
            client: None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ClientInfo {
    pub id: ClientId,
    pub cols: u16,
    pub rows: u16,
    pub workspace: crate::ids::WorkspaceId,
    pub tab: TabId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ServerInfo {
    pub version: String,
    pub protocol: u32,
    pub socket: PathBuf,
    pub state_dir: PathBuf,
    pub config_file: PathBuf,
    pub pid: u32,
    /// When this process started serving. An upgrade keeps the process, so this does not move.
    pub started_at: String,
    /// When the server was last upgraded in place (decision 0046), and absent until it has been.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgraded_at: Option<String>,
    /// The leader the running server is using, as a key name. The config file can disagree
    /// with it - it is read at start and on `config.reload`, so an edit not yet reloaded is
    /// not in force - and when the two disagree this is the one that answers keys.
    pub leader: String,
    pub config_error: Option<String>,
    /// Whether domux is holding this machine awake. Here rather than behind a method of its
    /// own: it is one more thing about the running server, and `stay-awake status` reads it
    /// without a call that changes anything.
    pub stay_awake: bool,
    /// When a person last typed into a pane, as RFC 3339 in UTC (`2026-12-08T09:14:03Z`), and
    /// `null` before the first input. A key, a paste or a mouse report a program asked for
    /// counts; a focus report and `pane.send_text` do not. An upgrade keeps it.
    pub last_input_at: Option<String>,
    pub clients: Vec<ClientInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ConfigReloadResult {
    pub error: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct TabInfo {
    pub id: TabId,
    /// 1-based position in the workspace.
    pub index: usize,
    pub name: Option<String>,
    /// Where the tab's focused pane is, as the server last read it. That is the directory
    /// the tab was opened at until its shell moves, and the shell's own directory after,
    /// because the server polls it from the pane rather than recording where it started.
    ///
    /// Without this field a tab's directory can only be read through `pane.list`, which
    /// resolves its target inside the calling client's workspace, so nothing could ask
    /// where a tab is unless it was already looking at it (found by Task 23).
    pub cwd: PathBuf,
    pub panes: Vec<PaneId>,
    pub focused: PaneId,
    pub zoomed: Option<PaneId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PaneInfo {
    pub id: PaneId,
    pub tab: TabId,
    pub cwd: PathBuf,
    pub command: Option<String>,
    pub title: Option<String>,
    pub pid: Option<u32>,
    pub focused: bool,
    pub zoomed: bool,
    pub copy_mode: bool,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ZoomResult {
    pub zoomed: Option<PaneId>,
}

/// The pane `pane.swap` traded places with, or `None` when there was none in that direction
/// and nothing moved.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SwapResult {
    pub with: Option<PaneId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PaneReadResult {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FocusResult {
    pub focus: Focus,
}

/// One entry per method: variant, wire name, params type, result type. The macro writes
/// `Method`, `NAMES`, `name`, `from_request`, `from_action` and `schema` from this one table
/// so they cannot drift.
macro_rules! methods {
    ($( $variant:ident = $name:literal : $params:ty => $result:ty ),* $(,)?) => {
        /// A parsed API method.
        ///
        /// This value does not retain the original action text. Callers that need to look up a
        /// configured key with `keymap::key_for` must keep the `Action` alongside this value.
        #[derive(Debug, Clone, PartialEq)]
        pub enum Method {
            $( $variant($params), )*
        }

        impl Method {
            pub const NAMES: &'static [&'static str] = &[ $( $name, )* ];

            pub fn name(&self) -> &'static str {
                match self { $( Method::$variant(_) => $name, )* }
            }

            pub fn from_request(name: &str, params: Value) -> Result<Method, ApiError> {
                let params = if params.is_null() { Value::Object(Default::default()) } else { params };
                match name {
                    $( $name => serde_json::from_value::<$params>(params).map(Method::$variant).map_err(|e| ApiError::invalid_params(format!("{}: {e}", $name))), )*
                    other => Err(ApiError::not_found(format!("method {other} does not exist; run {BIN_NAME} api schema for the list"))),
                }
            }

            pub fn from_action(action: &Action) -> Result<Method, ApiError> {
                match action.method.as_str() {
                    $( $name => <$params as Params>::from_args(&action.args).map(Method::$variant), )*
                    other => Err(ApiError::not_found(format!("action {other:?} is not a method; run {BIN_NAME} api schema for the list"))),
                }
            }
        }

        /// The schema that `api schema` prints: every method's params and result, and
        /// the event union.
        pub fn schema() -> Value {
            let mut methods = serde_json::Map::new();
            $(
                methods.insert($name.to_string(), serde_json::json!({
                    "params": schemars::schema_for!($params),
                    "result": schemars::schema_for!($result),
                }));
            )*
            serde_json::json!({
                "methods": methods,
                "events": schemars::schema_for!(Event),
                "request": schemars::schema_for!(Request),
                "response": schemars::schema_for!(Response),
            })
        }
    };
}

methods! {
    ServerInfo = "server.info": NoParams => ServerInfo,
    ServerStop = "server.stop": NoParams => Ack,
    ServerUpgrade = "server.upgrade": ServerUpgradeParams => Ack,
    EventsSubscribe = "events.subscribe": SubscribeParams => Ack,
    // Turns a control API connection into a link, which answers no JSON (decision 0069).
    LinkOpen = "link.open": NoParams => Ack,
    ConfigReload = "config.reload": NoParams => ConfigReloadResult,
    ClientDetach = "client.detach": ClientParams => Ack,
    Help = "help": ClientParams => Ack,
    TabList = "tab.list": TabListParams => Vec<TabInfo>,
    TabCreate = "tab.create": TabCreateParams => TabInfo,
    TabRename = "tab.rename": TabRenameParams => Ack,
    TabClearName = "tab.clear_name": TabTargetParams => Ack,
    TabClose = "tab.close": TabTargetParams => Ack,
    TabSelect = "tab.select": TabSelectParams => Ack,
    PaneList = "pane.list": TabTargetParams => Vec<PaneInfo>,
    PaneSplit = "pane.split": PaneSplitParams => PaneInfo,
    PaneClose = "pane.close": PaneTargetParams => Ack,
    PaneFocus = "pane.focus": PaneTargetParams => Ack,
    PaneZoom = "pane.zoom": PaneTargetParams => ZoomResult,
    PaneCopyMode = "pane.copy_mode": PaneTargetParams => Ack,
    PaneResize = "pane.resize": PaneResizeParams => Ack,
    PaneSwap = "pane.swap": PaneSwapParams => SwapResult,
    PaneSendText = "pane.send_text": PaneSendTextParams => Ack,
    PaneSendKey = "pane.send_key": PaneSendKeyParams => Ack,
    PaneRead = "pane.read": PaneReadParams => PaneReadResult,
    PaneClear = "pane.clear": PaneTargetParams => Ack,
    PaneClaimPassthrough = "pane.claim_passthrough": PaneClaimParams => Ack,
    PaneReleasePassthrough = "pane.release_passthrough": PaneClaimParams => Ack,
    FocusLeft = "focus.left": FocusStepParams => FocusResult,
    FocusRight = "focus.right": FocusStepParams => FocusResult,
    FocusUp = "focus.up": FocusStepParams => FocusResult,
    FocusDown = "focus.down": FocusStepParams => FocusResult,
    FocusLast = "focus.last": FocusStepParams => FocusResult,
    FocusRegion = "focus.region": FocusRegionParams => FocusResult,
    FocusPane = "focus.pane": ClientParams => FocusResult,
    ProjectList = "project.list": NoParams => Vec<ProjectInfo>,
    ProjectAdd = "project.add": ProjectAddParams => ProjectAdded,
    ProjectRemove = "project.remove": ProjectRemoveParams => Ack,
    ProjectRename = "project.rename": ProjectRenameParams => Ack,
    WorkspaceList = "workspace.list": WorkspaceListParams => Vec<WorkspaceInfo>,
    WorkspaceCreate = "workspace.create": WorkspaceCreateParams => WorkspaceCreated,
    WorkspaceDelete = "workspace.delete": WorkspaceDeleteParams => Ack,
    WorkspaceRename = "workspace.rename": WorkspaceRenameParams => Ack,
    WorkspaceClearName = "workspace.clear_name": WorkspaceTargetParams => Ack,
    WorkspaceWorktree = "workspace.worktree": WorkspaceWorktreeParams => WorkspaceInfo,
    WorkspaceFocus = "workspace.focus": WorkspaceFocusParams => WorkspaceInfo,
    SwitcherOpen = "switcher.open": ClientParams => Ack,
    SwitcherClose = "switcher.close": ClientParams => Ack,
    SidebarToggle = "sidebar.toggle": ClientParams => SidebarResult,
    SidebarShow = "sidebar.show": ClientParams => SidebarResult,
    SidebarHide = "sidebar.hide": ClientParams => SidebarResult,
    ListDown = "list.down": ClientParams => Ack,
    ListUp = "list.up": ClientParams => Ack,
    ListActivate = "list.activate": ClientParams => Ack,
    ListFilter = "list.filter": ClientParams => Ack,
    // M3. `agent` (singular) is the records namespace; `agents` (plural) opens the overlay.
    AgentList = "agent.list": AgentListParams => AgentListResult,
    AgentGet = "agent.get": AgentTargetParams => AgentInfo,
    AgentSelf = "agent.self": AgentSelfParams => AgentInfo,
    AgentReport = "agent.report": AgentReportParams => AgentReportResult,
    AgentRename = "agent.rename": AgentRenameParams => Ack,
    AgentFocus = "agent.focus": AgentTargetParams => FocusResult,
    AgentSend = "agent.send": AgentSendParams => Ack,
    AgentRead = "agent.read": AgentReadParams => Ack,
    AgentWait = "agent.wait": AgentWaitParams => Ack,
    AgentsOpen = "agents.open": ClientParams => Ack,
    AgentsClose = "agents.close": ClientParams => Ack,
    FocusNextRegion = "focus.next_region": ClientParams => FocusResult,
    // Stay awake (decision 0029). No parameters: it is one machine-wide hold, so there is no
    // target to name and no client to answer for.
    StayAwakeEnable = "stay_awake.enable": NoParams => StayAwakeResult,
    StayAwakeDisable = "stay_awake.disable": NoParams => StayAwakeResult,
    StayAwakeToggle = "stay_awake.toggle": NoParams => StayAwakeResult,
    // Machines (decision 0069): another machine's domux server, reached over ssh. No client:
    // a machine is the server's, as a project is.
    MachineAdd = "machine.add": MachineAddParams => MachineInfo,
    MachineList = "machine.list": NoParams => Vec<MachineInfo>,
    MachineConnect = "machine.connect": MachineTargetParams => MachineInfo,
    MachineRemove = "machine.remove": MachineTargetParams => Ack,
}

/// Replace the running server with `binary`, keeping every pane (decision 0046). A server that
/// hands over answers nothing: the connection closes when the process becomes the new server,
/// and `server.info` then answers with a new `upgraded_at`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ServerUpgradeParams {
    /// The binary to run as the server from here on. Absolute.
    pub binary: PathBuf,
    /// The handover format `binary` reads. A server that writes another refuses, having
    /// changed nothing.
    pub handoff: u32,
}
impl Params for ServerUpgradeParams {}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectAddParams {
    /// A full path, or `~` or `~/...`, which the server reads against its own home.
    pub path: String,
    #[serde(default)]
    pub client: Option<ClientId>,
    /// The host of the machine to register the folder on, and none for this machine
    /// (decision 0072). Never sent to the machine itself, which may be an older build.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
}
impl Params for ProjectAddParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(ProjectAddParams {
            path: arg::<String>(args, 0, "path")?,
            client: None,
            machine: None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectRemoveParams {
    /// A project id or name. Absent with `all`, and absent for a key in a Projects box,
    /// which acts on the project of the row under the cursor.
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub yes: bool,
    /// Let every project on this machine go at once, for starting over; a machine's projects
    /// stay until you remove the machine. Names no project, because the answer to "which one"
    /// is all of them.
    #[serde(default)]
    pub all: bool,
}
impl Params for ProjectRemoveParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(ProjectRemoveParams {
            // Optional, so `X = "project.remove"` in `[keys.list]` is a binding and not a
            // parse error: a key in a box names its target by where the cursor is.
            project: args.first().cloned(),
            yes: false,
            all: false,
        })
    }
}

/// `name: None` opens the name box in the calling view; a blank name gives the project back
/// its folder's name (decision 0072). `project: None` is the project of the row under the
/// cursor, which is what `N` in the Navigator means.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProjectRenameParams {
    /// A project id or name.
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub client: Option<ClientId>,
}
// No arguments opens the name box on the row under the cursor. The first argument names the
// project, and the rest, joined, is the name.
impl Params for ProjectRenameParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(ProjectRenameParams {
            project: args.first().cloned(),
            name: (args.len() > 1).then(|| args[1..].join(" ")),
            client: None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceListParams {
    #[serde(default)]
    pub project: Option<String>,
}
impl Params for WorkspaceListParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(WorkspaceListParams {
            project: args.first().cloned(),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceCreateParams {
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub client: Option<ClientId>,
}
impl Params for WorkspaceCreateParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(WorkspaceCreateParams {
            project: args.first().cloned(),
            client: None,
        })
    }
}

/// `workspace.worktree`: ties a workspace to a worktree of its project (decision 0077).
/// `None` is the caller's own workspace, found the way `workspace.rename` finds it. `path` is
/// full: the CLI makes a relative one full against the directory it runs in.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceWorktreeParams {
    #[serde(default)]
    pub workspace: Option<String>,
    pub path: String,
}
impl Params for WorkspaceWorktreeParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(WorkspaceWorktreeParams {
            workspace: None,
            path: arg::<String>(args, 0, "path")?,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
/// `None` is "the workspace under the cursor", which is what `D` in a Projects box means.
///
/// Optional because a key carries no argument. An absent target goes through
/// `Ctx::workspace_of_cursor`, which refuses a caller that has no cursor rather than removing
/// the workspace the shell happens to be standing in.
pub struct WorkspaceDeleteParams {
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub yes: bool,
}
impl Params for WorkspaceDeleteParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(WorkspaceDeleteParams {
            workspace: args.first().cloned(),
            yes: false,
        })
    }
}

/// `None` opens the name box in the calling view; `Some("")` clears the name. The same
/// rule as M1's `tab.rename` (M1 assumption 15).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceRenameParams {
    #[serde(default)]
    pub workspace: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub client: Option<ClientId>,
}
// `leader N` binds `workspace.rename` with no arguments, which must mean "open the name box
// here": no workspace, no name. Arguments become the name, joined, exactly as `tab.rename`
// does it.
impl Params for WorkspaceRenameParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(WorkspaceRenameParams {
            workspace: None,
            name: if args.is_empty() {
                None
            } else {
                Some(args.join(" "))
            },
            client: None,
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceTargetParams {
    #[serde(default)]
    pub workspace: Option<String>,
}
// One optional positional target: `leader n` passes none and means "this workspace".
impl Params for WorkspaceTargetParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(WorkspaceTargetParams {
            workspace: args.first().cloned(),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceFocusParams {
    pub workspace: String,
    #[serde(default)]
    pub client: Option<ClientId>,
}
// A required positional target, through M1's `arg` helper so a missing one reports which
// argument it was.
impl Params for WorkspaceFocusParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(WorkspaceFocusParams {
            workspace: arg::<String>(args, 0, "workspace")?,
            client: None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectInfo {
    pub id: ProjectId,
    pub name: String,
    pub root: PathBuf,
    pub kind: String,
    pub default_branch: Option<String>,
    pub workspaces: usize,
    /// The host of the machine the project is on, absent for a project on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
}

/// `adopted` lists the handles of the worktrees `project.add` found on disk, so the CLI's
/// `open` subcommand can say `added audrey-app with workspace-1, workspace-2`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ProjectAdded {
    pub project: ProjectId,
    pub workspace: WorkspaceId,
    pub name: String,
    pub root: PathBuf,
    pub kind: String,
    pub adopted: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceInfo {
    pub id: WorkspaceId,
    pub project: ProjectId,
    pub handle: String,
    pub name: Option<String>,
    pub path: PathBuf,
    pub branch: Option<String>,
    pub pr: Option<String>,
    pub pr_state: Option<String>,
    pub tabs: usize,
}

/// What `workspace.create` answers with: the empty workspace it made in the project's own
/// directory, and its one tab (decision 0077).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WorkspaceCreated {
    pub id: WorkspaceId,
    pub project: ProjectId,
    pub handle: String,
    pub path: PathBuf,
    pub tabs: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SidebarResult {
    pub open: bool,
    pub visible: bool,
}

/// `agent.list`. `workspace` narrows to one workspace by id, handle, name or branch.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentListParams {
    #[serde(default)]
    pub workspace: Option<String>,
    /// Only agents in this state. Omit for all.
    #[serde(default)]
    pub state: Option<AgentState>,
}
impl Params for AgentListParams {}

/// Every method that acts on one record. `agent` accepts an agent id, a workspace, or
/// `workspace/tab` (`Model::resolve_agent_target`). Omitted means the agent in the calling
/// pane, when the caller is in one.
///
/// Every record is a running session, so the workspace forms answer any of them and every
/// method takes the same set (decision record 0030).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentTargetParams {
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub pane: Option<PaneId>,
    #[serde(default)]
    pub client: Option<ClientId>,
}
// One optional positional target, as M2's `WorkspaceTargetParams` takes one: a key bound to
// `agent.focus a_5e21` names the record it means. A key bound with no argument names none:
// `pane` is set to `None` here, and only a caller that fills it over the wire takes the pane
// route, so `api::agent::resolve` falls through to the cursor row of the calling client's
// box, which is the row the reader is looking at.
impl Params for AgentTargetParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(AgentTargetParams {
            agent: args.first().cloned(),
            pane: None,
            client: None,
        })
    }
}

/// `agent.self`: the record for the pane the caller runs in. The CLI fills `pane` from
/// `DOMUX_PANE` (architecture spec 3.1).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentSelfParams {
    #[serde(default)]
    pub pane: Option<PaneId>,
}
impl Params for AgentSelfParams {}

/// `agent.rename`: names the session in the pane the caller runs in, when it has no name
/// (decision 0078). The CLI fills `pane` from `DOMUX_PANE`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentRenameParams {
    #[serde(default)]
    pub pane: Option<PaneId>,
    pub name: String,
}
impl Params for AgentRenameParams {}

/// `agent.report`: one hook payload, exactly as the agent wrote it, plus which adapter reads
/// it. `pane` comes from `DOMUX_PANE`; a payload from outside a domux pane has none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentReportParams {
    #[serde(default)]
    pub pane: Option<PaneId>,
    /// Read through `AgentKind`'s own parser, so a kind nobody adapts is refused in the
    /// words the rest of domux refuses it in rather than in serde's.
    #[serde(deserialize_with = "agent_kind")]
    pub kind: AgentKind,
    pub payload: Value,
}
impl Params for AgentReportParams {}

/// `AgentKind` from a JSON string, through `FromStr`. `#[serde(rename_all = "snake_case")]`
/// on the enum already reads the same three words; what this adds is the message for a
/// fourth, which names the kinds domux has adapters for instead of listing serde variants.
fn agent_kind<'de, D>(deserializer: D) -> Result<AgentKind, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let name = String::deserialize(deserializer)?;
    name.parse().map_err(serde::de::Error::custom)
}

/// `agent.send`, `agent.read` and `agent.wait` are M4. The params are declared now so the
/// schema and the CLI shape do not change when M4 fills them in.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentSendParams {
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub text: String,
}
impl Params for AgentSendParams {}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentReadParams {
    #[serde(default)]
    pub agent: Option<String>,
}
impl Params for AgentReadParams {}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentWaitParams {
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}
impl Params for AgentWaitParams {}

/// One agent row's worth of facts, for the peek subcommand, `agent.get` and any Layer A
/// subscriber. `place` is `project › workspace › tab`, the domain model's word.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentInfo {
    pub id: AgentId,
    pub kind: AgentKind,
    pub name: Option<String>,
    pub session_id: Option<String>,
    pub state: AgentState,
    pub unseen: bool,
    pub recap: Option<String>,
    pub reason: Option<String>,
    pub cwd: PathBuf,
    pub pane: Option<PaneId>,
    pub workspace: WorkspaceId,
    /// The workspace's name, or its handle while it has none.
    #[serde(default)]
    pub workspace_name: String,
    /// The worktree the workspace works in, absent while it works in its project's own
    /// directory (decision 0077).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<PathBuf>,
    pub project: Option<ProjectId>,
    pub tab: Option<TabId>,
    pub place: String,
    pub started_at: String,
    pub last_activity_at: String,
    /// The host of the machine the record is a copy of, absent for a record of this machine
    /// (decision 0069).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentListResult {
    /// In the interface's sort order (interface spec 6.7), so the CLI and the box agree.
    pub agents: Vec<AgentInfo>,
    /// Agents with a dot across every project: the number the top bar shows.
    pub red_dots: usize,
}

/// `agent.report`. `context` is the raw SessionStart block the CLI writes in the hook client's
/// output format; it is `None` for every other event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AgentReportResult {
    pub agent: Option<AgentId>,
    pub state: Option<AgentState>,
    pub context: Option<String>,
    /// The name the hook hands the agent as its session title (decision 0078).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_title: Option<String>,
}

/// What stay awake did: whether the machine is now being held awake, and anything the reader
/// should know that did not stop it. An unsupported platform answers `on: false` with a note
/// rather than an error, so a startup script that turns it on runs everywhere.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct StayAwakeResult {
    pub on: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Records a host as a machine and connects to it in the foreground. The answer comes once
/// the link is live, or with the reason it could not be reached.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MachineAddParams {
    /// The ssh host, as you give it to ssh.
    pub host: String,
    /// The command ssh runs on the machine before `link`. Absent means `domux`.
    #[serde(default)]
    pub command: Option<String>,
}
impl Params for MachineAddParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(MachineAddParams {
            host: arg(args, 0, "host")?,
            command: args.get(1).cloned(),
        })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MachineTargetParams {
    /// The ssh host the machine was added with.
    pub host: String,
}
impl Params for MachineTargetParams {
    fn from_args(args: &[String]) -> Result<Self, ApiError> {
        Ok(MachineTargetParams {
            host: arg(args, 0, "host")?,
        })
    }
}

/// One machine as `machine.list` reports it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct MachineInfo {
    pub host: String,
    /// The command ssh runs on the machine before `link`.
    pub command: String,
    pub state: LinkState,
    /// The last line ssh printed, or the reason the link ended, when there is one.
    pub last_line: Option<String>,
    /// How many of the machine's projects the copy holds.
    pub projects: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPECTED_METHOD_NAMES: &[&str] = &[
        "server.info",
        "server.stop",
        "server.upgrade",
        "events.subscribe",
        "link.open",
        "config.reload",
        "client.detach",
        "help",
        "tab.list",
        "tab.create",
        "tab.rename",
        "tab.clear_name",
        "tab.close",
        "tab.select",
        "pane.list",
        "pane.split",
        "pane.close",
        "pane.focus",
        "pane.zoom",
        "pane.copy_mode",
        "pane.resize",
        "pane.swap",
        "pane.send_text",
        "pane.send_key",
        "pane.read",
        "pane.clear",
        "pane.claim_passthrough",
        "pane.release_passthrough",
        "focus.left",
        "focus.right",
        "focus.up",
        "focus.down",
        "focus.last",
        "focus.region",
        "focus.pane",
        "project.list",
        "project.add",
        "project.remove",
        "project.rename",
        "workspace.list",
        "workspace.create",
        "workspace.delete",
        "workspace.rename",
        "workspace.clear_name",
        "workspace.worktree",
        "workspace.focus",
        "switcher.open",
        "switcher.close",
        "sidebar.toggle",
        "sidebar.show",
        "sidebar.hide",
        "list.down",
        "list.up",
        "list.activate",
        "list.filter",
        "agent.list",
        "agent.get",
        "agent.self",
        "agent.report",
        "agent.rename",
        "agent.focus",
        "agent.send",
        "agent.read",
        "agent.wait",
        "agents.open",
        "agents.close",
        "focus.next_region",
        "stay_awake.enable",
        "stay_awake.disable",
        "stay_awake.toggle",
        "machine.add",
        "machine.list",
        "machine.connect",
        "machine.remove",
    ];

    #[test]
    fn stay_awake_is_three_methods_a_key_can_reach_with_no_arguments() {
        for name in [
            "stay_awake.enable",
            "stay_awake.disable",
            "stay_awake.toggle",
        ] {
            let m = Method::from_request(name, Value::Null).unwrap();
            assert_eq!(m.name(), name);
            let action = crate::keymap::Action::parse(name).unwrap();
            assert_eq!(Method::from_action(&action).unwrap().name(), name);
        }
    }

    #[test]
    fn the_stay_awake_event_says_whether_the_machine_is_now_held_awake() {
        let e = Event::StayAwakeChanged { on: true };
        assert_eq!(e.name(), "stay_awake.changed");
        let json = serde_json::to_value(&e).unwrap();
        assert_eq!(json["event"], "stay_awake.changed");
        assert_eq!(json["on"], true);
    }

    #[test]
    fn a_stay_awake_result_that_could_not_take_the_hold_carries_the_reason() {
        let r = StayAwakeResult {
            on: false,
            note: Some("stay awake works on macOS and Linux, and this machine runs freebsd".into()),
        };
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["on"], false);
        assert!(json["note"].as_str().unwrap().contains("freebsd"));
        let held = StayAwakeResult {
            on: true,
            note: None,
        };
        assert!(serde_json::to_value(&held).unwrap()["note"].is_null());
    }

    #[test]
    fn events_serialize_with_dotted_names() {
        let e = Event::TabCreated {
            workspace: WorkspaceId("w_c3a1".into()),
            tab: TabId("t_41b2".into()),
        };
        let json = serde_json::to_value(&e).unwrap();
        assert_eq!(json["event"], "tab.created");
        assert_eq!(json["tab"], "t_41b2");
        assert_eq!(e.name(), "tab.created");
        let unit = Event::ServerStopping;
        assert_eq!(
            serde_json::to_string(&unit).unwrap(),
            r#"{"event":"server.stopping"}"#
        );
    }

    #[test]
    fn every_event_name_matches_its_namespace_dot_past_tense_shape() {
        for name in Event::NAMES {
            let (ns, verb) = name.split_once('.').expect("dotted");
            assert!(!ns.is_empty() && !verb.is_empty(), "{name}");
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_lowercase() || c == '.' || c == '_'),
                "{name}"
            );
        }
    }

    #[test]
    fn api_error_serializes_code_as_snake_case() {
        let e = ApiError::not_found("tab t_0000 does not exist; run domux api tab.list");
        let json = serde_json::to_value(&e).unwrap();
        assert_eq!(json["code"], "not_found");
        assert_eq!(
            json["message"],
            "tab t_0000 does not exist; run domux api tab.list"
        );
        assert!(json.get("data").is_none() || json["data"].is_null());
    }

    #[test]
    fn every_default_keymap_action_resolves_to_a_method() {
        let km = crate::keymap::Keymap::defaults();
        for b in km
            .bindings
            .iter()
            .chain(km.global.iter())
            .chain(km.list.iter())
        {
            Method::from_action(&b.action)
                .unwrap_or_else(|e| panic!("{} -> {}: {e}", b.key, b.action));
        }
    }

    #[test]
    fn requests_parse_by_name_and_params_object() {
        let m = Method::from_request("pane.split", serde_json::json!({"dir": "right"})).unwrap();
        assert_eq!(m.name(), "pane.split");
        match m {
            Method::PaneSplit(p) => assert_eq!(p.dir, crate::model::Direction::Right),
            other => panic!("{other:?}"),
        }
        let m = Method::from_request("server.info", Value::Null).unwrap();
        assert!(matches!(m, Method::ServerInfo(_)));
        let err = Method::from_request("pane.explode", Value::Null).unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
        assert_eq!(
            err.message,
            "method pane.explode does not exist; run domux api schema for the list"
        );
        let err =
            Method::from_request("pane.split", serde_json::json!({"dir": "sideways"})).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams);
    }

    #[test]
    fn requests_reject_unknown_params_fields_for_every_method() {
        let cases = [
            ("server.info", serde_json::json!({})),
            ("server.stop", serde_json::json!({})),
            (
                "server.upgrade",
                serde_json::json!({"binary": "/bin/domux", "handoff": 1}),
            ),
            ("events.subscribe", serde_json::json!({})),
            ("link.open", serde_json::json!({})),
            ("config.reload", serde_json::json!({})),
            ("client.detach", serde_json::json!({})),
            ("help", serde_json::json!({})),
            ("tab.list", serde_json::json!({})),
            ("tab.create", serde_json::json!({})),
            ("tab.rename", serde_json::json!({})),
            ("tab.clear_name", serde_json::json!({})),
            ("tab.close", serde_json::json!({})),
            ("tab.select", serde_json::json!({"tab": "1"})),
            ("pane.list", serde_json::json!({})),
            ("pane.split", serde_json::json!({"dir": "right"})),
            ("pane.close", serde_json::json!({})),
            ("pane.focus", serde_json::json!({})),
            ("pane.zoom", serde_json::json!({})),
            ("pane.copy_mode", serde_json::json!({})),
            (
                "pane.resize",
                serde_json::json!({"dir": "left", "cells": 2}),
            ),
            ("pane.swap", serde_json::json!({"dir": "next"})),
            ("pane.send_text", serde_json::json!({"text": "hello"})),
            ("pane.send_key", serde_json::json!({"key": "Enter"})),
            ("pane.read", serde_json::json!({})),
            ("pane.clear", serde_json::json!({})),
            (
                "pane.claim_passthrough",
                serde_json::json!({"pane": "p_1234"}),
            ),
            (
                "pane.release_passthrough",
                serde_json::json!({"pane": "p_1234"}),
            ),
            ("focus.left", serde_json::json!({})),
            ("focus.right", serde_json::json!({})),
            ("focus.up", serde_json::json!({})),
            ("focus.down", serde_json::json!({})),
            ("focus.last", serde_json::json!({})),
            ("focus.region", serde_json::json!({"region": "overlay"})),
            ("focus.pane", serde_json::json!({})),
            ("project.list", serde_json::json!({})),
            ("project.add", serde_json::json!({"path": "/x"})),
            ("project.remove", serde_json::json!({"project": "p"})),
            (
                "project.rename",
                serde_json::json!({"project": "p", "name": "x"}),
            ),
            ("workspace.list", serde_json::json!({})),
            ("workspace.create", serde_json::json!({"project": "p"})),
            ("workspace.delete", serde_json::json!({"workspace": "w"})),
            (
                "workspace.rename",
                serde_json::json!({"workspace": "w", "name": "x"}),
            ),
            (
                "workspace.clear_name",
                serde_json::json!({"workspace": "w"}),
            ),
            (
                "workspace.worktree",
                serde_json::json!({"workspace": "w", "path": "/x"}),
            ),
            ("workspace.focus", serde_json::json!({"workspace": "w"})),
            ("switcher.open", serde_json::json!({})),
            ("switcher.close", serde_json::json!({})),
            ("sidebar.toggle", serde_json::json!({})),
            ("sidebar.show", serde_json::json!({})),
            ("sidebar.hide", serde_json::json!({})),
            ("list.down", serde_json::json!({})),
            ("list.up", serde_json::json!({})),
            ("list.activate", serde_json::json!({})),
            ("list.filter", serde_json::json!({})),
            ("agent.list", serde_json::json!({})),
            ("agent.get", serde_json::json!({})),
            ("agent.self", serde_json::json!({})),
            (
                "agent.report",
                serde_json::json!({"kind": "claude", "payload": {}}),
            ),
            ("agent.rename", serde_json::json!({"name": "auth"})),
            ("agent.focus", serde_json::json!({})),
            ("agent.send", serde_json::json!({"text": "hello"})),
            ("agent.read", serde_json::json!({})),
            ("agent.wait", serde_json::json!({})),
            ("agents.open", serde_json::json!({})),
            ("agents.close", serde_json::json!({})),
            ("focus.next_region", serde_json::json!({})),
            ("stay_awake.enable", serde_json::json!({})),
            ("stay_awake.disable", serde_json::json!({})),
            ("stay_awake.toggle", serde_json::json!({})),
            ("machine.add", serde_json::json!({"host": "devbox"})),
            ("machine.list", serde_json::json!({})),
            ("machine.connect", serde_json::json!({"host": "devbox"})),
            ("machine.remove", serde_json::json!({"host": "devbox"})),
        ];
        assert_eq!(cases.len(), EXPECTED_METHOD_NAMES.len());
        for (name, mut params) in cases {
            params
                .as_object_mut()
                .unwrap()
                .insert("unexpected".into(), Value::from(true));
            let err = Method::from_request(name, params).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidParams, "{name}");
            assert!(err.message.contains("unknown field"), "{name}: {err}");
        }
    }

    /// The requests the Neovim plugin sends, as its own suite records them. Each one has to
    /// parse here, so the fake server in tests/nvim/run.lua cannot accept a request the real
    /// one refuses (decision 0054).
    #[test]
    fn every_request_the_neovim_plugin_sends_parses() {
        let lines = include_str!("../../../tests/nvim/requests.jsonl");
        let mut parsed = 0;
        for line in lines.lines().filter(|l| !l.trim().is_empty()) {
            let request: Request =
                serde_json::from_str(line).unwrap_or_else(|e| panic!("{line}: {e}"));
            Method::from_request(&request.method, request.params)
                .unwrap_or_else(|e| panic!("{line}: {}", e.message));
            parsed += 1;
        }
        assert_eq!(parsed, 8, "one line per request the plugin sends");
    }

    #[test]
    fn a_focus_move_takes_the_pane_a_program_hands_focus_back_from() {
        match Method::from_request("focus.left", serde_json::json!({"pane": "p_1234"})).unwrap() {
            Method::FocusLeft(p) => assert_eq!(p.pane.as_deref(), Some("p_1234")),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            Method::from_request("focus.last", Value::Null).unwrap(),
            Method::FocusLast(FocusStepParams::default()),
            "a key sends no pane"
        );
    }

    #[test]
    fn a_claim_names_its_pane_as_a_param_or_as_an_argument() {
        let err =
            Method::from_request("pane.claim_passthrough", serde_json::json!({})).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams, "the pane is required");
        let action = crate::keymap::Action::parse("pane.release_passthrough p_1234").unwrap();
        match Method::from_action(&action).unwrap() {
            Method::PaneReleasePassthrough(p) => assert_eq!(p.pane, "p_1234"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_confirmation_refusal_carries_the_same_content_in_the_message_and_the_data() {
        let e = ApiError::needs_confirmation(
            "Delete workspace-1? Removes the worktree and the local branch and closes 2 tabs.",
            vec![
                "the worktree at .domux/worktrees/workspace-1".into(),
                "the local branch workspace-1".into(),
            ],
            vec!["the remote branch and any pull request".into()],
        );
        assert_eq!(e.code, ErrorCode::Refused);
        assert!(e.message.ends_with(" Answer with --yes"), "{}", e.message);
        let data = e.data.unwrap();
        assert_eq!(
            data["confirmation"],
            "Delete workspace-1? Removes the worktree and the local branch and closes 2 tabs."
        );
        assert_eq!(data["removes"][1], "the local branch workspace-1");
        assert_eq!(data["keeps"][0], "the remote branch and any pull request");
    }

    #[test]
    fn every_m2_method_parses_from_its_name_and_answers_to_it() {
        // One params object per method, because the params structs deny unknown fields: a
        // single blob of every key would be rejected by the methods that take none.
        let cases = [
            ("project.list", serde_json::json!({})),
            ("project.add", serde_json::json!({"path": "/x"})),
            ("project.remove", serde_json::json!({"project": "p"})),
            (
                "project.rename",
                serde_json::json!({"project": "p", "name": "x"}),
            ),
            ("workspace.list", serde_json::json!({})),
            ("workspace.create", serde_json::json!({"project": "p"})),
            ("workspace.delete", serde_json::json!({"workspace": "w"})),
            (
                "workspace.rename",
                serde_json::json!({"workspace": "w", "name": "x"}),
            ),
            (
                "workspace.clear_name",
                serde_json::json!({"workspace": "w"}),
            ),
            (
                "workspace.worktree",
                serde_json::json!({"workspace": "w", "path": "/x"}),
            ),
            ("workspace.focus", serde_json::json!({"workspace": "w"})),
            ("switcher.open", serde_json::json!({})),
            ("switcher.close", serde_json::json!({})),
            ("sidebar.toggle", serde_json::json!({})),
            ("sidebar.show", serde_json::json!({})),
            ("sidebar.hide", serde_json::json!({})),
            ("list.down", serde_json::json!({})),
            ("list.up", serde_json::json!({})),
            ("list.activate", serde_json::json!({})),
            ("list.filter", serde_json::json!({})),
        ];
        for (name, params) in cases {
            assert!(
                Method::NAMES.contains(&name),
                "{name} is missing from Method::NAMES"
            );
            let m = Method::from_request(name, params).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_eq!(m.name(), name);
        }
    }

    #[test]
    fn every_m2_method_also_parses_from_a_keybinding_action() {
        // `from_action` goes through `Params::from_args`, which every params type in the table
        // has to implement for the macro to compile at all. This pins the arguments each one
        // takes from a key.
        let cases: [(&str, &[&str]); 23] = [
            ("project.list", &[]),
            ("project.add", &["/x"]),
            ("project.remove", &["audrey-app"]),
            // `X` in the Projects box: the project is the row under the cursor, so the
            // binding names none.
            ("project.remove", &[]),
            // `N` in the Navigator: the project is the row under the cursor, and the name
            // box asks for the name.
            ("project.rename", &[]),
            ("project.rename", &["audrey-app", "web", "app"]),
            ("workspace.list", &[]),
            ("workspace.create", &["audrey-app"]),
            ("workspace.worktree", &["/x/.claude/worktrees/auth"]),
            ("workspace.delete", &["workspace-1"]),
            // `D` in a Projects box, the way `X` names no project: the workspace is the row
            // under the cursor (MUX-50).
            ("workspace.delete", &[]),
            ("workspace.rename", &[]),
            ("workspace.clear_name", &[]),
            ("workspace.focus", &["workspace-1"]),
            ("switcher.open", &[]),
            ("switcher.close", &[]),
            ("sidebar.toggle", &[]),
            ("sidebar.show", &[]),
            ("sidebar.hide", &[]),
            ("list.down", &[]),
            ("list.up", &[]),
            ("list.activate", &[]),
            ("list.filter", &[]),
        ];
        for (name, args) in cases {
            let action = Action {
                method: name.to_string(),
                args: args.iter().map(|a| a.to_string()).collect(),
            };
            let m = Method::from_action(&action).unwrap_or_else(|e| panic!("{name}: {e:?}"));
            assert_eq!(m.name(), name);
        }
        // The two that need an argument say which one is missing rather than inventing a
        // target. `project.remove` is not among them: it has a target a key can see, the row
        // the cursor is on, and `api::project::remove` refuses when the keys are in no box.
        // `workspace.delete` joined it in MUX-50, for the same reason and with the same
        // refusal, `Ctx::workspace_of_cursor`.
        for name in ["workspace.focus", "project.add"] {
            let action = Action {
                method: name.to_string(),
                args: Vec::new(),
            };
            assert_eq!(
                Method::from_action(&action).unwrap_err().code,
                ErrorCode::InvalidParams,
                "{name}"
            );
        }
    }

    #[test]
    fn workspace_rename_takes_an_optional_name_the_way_tab_rename_does() {
        let open = Method::from_request("workspace.rename", serde_json::json!({})).unwrap();
        assert!(
            matches!(&open, Method::WorkspaceRename(p) if p.name.is_none()),
            "no name opens the name box"
        );
        let clear =
            Method::from_request("workspace.rename", serde_json::json!({"name": ""})).unwrap();
        assert!(
            matches!(&clear, Method::WorkspaceRename(p) if p.name.as_deref() == Some("")),
            "an empty name clears"
        );
    }

    #[test]
    fn project_rename_from_a_key_names_the_project_first_and_the_rest_is_the_name() {
        let action = |method: &str, args: &[&str]| Action {
            method: method.to_string(),
            args: args.iter().map(|a| a.to_string()).collect(),
        };
        let open = Method::from_action(&action("project.rename", &[])).unwrap();
        assert!(
            matches!(&open, Method::ProjectRename(p) if p.project.is_none() && p.name.is_none()),
            "no arguments opens the name box on the row under the cursor"
        );
        let named =
            Method::from_action(&action("project.rename", &["audrey-app", "web", "app"])).unwrap();
        assert!(
            matches!(&named, Method::ProjectRename(p)
                if p.project.as_deref() == Some("audrey-app") && p.name.as_deref() == Some("web app")),
            "{named:?}"
        );
    }

    #[test]
    fn destructive_methods_default_to_keeping_data() {
        let del = Method::from_request(
            "workspace.delete",
            serde_json::json!({"workspace": "workspace-1"}),
        )
        .unwrap();
        assert!(
            matches!(&del, Method::WorkspaceDelete(p) if !p.yes),
            "delete confirms unless told not to"
        );
        let rm = Method::from_request(
            "project.remove",
            serde_json::json!({"project": "audrey-app"}),
        )
        .unwrap();
        assert!(matches!(&rm, Method::ProjectRemove(p) if !p.yes));
    }

    #[test]
    fn every_m2_event_has_a_name_and_serializes_with_it() {
        let events = vec![
            Event::ProjectAdded {
                project: ProjectId("pr_1".into()),
                name: "x".into(),
                root: PathBuf::from("/x"),
            },
            Event::ProjectRemoved {
                project: ProjectId("pr_1".into()),
                name: "x".into(),
            },
            Event::ProjectRenamed {
                project: ProjectId("pr_1".into()),
                name: "y".into(),
            },
            Event::WorkspaceCreated {
                project: ProjectId("pr_1".into()),
                workspace: WorkspaceId("w_1".into()),
                handle: "workspace-1".into(),
                path: PathBuf::from("/x"),
            },
            Event::WorkspaceTookWorktree {
                workspace: WorkspaceId("w_1".into()),
                path: PathBuf::from("/x/.claude/worktrees/auth"),
            },
            Event::WorkspaceDeleted {
                project: ProjectId("pr_1".into()),
                workspace: WorkspaceId("w_1".into()),
                handle: "workspace-1".into(),
                pruned: false,
            },
            Event::WorkspaceRenamed {
                workspace: WorkspaceId("w_1".into()),
                name: Some("auth cleanup".into()),
            },
            Event::WorkspaceSwitched {
                client: ClientId("c_1".into()),
                workspace: WorkspaceId("w_1".into()),
                tab: TabId("t_1".into()),
            },
            Event::FactUpdated {
                key: FactKey::workspace(&WorkspaceId("w_1".into()), crate::facts::FACT_PR),
                present: true,
            },
            Event::SidebarToggled {
                client: ClientId("c_1".into()),
                open: true,
            },
        ];
        for e in &events {
            assert!(
                Event::NAMES.contains(&e.name()),
                "{} is missing from Event::NAMES",
                e.name()
            );
            let value = serde_json::to_value(e).unwrap();
            assert_eq!(value["event"], e.name());
        }
        assert_eq!(
            serde_json::to_value(&events[8]).unwrap()["key"],
            "w_1/pr",
            "a fact key is a string on the wire"
        );
    }

    /// The compile-time guard `event_names!` gives: this is the runtime half, pinning that
    /// every M1 and M2 variant actually round-trips through `NAMES`, not just that the
    /// macro's match is exhaustive. Kept as one list so a new variant that is missing from
    /// here (as opposed to missing from `event_names!`, which fails to compile) is still
    /// caught: this test is the fallback for whichever half of the guard a change slips past.
    #[test]
    fn every_known_event_variant_is_reachable_through_names() {
        let samples = vec![
            Event::ServerStarted {
                version: "0".into(),
                socket: PathBuf::from("/s"),
            },
            Event::ServerStopping,
            Event::ClientAttached {
                client: ClientId("c_1".into()),
            },
            Event::ClientDetached {
                client: ClientId("c_1".into()),
            },
            Event::ConfigReloaded { error: None },
            Event::ProjectAdded {
                project: ProjectId("pr_1".into()),
                name: "x".into(),
                root: PathBuf::from("/x"),
            },
            Event::ProjectRemoved {
                project: ProjectId("pr_1".into()),
                name: "x".into(),
            },
            Event::ProjectRenamed {
                project: ProjectId("pr_1".into()),
                name: "y".into(),
            },
            Event::WorkspaceCreated {
                project: ProjectId("pr_1".into()),
                workspace: WorkspaceId("w_1".into()),
                handle: "workspace-1".into(),
                path: PathBuf::from("/x"),
            },
            Event::WorkspaceTookWorktree {
                workspace: WorkspaceId("w_1".into()),
                path: PathBuf::from("/x/.claude/worktrees/auth"),
            },
            Event::WorkspaceDeleted {
                project: ProjectId("pr_1".into()),
                workspace: WorkspaceId("w_1".into()),
                handle: "workspace-1".into(),
                pruned: false,
            },
            Event::WorkspaceRenamed {
                workspace: WorkspaceId("w_1".into()),
                name: None,
            },
            Event::WorkspaceSwitched {
                client: ClientId("c_1".into()),
                workspace: WorkspaceId("w_1".into()),
                tab: TabId("t_1".into()),
            },
            Event::FactUpdated {
                key: FactKey::workspace(&WorkspaceId("w_1".into()), crate::facts::FACT_PR),
                present: true,
            },
            Event::SidebarToggled {
                client: ClientId("c_1".into()),
                open: true,
            },
            Event::TabCreated {
                workspace: WorkspaceId("w_1".into()),
                tab: TabId("t_1".into()),
            },
            Event::TabRenamed {
                tab: TabId("t_1".into()),
                name: None,
            },
            Event::TabClosed {
                workspace: WorkspaceId("w_1".into()),
                tab: TabId("t_1".into()),
            },
            Event::TabSelected {
                client: ClientId("c_1".into()),
                tab: TabId("t_1".into()),
            },
            Event::PaneSpawned {
                tab: TabId("t_1".into()),
                pane: PaneId("p_1234".into()),
                cwd: PathBuf::from("/x"),
            },
            Event::PaneExited {
                pane: PaneId("p_1234".into()),
                status: None,
            },
            Event::PaneClosed {
                tab: TabId("t_1".into()),
                pane: PaneId("p_1234".into()),
            },
            Event::PaneFocused {
                tab: TabId("t_1".into()),
                pane: PaneId("p_1234".into()),
            },
            Event::PaneResized {
                pane: PaneId("p_1234".into()),
                cols: 80,
                rows: 24,
            },
            Event::PaneZoomed {
                tab: TabId("t_1".into()),
                pane: None,
            },
            Event::PaneSwapped {
                tab: TabId("t_1".into()),
                pane: PaneId("p_1234".into()),
                with: PaneId("p_5678".into()),
            },
            Event::AgentCreated {
                agent: AgentId("a_5e21".into()),
                kind: AgentKind::Claude,
                pane: Some(PaneId("p_1234".into())),
                source: AgentSource::Hook,
            },
            Event::AgentStateChanged {
                agent: AgentId("a_5e21".into()),
                from: AgentState::Working,
                to: AgentState::Idle,
            },
            Event::AgentRecapChanged {
                agent: AgentId("a_5e21".into()),
                recap: None,
            },
            Event::AgentExited {
                agent: AgentId("a_5e21".into()),
                pane: Some(PaneId("p_1234".into())),
            },
            Event::AgentUnseenChanged {
                agent: AgentId("a_5e21".into()),
                unseen: true,
            },
            Event::StayAwakeChanged { on: true },
            Event::MachineAdded {
                machine: "devbox".into(),
            },
            Event::MachineRemoved {
                machine: "devbox".into(),
            },
            Event::MachineUpdated {
                machine: "devbox".into(),
            },
            Event::MachineState {
                machine: "devbox".into(),
                state: LinkState::Live,
            },
        ];
        assert_eq!(
            samples.len(),
            Event::NAMES.len(),
            "a variant was added to Event without a sample here, or NAMES grew without a \
             matching variant; event_names! already refuses to compile the first way, so a \
             mismatch here is the second"
        );
        for e in &samples {
            assert!(
                Event::NAMES.contains(&e.name()),
                "{} is missing from Event::NAMES",
                e.name()
            );
        }
    }

    #[test]
    fn positional_args_map_to_params() {
        let a = crate::keymap::Action::parse("pane.resize left 2").unwrap();
        match Method::from_action(&a).unwrap() {
            Method::PaneResize(p) => {
                assert_eq!(p.dir, crate::model::Direction::Left);
                assert_eq!(p.cells, 2);
            }
            other => panic!("{other:?}"),
        }
        let a = crate::keymap::Action::parse("pane.swap next").unwrap();
        match Method::from_action(&a).unwrap() {
            Method::PaneSwap(p) => {
                assert_eq!(p.dir, crate::model::SwapDir::Next);
                assert_eq!(p.pane, None, "a key swaps the focused pane");
            }
            other => panic!("{other:?}"),
        }
        for bad in ["pane.swap", "pane.swap sideways"] {
            let a = crate::keymap::Action::parse(bad).unwrap();
            assert_eq!(
                Method::from_action(&a).unwrap_err().code,
                ErrorCode::InvalidParams,
                "{bad}"
            );
        }
        let a = crate::keymap::Action::parse("tab.select 3").unwrap();
        assert!(
            matches!(Method::from_action(&a).unwrap(), Method::TabSelect(TabSelectParams { ref tab, .. }) if tab == "3")
        );
        let a = crate::keymap::Action::parse("server.info now").unwrap();
        assert_eq!(
            Method::from_action(&a).unwrap_err().code,
            ErrorCode::InvalidParams
        );
    }

    #[test]
    fn schema_and_method_names_match_the_wire_contract() {
        let s = schema();
        let methods = s["methods"].as_object().unwrap();
        assert_eq!(Method::NAMES, EXPECTED_METHOD_NAMES);
        for name in EXPECTED_METHOD_NAMES {
            assert!(
                methods.contains_key(*name),
                "{name} missing from the schema"
            );
            assert!(methods[*name]["params"].is_object());
            assert!(methods[*name]["result"].is_object());
        }
        assert_eq!(methods.len(), EXPECTED_METHOD_NAMES.len());
        let events = s["events"].to_string();
        for name in Event::NAMES {
            assert!(
                events.contains(name),
                "{name} missing from the events schema"
            );
        }
    }

    #[test]
    fn result_fields_match_the_wire_contract() {
        let zoom = ZoomResult {
            zoomed: Some(PaneId("p_1234".into())),
        };
        assert_eq!(
            serde_json::to_string(&zoom).unwrap(),
            r#"{"zoomed":"p_1234"}"#
        );
        for (with, json) in [
            (Some(PaneId("p_1234".into())), r#"{"with":"p_1234"}"#),
            (None, r#"{"with":null}"#),
        ] {
            assert_eq!(
                serde_json::to_string(&SwapResult { with }).unwrap(),
                json,
                "a swap with nothing to trade with still says so"
            );
        }

        let pane = PaneInfo {
            id: PaneId("p_1234".into()),
            tab: TabId("t_5678".into()),
            cwd: PathBuf::from("/tmp"),
            command: Some("sh".into()),
            title: None,
            pid: Some(42),
            focused: true,
            zoomed: false,
            copy_mode: true,
            cols: 80,
            rows: 24,
        };
        assert_eq!(
            serde_json::to_string(&pane).unwrap(),
            r#"{"id":"p_1234","tab":"t_5678","cwd":"/tmp","command":"sh","title":null,"pid":42,"focused":true,"zoomed":false,"copy_mode":true,"cols":80,"rows":24}"#
        );
    }

    /// The M2 results, the same way `result_fields_match_the_wire_contract` pins M1's: one
    /// full literal string per struct. Params are pinned elsewhere by `deny_unknown_fields`
    /// seeing real request JSON; a result is never sent back through it, so nothing else in
    /// this file would notice a renamed, reordered, dropped or newly added field. `name`
    /// is asserted as `null` on purpose, not omitted: an absent key and a `null` key are
    /// different wire shapes.
    #[test]
    fn every_m2_result_serializes_with_the_field_names_the_contract_names() {
        let project = ProjectInfo {
            id: ProjectId("pr_1".into()),
            name: "audrey-app".into(),
            root: PathBuf::from("/x"),
            kind: "git".into(),
            default_branch: Some("main".into()),
            workspaces: 2,
            machine: None,
        };
        assert_eq!(
            serde_json::to_string(&project).unwrap(),
            r#"{"id":"pr_1","name":"audrey-app","root":"/x","kind":"git","default_branch":"main","workspaces":2}"#
        );

        let added = ProjectAdded {
            project: ProjectId("pr_1".into()),
            workspace: WorkspaceId("w_1".into()),
            name: "audrey-app".into(),
            root: PathBuf::from("/x"),
            kind: "git".into(),
            adopted: vec!["workspace-1".into()],
        };
        assert_eq!(
            serde_json::to_string(&added).unwrap(),
            r#"{"project":"pr_1","workspace":"w_1","name":"audrey-app","root":"/x","kind":"git","adopted":["workspace-1"]}"#
        );

        let workspace = WorkspaceInfo {
            id: WorkspaceId("w_1".into()),
            project: ProjectId("pr_1".into()),
            handle: "workspace-1".into(),
            name: None,
            path: PathBuf::from("/x"),
            branch: Some("workspace-1".into()),
            pr: Some("PR#212".into()),
            pr_state: Some("OPEN".into()),
            tabs: 1,
        };
        assert_eq!(
            serde_json::to_string(&workspace).unwrap(),
            r#"{"id":"w_1","project":"pr_1","handle":"workspace-1","name":null,"path":"/x","branch":"workspace-1","pr":"PR#212","pr_state":"OPEN","tabs":1}"#
        );
        // The same row with nothing observed about it. The literal above sets every fact, so
        // on its own it says nothing about how an absent one is written, which is the half
        // this test's doc comment is about: a workspace with no pull request answers `null`,
        // not a key that is not there. `serde_json`'s `Index` returns `Value::Null` for a
        // missing key too, so a caller reading `row["pr"]` cannot tell them apart and the
        // shape has to be pinned here, on the string.
        let unobserved = WorkspaceInfo {
            branch: None,
            pr: None,
            pr_state: None,
            ..workspace
        };
        assert_eq!(
            serde_json::to_string(&unobserved).unwrap(),
            r#"{"id":"w_1","project":"pr_1","handle":"workspace-1","name":null,"path":"/x","branch":null,"pr":null,"pr_state":null,"tabs":1}"#
        );

        let created = WorkspaceCreated {
            id: WorkspaceId("w_1".into()),
            project: ProjectId("pr_1".into()),
            handle: "untitled".into(),
            path: PathBuf::from("/x"),
            tabs: 1,
        };
        assert_eq!(
            serde_json::to_string(&created).unwrap(),
            r#"{"id":"w_1","project":"pr_1","handle":"untitled","path":"/x","tabs":1}"#
        );

        let sidebar = SidebarResult {
            open: true,
            visible: false,
        };
        assert_eq!(
            serde_json::to_string(&sidebar).unwrap(),
            r#"{"open":true,"visible":false}"#
        );
    }

    #[test]
    fn focus_results_serialize_both_variants_as_adjacent_tags() {
        let pane = FocusResult {
            focus: Focus::Pane(PaneId("p_1234".into())),
        };
        assert_eq!(
            serde_json::to_string(&pane).unwrap(),
            r#"{"focus":{"kind":"pane","value":"p_1234"}}"#
        );

        let region = FocusResult {
            focus: Focus::Region(RegionKind::Switcher),
        };
        assert_eq!(
            serde_json::to_string(&region).unwrap(),
            r#"{"focus":{"kind":"region","value":"switcher"}}"#
        );
    }

    #[test]
    fn focus_results_round_trip_through_json() {
        for result in [
            FocusResult {
                focus: Focus::Pane(PaneId("p_1234".into())),
            },
            FocusResult {
                focus: Focus::Region(RegionKind::Switcher),
            },
        ] {
            let json = serde_json::to_string(&result).unwrap();
            assert_eq!(serde_json::from_str::<FocusResult>(&json).unwrap(), result);
        }
    }

    #[test]
    fn focus_result_schema_matches_the_adjacent_wire_tags() {
        let result = &schema()["methods"]["focus.left"]["result"];
        let variants = result["$defs"]["Focus"]["oneOf"].as_array().unwrap();
        assert_eq!(variants.len(), 2);

        assert_eq!(variants[0]["properties"]["kind"]["const"], "pane");
        assert_eq!(variants[0]["properties"]["value"]["$ref"], "#/$defs/PaneId");
        assert_eq!(
            variants[0]["required"],
            serde_json::json!(["kind", "value"])
        );

        assert_eq!(variants[1]["properties"]["kind"]["const"], "region");
        assert_eq!(
            variants[1]["properties"]["value"]["$ref"],
            "#/$defs/RegionKind"
        );
        assert_eq!(
            variants[1]["required"],
            serde_json::json!(["kind", "value"])
        );
        assert_eq!(result["$defs"]["PaneId"]["type"], "string");
        assert!(result["$defs"]["RegionKind"]["enum"]
            .as_array()
            .unwrap()
            .contains(&Value::from("switcher")));
    }

    #[test]
    fn every_m3_method_parses_from_a_request_and_from_a_keymap_action() {
        for name in [
            "agent.list",
            "agent.get",
            "agent.self",
            "agent.report",
            "agent.focus",
            "agent.send",
            "agent.read",
            "agent.wait",
            "agents.open",
            "agents.close",
            "focus.next_region",
        ] {
            assert!(
                Method::NAMES.contains(&name),
                "{name} is missing from Method::NAMES"
            );
        }
        let m = Method::from_request(
            "agent.list",
            serde_json::json!({"workspace": "auth cleanup"}),
        )
        .unwrap();
        assert_eq!(m.name(), "agent.list");
        let m = Method::from_action(&crate::keymap::Action::parse("agents.open").unwrap()).unwrap();
        assert_eq!(m.name(), "agents.open");
        let m = Method::from_action(&crate::keymap::Action::parse("focus.next_region").unwrap())
            .unwrap();
        assert_eq!(m.name(), "focus.next_region");
    }

    /// The two verbs that act on one record take their target the way M2's
    /// `workspace.clear_name` takes its own: one optional positional, so a key can name the record it means and a key
    /// with no argument means the record in this pane.
    #[test]
    fn the_agent_verbs_take_their_target_as_one_optional_positional_argument() {
        for name in ["agent.get", "agent.focus"] {
            let named = crate::keymap::Action::parse(&format!("{name} a_5e21")).unwrap();
            let bare = crate::keymap::Action::parse(name).unwrap();
            let agent = |a: &crate::keymap::Action| match Method::from_action(a).unwrap() {
                Method::AgentGet(p) | Method::AgentFocus(p) => p.agent,
                other => panic!("{other:?}"),
            };
            assert_eq!(agent(&named).as_deref(), Some("a_5e21"), "{name}");
            assert_eq!(
                agent(&bare),
                None,
                "{name} with no argument means this pane"
            );
        }
    }

    /// `workspace.delete` takes its target the way `workspace.clear_name` and the agent verbs take
    /// theirs: one optional positional, so `D` on a row can mean "this one" (MUX-50).
    ///
    /// Absent is not the same as "the workspace this shell is in". What an absent target
    /// resolves to is `Ctx::workspace_of_cursor`'s answer, which refuses a caller with no
    /// cursor rather than guessing; this test is only about the params carrying the absence
    /// instead of refusing to parse it.
    #[test]
    fn workspace_delete_takes_its_target_as_one_optional_positional_argument() {
        let named = crate::keymap::Action::parse("workspace.delete workspace-2").unwrap();
        let bare = crate::keymap::Action::parse("workspace.delete").unwrap();
        let target = |a: &crate::keymap::Action| match Method::from_action(a).unwrap() {
            Method::WorkspaceDelete(p) => p.workspace,
            other => panic!("{other:?}"),
        };
        assert_eq!(target(&named).as_deref(), Some("workspace-2"));
        assert_eq!(
            target(&bare),
            None,
            "a key with no argument means the row under the cursor"
        );
    }

    #[test]
    fn agent_report_params_carry_the_pane_the_kind_and_the_raw_payload() {
        let m = Method::from_request(
            "agent.report",
            serde_json::json!({"pane": "p_8f2a", "kind": "claude", "payload": {"hook_event_name": "Stop", "session_id": "s1"}}),
        )
        .unwrap();
        match m {
            Method::AgentReport(p) => {
                assert_eq!(p.pane, Some(PaneId("p_8f2a".into())));
                assert_eq!(p.kind, AgentKind::Claude);
                assert_eq!(p.payload["hook_event_name"], "Stop");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_unknown_agent_kind_is_invalid_params_and_names_the_three_kinds() {
        let err = Method::from_request(
            "agent.report",
            serde_json::json!({"kind": "gemini", "payload": {}}),
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidParams);
        assert!(
            err.message.contains("claude, codex or opencode"),
            "{}",
            err.message
        );
    }

    #[test]
    fn the_schema_lists_the_five_agent_events_with_their_fields() {
        let s = schema();
        let variants = s["events"]["oneOf"].as_array().unwrap();
        for (name, fields) in [
            ("agent.created", &["agent", "kind", "pane", "source"][..]),
            ("agent.state_changed", &["agent", "from", "to"]),
            ("agent.recap_changed", &["agent", "recap"]),
            ("agent.exited", &["agent", "pane"]),
            ("agent.unseen_changed", &["agent", "unseen"]),
        ] {
            let variant = variants
                .iter()
                .find(|v| v["properties"]["event"]["const"] == name)
                .unwrap_or_else(|| panic!("{name} is missing from the schema"));
            for field in fields {
                assert!(
                    variant["properties"].get(field).is_some(),
                    "{name} has no {field} in the schema"
                );
            }
        }
    }

    /// M3's results, pinned the way `every_m2_result_serializes_with_the_field_names_the
    /// _contract_names` pins M2's: M4 reads every one of these unchanged, so a renamed,
    /// reordered or dropped field has to fail here rather than in the milestone that reads it.
    #[test]
    fn every_m3_result_serializes_with_the_field_names_the_contract_names() {
        let info = AgentInfo {
            id: AgentId("a_5e21".into()),
            kind: AgentKind::Claude,
            name: Some("auth cleanup".into()),
            session_id: Some("s1".into()),
            state: AgentState::Working,
            unseen: false,
            recap: Some("ran the tests".into()),
            reason: None,
            cwd: PathBuf::from("/x"),
            pane: Some(PaneId("p_1234".into())),
            workspace: WorkspaceId("w_1".into()),
            workspace_name: "auth".into(),
            worktree: None,
            project: Some(ProjectId("pr_1".into())),
            tab: Some(TabId("t_1".into())),
            place: "audrey-app › workspace-1 › 2".into(),
            started_at: "2026-09-09T12:00:00Z".into(),
            last_activity_at: "2026-09-09T12:05:00Z".into(),
            machine: None,
        };
        assert_eq!(
            serde_json::to_string(&info).unwrap(),
            r#"{"id":"a_5e21","kind":"claude","name":"auth cleanup","session_id":"s1","state":"working","unseen":false,"recap":"ran the tests","reason":null,"cwd":"/x","pane":"p_1234","workspace":"w_1","workspace_name":"auth","project":"pr_1","tab":"t_1","place":"audrey-app › workspace-1 › 2","started_at":"2026-09-09T12:00:00Z","last_activity_at":"2026-09-09T12:05:00Z"}"#
        );
        // A machine's record names its host, and only a machine's record has the key at all
        // (decision 0069).
        let copied = AgentInfo {
            machine: Some("devbox".into()),
            ..info.clone()
        };
        assert!(serde_json::to_string(&copied)
            .unwrap()
            .ends_with(r#""last_activity_at":"2026-09-09T12:05:00Z","machine":"devbox"}"#));

        let list = AgentListResult {
            agents: Vec::new(),
            red_dots: 0,
        };
        assert_eq!(
            serde_json::to_string(&list).unwrap(),
            r#"{"agents":[],"red_dots":0}"#
        );

        let report = AgentReportResult {
            agent: Some(AgentId("a_5e21".into())),
            state: Some(AgentState::Idle),
            context: None,
            session_title: None,
        };
        assert_eq!(
            serde_json::to_string(&report).unwrap(),
            r#"{"agent":"a_5e21","state":"idle","context":null}"#
        );
    }

    #[test]
    fn responses_carry_the_request_id_and_one_of_result_or_error() {
        let ok = Response::ok(Value::from(7), serde_json::json!({"x": 1}));
        assert_eq!(
            serde_json::to_string(&ok).unwrap(),
            r#"{"id":7,"result":{"x":1}}"#
        );
        let err = Response::err(Value::from("a"), ApiError::refused("main can't be deleted"));
        let v = serde_json::to_value(&err).unwrap();
        assert_eq!(v["id"], "a");
        assert_eq!(v["error"]["code"], "refused");
        assert!(v.get("result").is_none());
    }
}
