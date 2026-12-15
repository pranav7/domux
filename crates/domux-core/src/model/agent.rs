//! The agent record and its state machine. `transition` is a pure function of (state, event)
//! and is table-tested over every pair (architecture spec section 3.3). `attention` says when
//! a transition turns `unseen` on (section 3.7; interface spec 6.5).

use crate::ids::{AgentId, PaneId, WorkspaceId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Claude,
    Codex,
    Opencode,
}

impl AgentKind {
    pub const ALL: [AgentKind; 3] = [AgentKind::Claude, AgentKind::Codex, AgentKind::Opencode];

    pub fn as_str(&self) -> &'static str {
        match self {
            AgentKind::Claude => "claude",
            AgentKind::Codex => "codex",
            AgentKind::Opencode => "opencode",
        }
    }
}

impl fmt::Display for AgentKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AgentKind {
    type Err = String;
    fn from_str(s: &str) -> Result<AgentKind, String> {
        match s {
            "claude" => Ok(AgentKind::Claude),
            "codex" => Ok(AgentKind::Codex),
            "opencode" => Ok(AgentKind::Opencode),
            other => Err(format!(
                "unknown agent kind {other:?}; expected claude, codex or opencode"
            )),
        }
    }
}

/// `unknown` means an agent is running and nothing is reporting. Never guessed: it is where the
/// observer starts a record no hook has named, and where `Quiet` puts a record whose hooks have
/// stopped arriving (decision record 0058). Every other state is something a hook said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Working,
    Waiting,
    Compacting,
    Idle,
    Unknown,
}

impl AgentState {
    pub const ALL: [AgentState; 5] = [
        AgentState::Working,
        AgentState::Waiting,
        AgentState::Compacting,
        AgentState::Idle,
        AgentState::Unknown,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            AgentState::Working => "working",
            AgentState::Waiting => "waiting",
            AgentState::Compacting => "compacting",
            AgentState::Idle => "idle",
            AgentState::Unknown => "unknown",
        }
    }
}

impl fmt::Display for AgentState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a hook or the observer reports. Hook events carry Claude Code's names; Codex and
/// OpenCode payloads are adapted onto them (domux-server `agents::hooks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentEvent {
    /// The observer saw a known agent command in the foreground with no hook yet.
    Observed,
    SessionStart,
    UserPromptSubmit,
    PreToolUse,
    PostToolUse,
    Notification,
    PreCompact,
    PostCompact,
    Stop,
    SessionEnd,
    /// The observer saw the process leave, or the pane exited or closed.
    ProcessGone,
    /// Nothing has reported on a record in the middle of something for long enough that
    /// nothing is reporting on it at all (decision record 0058).
    Quiet,
}

impl AgentEvent {
    pub const ALL: [AgentEvent; 12] = [
        AgentEvent::Observed,
        AgentEvent::SessionStart,
        AgentEvent::UserPromptSubmit,
        AgentEvent::PreToolUse,
        AgentEvent::PostToolUse,
        AgentEvent::Notification,
        AgentEvent::PreCompact,
        AgentEvent::PostCompact,
        AgentEvent::Stop,
        AgentEvent::SessionEnd,
        AgentEvent::ProcessGone,
        AgentEvent::Quiet,
    ];

    pub fn is_hook(&self) -> bool {
        !matches!(
            self,
            AgentEvent::Observed | AgentEvent::ProcessGone | AgentEvent::Quiet
        )
    }
}

/// Who created a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentSource {
    Hook,
    Observer,
    Restore,
}

/// The state machine of architecture spec section 3.3, as decision record 0030 leaves it.
///
/// `None` is the record ending, which is what `SessionEnd` and `ProcessGone` mean from every
/// state: a session that is over has no row anywhere and nothing left to act on, so the Model
/// removes the record rather than parking it in a state. Every state this answers is a live
/// one.
///
/// `Observed` never downgrades a state a hook set. It is the observer saying a process is
/// there, and `(s, Observed) => s` is the whole of what the observer may do to a state.
///
/// `Quiet` is the one event that takes a state away rather than setting one. It moves the two
/// states a hook has to leave, working and compacting, to `unknown`, which says an agent is
/// running and nothing is reporting: the record is not idle, because nothing said the turn
/// ended, and it is no longer working, because nothing says so either. Every resting state
/// stands: a waiting row is blocked on you and stays until it is answered, and idle and unknown
/// are where it would go (decision record 0058).
pub fn transition(state: AgentState, event: AgentEvent) -> Option<AgentState> {
    use AgentEvent::*;
    use AgentState::*;
    Some(match (state, event) {
        (s, Observed) => s,
        (Working | Compacting, Quiet) => Unknown,
        (s, Quiet) => s,
        (_, SessionStart) => Idle,
        (_, UserPromptSubmit | PreToolUse | PostToolUse | PostCompact) => Working,
        (_, Notification) => Waiting,
        (_, PreCompact) => Compacting,
        (_, Stop) => Idle,
        (_, SessionEnd | ProcessGone) => return None,
    })
}

