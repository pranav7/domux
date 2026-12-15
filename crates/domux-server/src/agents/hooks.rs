//! Hook payload adapters. `agent report --agent <kind>` is installed for every hook event of
//! every kind (architecture spec 3.4): each of Claude, Codex and OpenCode writes a different
//! JSON object on stdin, so each kind has an adapter here that turns one payload into one
//! `AgentReport`. An event domux does not track parses to `event: None` rather than failing, so
//! a new hook event in a future release of an agent never breaks the hook.

use domux_core::model::agent::{AgentEvent, AgentKind, AgentReport};
use serde_json::Value;
use std::fmt;
use std::path::PathBuf;

/// The Claude Code events the installer writes for Claude, in the order it writes them. V1
/// installs eight; V2 adds `PostToolUse` because the state machine names it as a working event
/// (architecture spec 3.3, M3 plan assumption 19), and `StopFailure` because a turn that dies
/// on an API error ends there and never reaches `Stop` (decision record 0057), and
/// `PostToolUseFailure` because a tool that failed or was cancelled ends there and never
/// reaches `PostToolUse` (decision record 0075).
pub const EVENTS_CLAUDE: [&str; 11] = [
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "Notification",
    "PreCompact",
    "PostCompact",
    "Stop",
    "StopFailure",
];

/// The Codex events the installer writes for Codex. V1 installs five; V2 adds `SessionStart`
/// and `SessionEnd`, which Codex accepts or ignores (architecture spec open question 5).
pub const EVENTS_CODEX: [&str; 7] = [
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "Stop",
];

/// The OpenCode events the generated plugin emits, in the order it lists them: its two tool
/// handlers, then the seven its `event` switch takes.
///
/// OpenCode has no hooks file, so nothing installs these; the plugin is domux's own file
/// (`agents::install::opencode_plugin`) and this is the list it and `parse_opencode` share. The
/// tests walk it, so an event added to the plugin without a fixture is a failure rather than a
/// gap: `session.error` was in the plugin and in the adapter with no fixture, and the loop that
/// looked complete covered eight of nine.
pub const EVENTS_OPENCODE: [&str; 9] = [
    "tool.execute.before",
    "tool.execute.after",
    "session.created",
    "message.updated",
    "permission.asked",
    "permission.replied",
    "session.idle",
    "session.error",
    "session.deleted",
];

/// A hook payload that could not become a report. The Claude, Codex and OpenCode names carry
/// their reason in prose, not their variant name, so a caller can log or print it as is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookError {
    NotJson { kind: AgentKind, message: String },
    NotAnObject { kind: AgentKind },
}

impl fmt::Display for HookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HookError::NotJson { kind, message } => {
                write!(f, "the {kind} hook payload is not JSON: {message}")
            }
            HookError::NotAnObject { kind } => {
                write!(f, "the {kind} hook payload is not a JSON object")
            }
        }
    }
}

impl std::error::Error for HookError {}

/// Parses one hook payload into one report. A payload that names an event domux does not
/// track is not an error: the report carries `event: None`, and `agent.report` answers `Ack`
/// without touching the record, so a new hook event in a future release never fails the hook.
pub fn parse(kind: AgentKind, text: &str) -> Result<AgentReport, HookError> {
    let value: Value = serde_json::from_str(text).map_err(|e| HookError::NotJson {
        kind,
        message: e.to_string(),
    })?;
    if !value.is_object() {
        return Err(HookError::NotAnObject { kind });
    }
    Ok(match kind {
        AgentKind::Claude => parse_claude(&value),
        AgentKind::Codex => parse_codex(&value),
        AgentKind::Opencode => parse_opencode(&value),
    })
}

/// The notification types on which Claude Code has stopped and cannot go on without you: it
/// asked permission, its input sat idle, an MCP server asked you something, or a subagent
/// did. The others report something that happened and stop for nobody: a login completed, an
/// elicitation or a subagent finished, a quota resume fired. Decision record 0037.
pub const CLAUDE_NOTIFICATIONS_THAT_WAIT: [&str; 5] = [
    "permission_prompt",
    "idle_prompt",
    "elicitation_dialog",
    "elicitation_url_dialog",
    "agent_needs_input",
];

