# 0075: A row with a tool running does not go quiet

**Date:** 2026-12-14
**Status:** Accepted. Narrows decision record 0058. Adds one event to the ten the installer
writes for Claude, the way 0057 added `StopFailure`.
**Decision:** A record counts the tool calls its hooks say are running, in `Agent.open_tools`.
`PreToolUse` opens one, `PostToolUse` closes one, and `SessionStart`, `UserPromptSubmit` and
`Stop` set the count to zero. `agents::quiet::poll` passes over a record whose count is not
zero. The installer writes `PostToolUseFailure`, and `hooks::parse_claude` reads it as
`PostToolUse`.

## Context

The author's Navigator showed `row-ready-for-review-impl` on `unknown` while its agent was
working. The agent had called a tool that waited on `gh pr checks --watch`, which ran for more
than 20 minutes. The transcript's last write was at 14:57:57, the same moment as the
`PreToolUse` hook, and the row went quiet ten minutes later.

0058 measured the longest silence in a working transcript at 191 seconds, and chose ten minutes
from that. Those transcripts held no long tool calls. Claude Code writes the call to the
transcript, runs the tool, and writes nothing until the tool returns, so the file stands still
for as long as the tool runs. A long build, a test suite, a `--watch`, a wait on a background
task and a subagent in the foreground all do this. A subagent writes to its own transcript, not
the session's.

## The rule

The hooks already say when a tool runs. `PreToolUse` arrives before the call and `PostToolUse`
after it, and both reach the record. So the record keeps a count, and a record with a tool
running is not a record nothing reports on: the last hook said a tool started, and nothing has
said it ended.

It is a count and not a flag because an agent can run tools side by side. When one of two ends,
the other still runs.

Claude Code 2.1.346 sends `PostToolUseFailure` in place of `PostToolUse` when a tool fails or is
cancelled, with `is_interrupt` set for a cancel. Without it, a failed command would leave a tool
open for the rest of its turn. With it, every tool call that ends sends a hook.

`open_tools` is a pure function of (count, event) in `domux_core::model::agent`, table-tested
over every event, beside `transition`. It does not change the state machine: no new state, no new
event, no new column.

## What this leaves

- **A close that never arrives keeps the row working until the turn ends.** A lost
  `PostToolUse` leaves the count above zero, and the row cannot go quiet until `Stop`,
  `UserPromptSubmit` or `SessionStart` sets it back to zero. A turn cancelled during a tool
  sends `PostToolUseFailure` first, so this needs a hook that was lost, which 0019 already
  accepts as a cue to go and look.
- **An install carries the new event.** A settings file written by an earlier build has no
  `PostToolUseFailure` line, so a failed tool there keeps the count up until the turn ends. Run
  `domux install claude --apply` again to add it, as 0057 says for `StopFailure`.
- **The count crosses an upgrade.** It is a field on the record, with a default of zero, so the
  handover carries it and an older build that reads it ignores it. `HANDOFF_FORMAT` is
  unchanged.
- **A machine's copy does not carry it.** Quiet runs on the machine, whose own record has the
  count (0069).
- **Codex and OpenCode.** Codex sends `PreToolUse` and `PostToolUse` and is counted the same way.
  OpenCode sends no transcript path, so its records never go quiet, and its count does not matter.

## Alternatives

- **A longer threshold.** No length is long enough for a tool: a build or a watch can run for an
  hour. A longer wait would also make a stopped row lie for longer, which is what 0058 was built
  to stop.
- **Watch the agent's child processes.** A tool that is a shell command has a child process
  under the agent, but a wait on a background task, a subagent or an MCP call has none. The hooks
  cover all of them.
- **Track each tool by its `tool_use_id`.** It would ignore a close for a tool that never
  opened, but OpenCode's `permission.replied` has no id, and a count that cannot go below zero
  is enough for every case here.