/// How many tool calls are open after `event`, given `open` before it (decision record 0075).
///
/// A tool call is open from its `PreToolUse` to its `PostToolUse`. Claude Code's
/// `PostToolUseFailure`, which is what a tool that failed or was cancelled sends, reads as
/// `PostToolUse`. The count is a count rather than a flag because an agent can run tools side
/// by side, and one that ends does not end the other. The hooks that bound a turn, its start,
/// its prompt and its end, set it to zero, so a close that never arrived does not outlive the
/// turn it belonged to. Every other event leaves it as it is.
pub fn open_tools(open: u32, event: AgentEvent) -> u32 {
    use AgentEvent::*;
    match event {
        PreToolUse => open.saturating_add(1),
        PostToolUse => open.saturating_sub(1),
        SessionStart | UserPromptSubmit | Stop => 0,
        Observed | Notification | PreCompact | PostCompact | SessionEnd | ProcessGone | Quiet => {
            open
        }
    }
}

/// True when moving from `from` to `to` turns `unseen` on: an agent arrives at waiting, or goes
/// from working to idle (interface spec 6.5).
///
/// It had a third trigger, an exit, until decision record 0030 took the exited record away. A
/// record that ends is not there to be noticed.
///
/// Waiting to waiting counts, because every notification that stops for you is the agent
/// calling you and a second one is a call you have not seen yet. It did not count while
/// `unseen` only brightened a recap; it does now that it reddens the dot, so an agent you read
/// and left goes red again when it asks again (decision record 0052).
pub fn attention(from: AgentState, to: AgentState) -> bool {
    use AgentState::*;
    to == Waiting || (from == Working && to == Idle)
}

/// One AI coding session domux knows about (architecture spec 3.2 plus `name`, plus the
/// M3 plan's additions `workspace`, `last_pane`, `transcript_path`, `source`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Agent {
    pub id: AgentId,
    pub kind: AgentKind,
    /// The session name: the one the agent holds (Claude's `/rename`), or the one
    /// `agent.rename` gave a session that had none (decision record 0078). Absent until set.
    pub name: Option<String>,
    /// `agent.rename` set the name and the agent has not been told it yet. The next prompt's
    /// hook hands it to an agent that takes a title from one (decision record 0078).
    #[serde(default)]
    pub name_untold: bool,
    /// The agent's own id from its hook payload. Enables resume and recaps.
    pub session_id: Option<String>,
    /// Working directory at session start; resume runs from here.
    pub cwd: PathBuf,
    /// Where it runs; `None` once it exits.
    pub pane: Option<PaneId>,
    /// While running. Not persisted.
    #[serde(skip)]
    pub pid: Option<u32>,
    pub state: AgentState,
    /// The Notification message while waiting, for example "permission needed".
    pub reason: Option<String>,
    /// The agent's own one-line summary of its last turn, from its transcript.
    pub recap: Option<String>,
    /// Stored, not rendered in V2.0 (interface spec open question 15).
    pub last_message: Option<String>,
    pub started_at: String,
    pub last_activity_at: String,
    /// Something changed since you last looked. Independent of state.
    pub unseen: bool,
    /// The workspace the session started in. An exited record keeps its place through this.
    pub workspace: WorkspaceId,
    /// The pane it last ran in, for the place line's tab and for resume in its original pane.
    #[serde(default)]
    pub last_pane: Option<PaneId>,
    /// From the hook payload; the recap reader reads its tail.
    #[serde(default)]
    pub transcript_path: Option<PathBuf>,
    /// The tool calls the hooks say are running, from `open_tools`. While one is, the
    /// transcript can stand still for as long as the tool takes, so the record does not go
    /// quiet (decision record 0075).
    #[serde(default)]
    pub open_tools: u32,
    pub source: AgentSource,
    /// The host of the machine whose record this is a copy of, or `None` for a record of this
    /// machine (decision 0069). Absent from a local record's JSON, so a machine's own
    /// `agent list --json` keeps its shape. `remote` is the key 0.1.4 wrote, which the
    /// records in its handover still carry (decision 0071).
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "remote")]
    pub machine: Option<String>,
}

impl Agent {
    /// A fresh `unknown` record on `pane`. The caller applies the first event.
    pub fn new(
        id: AgentId,
        kind: AgentKind,
        workspace: WorkspaceId,
        pane: PaneId,
        cwd: PathBuf,
        source: AgentSource,
        now: &str,
    ) -> Agent {
        Agent {
            id,
            kind,
            name: None,
            name_untold: false,
            session_id: None,
            cwd,
            pane: Some(pane.clone()),
            pid: None,
            state: AgentState::Unknown,
            reason: None,
            recap: None,
            last_message: None,
            started_at: now.to_string(),
            last_activity_at: now.to_string(),
            unseen: false,
            workspace,
            last_pane: Some(pane),
            transcript_path: None,
            open_tools: 0,
            source,
            machine: None,
        }
    }