/// Claude Code: `hook_event_name`, `session_id`, `transcript_path`, `cwd`, and `message` and
/// `notification_type` on a notification (architecture spec 3.4). `session_title` comes with
/// `SessionStart` and `UserPromptSubmit` when the session has a name (decision record 0078).
///
/// `StopFailure` is the other end of a turn: Claude Code sends it in place of `Stop` when the
/// turn died on an API error, so it is the same event here (decision record 0057).
/// `PostToolUseFailure` is the same for a tool: it ends a tool call that failed or was
/// cancelled, so it reads as `PostToolUse` (decision record 0075).
pub fn parse_claude(v: &Value) -> AgentReport {
    let event = match string(v, "hook_event_name").as_deref() {
        Some("SessionStart") => Some(AgentEvent::SessionStart),
        Some("SessionEnd") => Some(AgentEvent::SessionEnd),
        Some("UserPromptSubmit") => Some(AgentEvent::UserPromptSubmit),
        Some("PreToolUse") => Some(AgentEvent::PreToolUse),
        Some("PostToolUse") | Some("PostToolUseFailure") => Some(AgentEvent::PostToolUse),
        Some("Notification") => claude_notification_event(v),
        Some("PreCompact") => Some(AgentEvent::PreCompact),
        Some("PostCompact") => Some(AgentEvent::PostCompact),
        Some("Stop") | Some("StopFailure") => Some(AgentEvent::Stop),
        _ => None,
    };
    AgentReport {
        event,
        session_id: string(v, "session_id"),
        transcript_path: path(v, "transcript_path"),
        cwd: path(v, "cwd"),
        reason: if event == Some(AgentEvent::Notification) {
            string(v, "message")
        } else {
            None
        },
        session_title: string(v, "session_title"),
    }
}

/// A notification is the waiting event only when its type is one Claude stops for. Any other
/// type, including one a later release adds, is no event, so the record is left alone. A
/// payload with no type waits: the Claude Code that omitted the field sent a notification for
/// a permission prompt or an idle prompt and nothing else.
fn claude_notification_event(v: &Value) -> Option<AgentEvent> {
    match string(v, "notification_type") {
        None => Some(AgentEvent::Notification),
        Some(t) if CLAUDE_NOTIFICATIONS_THAT_WAIT.contains(&t.as_str()) => {
            Some(AgentEvent::Notification)
        }
        Some(_) => None,
    }
}

/// Codex: the same envelope shape as Claude, its own event names, and a session field recorded
/// under one of three names (M3 plan assumption 13); the adapter accepts all three.
/// `PermissionRequest` is the waiting event.
///
/// The transcript path is the session's rollout file. Codex's hooks name it `transcript_path`,
/// as Claude's do; `rollout_path` is the name M3 planned on and is still read when a payload
/// carries no `transcript_path`. The rollout is what the session name's index is found from
/// (decision record 0049).
pub fn parse_codex(v: &Value) -> AgentReport {
    let event = match string(v, "hook_event_name").as_deref() {
        Some("SessionStart") => Some(AgentEvent::SessionStart),
        Some("SessionEnd") => Some(AgentEvent::SessionEnd),
        Some("UserPromptSubmit") => Some(AgentEvent::UserPromptSubmit),
        Some("PreToolUse") => Some(AgentEvent::PreToolUse),
        Some("PostToolUse") => Some(AgentEvent::PostToolUse),
        Some("PermissionRequest") => Some(AgentEvent::Notification),
        Some("Stop") => Some(AgentEvent::Stop),
        _ => None,
    };
    AgentReport {
        event,
        session_id: string(v, "session_id")
            .or_else(|| string(v, "thread_id"))
            .or_else(|| string(v, "conversation_id")),
        transcript_path: path(v, "transcript_path").or_else(|| path(v, "rollout_path")),
        cwd: path(v, "cwd"),
        reason: if event == Some(AgentEvent::Notification) {
            string(v, "message")
        } else {
            None
        },
        session_title: None,
    }
}