    /// The session name, else the kind standing in (interface spec 6.2).
    pub fn display_name(&self) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| self.kind.as_str().to_string())
    }

    /// Waiting and not yet looked at: the agent has asked you something, is stopped until you
    /// answer, and you have not opened its pane. That is what a red dot means.
    ///
    /// `unseen` alone used to count here, so a record that had merely finished while you were
    /// looking elsewhere, or had exited, carried the same red dot as one holding a permission
    /// prompt. Every row in a busy list ended up red and the mark stopped saying anything. The
    /// state alone counted next, and then a prompt you had read went on asking for you until
    /// you answered it. So both count: the state draws the dot and `unseen` makes it red
    /// (decision record 0052). A record you have looked at keeps its grey dot and its waiting
    /// state; what it no longer does is call you back.
    pub fn needs_you(&self) -> bool {
        self.state == AgentState::Waiting && self.unseen
    }
}

/// What one hook payload says, after the adapter read it. `event` is the only required part.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
pub struct AgentReport {
    pub event: Option<AgentEvent>,
    pub session_id: Option<String>,
    pub transcript_path: Option<PathBuf>,
    pub cwd: Option<PathBuf>,
    /// The Notification message.
    pub reason: Option<String>,
    /// The name the session already has, as the agent's own hook says it (decision record 0078).
    #[serde(default)]
    pub session_title: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use AgentEvent::*;
    use AgentState::*;

    /// Every (state, event) pair, in `AgentEvent::ALL` order per row:
    /// Observed, SessionStart, UserPromptSubmit, PreToolUse, PostToolUse, Notification,
    /// PreCompact, PostCompact, Stop, SessionEnd, ProcessGone, Quiet.
    ///
    /// `None` is the record ending. A state is a row and an event is a column in every row, so
    /// a new state adds a row here and a new event adds a column to all of them.
    const TABLE: [(AgentState, [Option<AgentState>; 12]); 5] = [
        (
            Working,
            [
                Some(Working),
                Some(Idle),
                Some(Working),
                Some(Working),
                Some(Working),
                Some(Waiting),
                Some(Compacting),
                Some(Working),
                Some(Idle),
                None,
                None,
                Some(Unknown),
            ],
        ),
        (
            Waiting,
            [
                Some(Waiting),
                Some(Idle),
                Some(Working),
                Some(Working),
                Some(Working),
                Some(Waiting),
                Some(Compacting),
                Some(Working),
                Some(Idle),
                None,
                None,
                Some(Waiting),
            ],
        ),
        (
            Compacting,
            [
                Some(Compacting),
                Some(Idle),
                Some(Working),
                Some(Working),
                Some(Working),
                Some(Waiting),
                Some(Compacting),
                Some(Working),
                Some(Idle),
                None,
                None,
                Some(Unknown),
            ],
        ),
        (
            Idle,
            [
                Some(Idle),
                Some(Idle),
                Some(Working),
                Some(Working),
                Some(Working),
                Some(Waiting),
                Some(Compacting),
                Some(Working),
                Some(Idle),
                None,
                None,
                Some(Idle),
            ],
        ),
        (
            Unknown,
            [
                Some(Unknown),
                Some(Idle),
                Some(Working),
                Some(Working),
                Some(Working),
                Some(Waiting),
                Some(Compacting),
                Some(Working),
                Some(Idle),
                None,
                None,
                Some(Unknown),
            ],
        ),
    ];

    /// Every event, in `AgentEvent::ALL` order, from one open tool call.
    const OPEN_TOOLS_FROM_ONE: [u32; 12] = [1, 0, 0, 2, 0, 1, 1, 1, 0, 1, 1, 1];

    #[test]
    fn open_tools_matches_the_table_for_every_event() {
        for (i, event) in AgentEvent::ALL.iter().enumerate() {
            assert_eq!(open_tools(1, *event), OPEN_TOOLS_FROM_ONE[i], "{event:?}");
        }
    }

    #[test]
    fn open_tools_never_goes_below_zero() {
        assert_eq!(open_tools(0, PostToolUse), 0);
    }

    #[test]
    fn open_tools_counts_tools_run_side_by_side() {
        let open = [PreToolUse, PreToolUse, PostToolUse]
            .into_iter()
            .fold(0, open_tools);
        assert_eq!(open, 1, "one tool ended and the other still runs");
    }