/// OpenCode: the plugin the installer writes for OpenCode is domux's own file, so domux picks
/// the payload: Claude's field spelling with OpenCode's own event names (M3 plan assumption 14).
pub fn parse_opencode(v: &Value) -> AgentReport {
    let event = match string(v, "hook_event_name").as_deref() {
        Some("session.created") => Some(AgentEvent::SessionStart),
        Some("tool.execute.before") => Some(AgentEvent::PreToolUse),
        Some("tool.execute.after") => Some(AgentEvent::PostToolUse),
        Some("message.updated") => Some(AgentEvent::UserPromptSubmit),
        Some("permission.asked") => Some(AgentEvent::Notification),
        Some("permission.replied") => Some(AgentEvent::PostToolUse),
        Some("session.idle") | Some("session.error") => Some(AgentEvent::Stop),
        Some("session.deleted") => Some(AgentEvent::SessionEnd),
        _ => None,
    };
    AgentReport {
        event,
        session_id: string(v, "session_id"),
        transcript_path: None,
        cwd: path(v, "cwd"),
        reason: if event == Some(AgentEvent::Notification) {
            string(v, "message")
        } else {
            None
        },
        session_title: None,
    }
}

/// A string field, absent when missing, not a string, or empty after trimming. Never
/// fabricate a value the payload did not carry.
fn string(v: &Value, key: &str) -> Option<String> {
    let s = v.get(key)?.as_str()?.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn path(v: &Value, key: &str) -> Option<PathBuf> {
    string(v, key).map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use domux_core::model::agent::{AgentEvent, AgentKind};
    use std::path::{Path, PathBuf};

    fn fixture(kind: &str, name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/hooks")
            .join(kind)
            .join(format!("{name}.json"));
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    #[test]
    fn every_claude_fixture_maps_to_the_event_the_state_machine_names() {
        let cases = [
            ("session_start", AgentEvent::SessionStart),
            ("user_prompt_submit", AgentEvent::UserPromptSubmit),
            ("pre_tool_use", AgentEvent::PreToolUse),
            ("post_tool_use", AgentEvent::PostToolUse),
            ("post_tool_use_failure", AgentEvent::PostToolUse),
            ("notification", AgentEvent::Notification),
            ("pre_compact", AgentEvent::PreCompact),
            ("post_compact", AgentEvent::PostCompact),
            ("stop", AgentEvent::Stop),
            ("stop_failure", AgentEvent::Stop),
            ("session_end", AgentEvent::SessionEnd),
        ];
        assert_eq!(
            cases.len(),
            EVENTS_CLAUDE.len(),
            "one fixture per installed event"
        );
        for (name, expected) in cases {
            let r = parse(AgentKind::Claude, &fixture("claude", name)).unwrap();
            assert_eq!(r.event, Some(expected), "{name}");
            assert_eq!(
                r.session_id.as_deref(),
                Some("3f6a1c22-8d4e-4b90-9c7f-2a1b5e6d0f31"),
                "{name}"
            );
            assert_eq!(
                r.cwd,
                Some(PathBuf::from("/Users/pranav/projects/domux")),
                "{name}"
            );
            assert!(
                r.transcript_path
                    .as_ref()
                    .unwrap()
                    .ends_with("3f6a1c22-8d4e-4b90-9c7f-2a1b5e6d0f31.jsonl"),
                "{name}"
            );
        }
    }

    #[test]
    fn a_claude_notification_carries_its_message_as_the_reason() {
        let r = parse(AgentKind::Claude, &fixture("claude", "notification")).unwrap();
        assert_eq!(
            r.reason.as_deref(),
            Some("Claude needs your permission to use Bash")
        );
        let r = parse(AgentKind::Claude, &fixture("claude", "stop")).unwrap();
        assert_eq!(r.reason, None, "only a notification has a reason");
    }

    /// Claude Code sends a notification for more than a question, and the dot is drawn only
    /// while an agent is waiting on you (decision record 0030). So only the types on which
    /// Claude has stopped for you become the waiting event; every other type, including one
    /// this list has never heard of, changes nothing (decision record 0037).
    #[test]
    fn only_a_notification_that_stops_for_you_is_the_waiting_event() {
        let waits = [
            "permission_prompt",
            "idle_prompt",
            "elicitation_dialog",
            "elicitation_url_dialog",
            "agent_needs_input",
        ];
        let does_not = [
            "auth_success",
            "elicitation_complete",
            "elicitation_response",
            "agent_completed",
            "quota_auto_resume_fired",
            "quota_auto_resume_stale",
            "quota_auto_resume_disabled",
            "a_type_from_a_later_release",
        ];
        let payload = |t: &str| {
            format!(
                r#"{{"hook_event_name":"Notification","session_id":"s","notification_type":"{t}","message":"m"}}"#
            )
        };
        for t in waits {
            let r = parse(AgentKind::Claude, &payload(t)).unwrap();
            assert_eq!(r.event, Some(AgentEvent::Notification), "{t}");
            assert_eq!(r.reason.as_deref(), Some("m"), "{t}");
        }
        for t in does_not {
            let r = parse(AgentKind::Claude, &payload(t)).unwrap();
            assert_eq!(r.event, None, "{t}");
            assert_eq!(r.reason, None, "{t}: not waiting, so no reason");
        }
    }

    /// A payload with no `notification_type` comes from a Claude Code that sent a notification
    /// for a permission prompt or an idle prompt and nothing else, so it waits.
    #[test]
    fn a_notification_without_a_type_is_the_waiting_event() {
        let r = parse(
            AgentKind::Claude,
            r#"{"hook_event_name":"Notification","session_id":"s","message":"m"}"#,
        )
        .unwrap();
        assert_eq!(r.event, Some(AgentEvent::Notification));
        assert_eq!(r.reason.as_deref(), Some("m"));
    }

    #[test]
    fn a_codex_permission_request_is_the_waiting_event() {
        let r = parse(AgentKind::Codex, &fixture("codex", "permission_request")).unwrap();
        assert_eq!(r.event, Some(AgentEvent::Notification));
        assert_eq!(r.reason.as_deref(), Some("Codex wants to run `git push`"));
        assert_eq!(
            r.session_id.as_deref(),
            Some("0199c6de-4f0a-7b31-9a2c-51d0e6b8a774")
        );
        assert_eq!(
            r.transcript_path, None,
            "this fixture carries no transcript_path"
        );
    }

    #[test]
    fn every_codex_fixture_maps_to_the_event_the_state_machine_names() {
        let cases = [
            ("session_start", AgentEvent::SessionStart),
            ("user_prompt_submit", AgentEvent::UserPromptSubmit),
            ("pre_tool_use", AgentEvent::PreToolUse),
            ("post_tool_use", AgentEvent::PostToolUse),
            ("permission_request", AgentEvent::Notification),
            ("stop", AgentEvent::Stop),
            ("session_end", AgentEvent::SessionEnd),
        ];
        assert_eq!(
            cases.len(),
            EVENTS_CODEX.len(),
            "one fixture per installed event"
        );
        for (name, expected) in cases {
            let r = parse(AgentKind::Codex, &fixture("codex", name)).unwrap();
            assert_eq!(r.event, Some(expected), "{name}");
            assert_eq!(
                r.session_id.as_deref(),
                Some("0199c6de-4f0a-7b31-9a2c-51d0e6b8a774"),
                "{name}"
            );
            assert_eq!(
                r.cwd,
                Some(PathBuf::from("/Users/pranav/projects/audrey-app")),
                "{name}"
            );
        }
    }

    /// Codex's hooks name the rollout `transcript_path`, as Claude's do, and that is the name
    /// read first. `rollout_path` stands in when a payload carries no `transcript_path`, and a
    /// payload carrying both is read by `transcript_path`.
    #[test]
    fn codex_reads_the_transcript_path_from_transcript_path_then_rollout_path() {
        let rollout = "/Users/pranav/.codex/sessions/2026/09/14/rollout-t-1.jsonl";
        for field in ["transcript_path", "rollout_path"] {
            let text = format!(
                "{{\"hook_event_name\":\"Stop\",\"session_id\":\"t-1\",\"{field}\":\"{rollout}\"}}"
            );
            assert_eq!(
                parse(AgentKind::Codex, &text).unwrap().transcript_path,
                Some(PathBuf::from(rollout)),
                "{field}"
            );
        }
        let both = format!(
            "{{\"hook_event_name\":\"Stop\",\"session_id\":\"t-1\",\"transcript_path\":\"{rollout}\",\"rollout_path\":\"/elsewhere.jsonl\"}}"
        );
        assert_eq!(
            parse(AgentKind::Codex, &both).unwrap().transcript_path,
            Some(PathBuf::from(rollout)),
            "transcript_path wins over rollout_path"
        );
        let r = parse(
            AgentKind::Codex,
            r#"{"hook_event_name":"Stop","session_id":"t-1"}"#,
        )
        .unwrap();
        assert_eq!(
            r.transcript_path, None,
            "absent when the payload names neither"
        );
    }

    #[test]
    fn codex_reads_the_session_under_any_of_the_three_names_it_may_use() {
        for field in ["session_id", "thread_id", "conversation_id"] {
            let text = format!("{{\"hook_event_name\": \"Stop\", \"{field}\": \"t-1\"}}");
            assert_eq!(
                parse(AgentKind::Codex, &text)
                    .unwrap()
                    .session_id
                    .as_deref(),
                Some("t-1"),
                "{field}"
            );
        }
    }

    #[test]
    fn the_opencode_plugin_events_map_onto_the_state_machine() {
        let cases = [
            ("session_start", Some(AgentEvent::SessionStart)),
            ("tool_before", Some(AgentEvent::PreToolUse)),
            ("tool_after", Some(AgentEvent::PostToolUse)),
            ("message_updated", Some(AgentEvent::UserPromptSubmit)),
            ("permission_asked", Some(AgentEvent::Notification)),
            ("permission_replied", Some(AgentEvent::PostToolUse)),
            ("session_idle", Some(AgentEvent::Stop)),
            ("session_error", Some(AgentEvent::Stop)),
            ("session_deleted", Some(AgentEvent::SessionEnd)),
        ];
        assert_eq!(
            cases.len(),
            EVENTS_OPENCODE.len(),
            "one fixture per event the plugin emits"
        );
        for (name, expected) in cases {
            assert_eq!(
                parse(AgentKind::Opencode, &fixture("opencode", name))
                    .unwrap()
                    .event,
                expected,
                "{name}"
            );
        }
    }

    /// A permission request is what an OpenCode reason is for, and the plugin is what has to
    /// send one: `string` answers absent for a value that is not a string, so a `message` that
    /// arrives as an object leaves the record with no reason at all. Nothing renders `reason`
    /// in M3, so this is the pin that says what the plugin owes the adapter.
    #[test]
    fn an_opencode_permission_request_carries_its_message_as_the_reason() {
        let r = parse(
            AgentKind::Opencode,
            &fixture("opencode", "permission_asked"),
        )
        .unwrap();
        assert_eq!(
            r.reason.as_deref(),
            Some("opencode wants to edit src/auth.ts")
        );
        let r = parse(AgentKind::Opencode, &fixture("opencode", "session_idle")).unwrap();
        assert_eq!(r.reason, None, "only a permission request has a reason");
        let r = parse(
            AgentKind::Opencode,
            r#"{"hook_event_name":"permission.asked","session_id":"s","message":{"title":"edit"}}"#,
        )
        .unwrap();
        assert_eq!(
            r.reason, None,
            "a message that is not a string is absent, which is why the plugin sends text"
        );
    }

    #[test]
    fn an_event_domux_does_not_track_parses_with_no_event_and_no_error() {
        let r = parse(
            AgentKind::Claude,
            r#"{"hook_event_name": "SubagentStop", "session_id": "s"}"#,
        )
        .unwrap();
        assert_eq!(r.event, None);
        assert_eq!(r.session_id.as_deref(), Some("s"));
    }

    #[test]
    fn a_payload_that_is_not_json_names_the_kind_and_the_first_line() {
        let err = parse(AgentKind::Claude, "not json at all").unwrap_err();
        assert_eq!(
            err.to_string(),
            "the claude hook payload is not JSON: expected ident at line 1 column 2"
        );
        let err = parse(AgentKind::Claude, "[]").unwrap_err();
        assert_eq!(
            err.to_string(),
            "the claude hook payload is not a JSON object"
        );
    }

    #[test]
    fn an_empty_transcript_path_or_cwd_is_absent_not_empty() {
        let r = parse(
            AgentKind::Claude,
            r#"{"hook_event_name":"Stop","transcript_path":"","cwd":""}"#,
        )
        .unwrap();
        assert_eq!(r.transcript_path, None);
        assert_eq!(r.cwd, None);
    }
}