    #[test]
    fn transition_matches_the_table_for_every_state_and_event_pair() {
        assert_eq!(AgentEvent::ALL.len(), 12);
        assert_eq!(AgentState::ALL.len(), 5);
        let mut checked = 0;
        for (state, expected) in TABLE {
            for (i, event) in AgentEvent::ALL.iter().enumerate() {
                assert_eq!(
                    transition(state, *event),
                    expected[i],
                    "({state:?}, {event:?})"
                );
                checked += 1;
            }
        }
        assert_eq!(checked, 60, "every pair was checked");
    }

    /// Quiet takes away the two states a hook has to leave and ends no record: a session
    /// nothing reports on is still running, and `unknown` is what says so.
    #[test]
    fn quiet_moves_the_two_states_a_hook_has_to_leave_and_no_others() {
        for state in AgentState::ALL {
            let want = match state {
                Working | Compacting => Unknown,
                resting => resting,
            };
            assert_eq!(
                transition(state, AgentEvent::Quiet),
                Some(want),
                "({state:?}, Quiet)"
            );
        }
    }

    /// The two events that end a record end it from every state there is, so no state can
    /// survive its own session ending.
    #[test]
    fn a_session_ending_ends_the_record_from_every_state() {
        for state in AgentState::ALL {
            for event in [AgentEvent::SessionEnd, AgentEvent::ProcessGone] {
                assert_eq!(transition(state, event), None, "({state:?}, {event:?})");
            }
        }
    }

    #[test]
    fn attention_turns_on_at_every_arrival_at_waiting_and_at_working_to_idle_only() {
        let mut on = Vec::new();
        for from in AgentState::ALL {
            for to in AgentState::ALL {
                if attention(from, to) {
                    on.push((from, to));
                }
            }
        }
        let mut expected = vec![(Working, Idle)];
        for from in AgentState::ALL {
            expected.push((from, Waiting));
        }
        on.sort_by_key(|(a, b)| (a.as_str(), b.as_str()));
        expected.sort_by_key(|(a, b)| (a.as_str(), b.as_str()));
        assert_eq!(
            on, expected,
            "waiting to waiting is a second call you have not seen"
        );
    }

    #[test]
    fn kinds_and_states_round_trip_as_lowercase_words() {
        for k in AgentKind::ALL {
            assert_eq!(k.as_str().parse::<AgentKind>().unwrap(), k);
            assert_eq!(
                serde_json::to_string(&k).unwrap(),
                format!("\"{}\"", k.as_str())
            );
        }
        assert_eq!("claude".parse::<AgentKind>().unwrap(), AgentKind::Claude);
        assert_eq!(
            "gemini".parse::<AgentKind>().unwrap_err(),
            "unknown agent kind \"gemini\"; expected claude, codex or opencode"
        );
        for s in AgentState::ALL {
            assert_eq!(
                serde_json::to_string(&s).unwrap(),
                format!("\"{}\"", s.as_str())
            );
        }
        assert!(SessionStart.is_hook() && !Observed.is_hook() && !ProcessGone.is_hook());
    }

    #[test]
    fn display_name_is_the_session_name_or_the_kind() {
        let mut a = Agent::new(
            AgentId("a_5e21".into()),
            AgentKind::Claude,
            crate::ids::WorkspaceId("w_c3a1".into()),
            PaneId("p_8f2a".into()),
            std::path::PathBuf::from("/x"),
            AgentSource::Hook,
            "2026-09-04T14:32:00+00:00",
        );
        assert_eq!(a.display_name(), "claude");
        a.name = Some("auth-cleanup".into());
        assert_eq!(a.display_name(), "auth-cleanup");
        assert_eq!(a.state, Unknown);
        assert_eq!(a.last_pane, Some(PaneId("p_8f2a".into())));
        assert!(!a.unseen);
    }

    /// A record in a 0.1.4 handover names its host under `remote`, and reads with the same
    /// host under `machine`. Only `machine` is written.
    #[test]
    fn a_record_with_the_old_remote_key_reads_its_machine() {
        let mut a = Agent::new(
            AgentId("a_5e21".into()),
            AgentKind::Claude,
            crate::ids::WorkspaceId("w_c3a1".into()),
            PaneId("p_8f2a".into()),
            std::path::PathBuf::from("/x"),
            AgentSource::Hook,
            "2026-09-04T14:32:00+00:00",
        );
        a.machine = Some("devbox".into());
        let mut value = serde_json::to_value(&a).unwrap();
        assert_eq!(value["machine"], "devbox");
        assert!(value.get("remote").is_none(), "{value}");
        let object = value.as_object_mut().unwrap();
        let host = object.remove("machine").unwrap();
        object.insert("remote".into(), host);

        let back: Agent = serde_json::from_value(value).unwrap();
        assert_eq!(back, a);
    }
}
