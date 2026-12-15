# 0078: An agent can name its own session

**Date:** 2026-12-15
**Status:** Accepted. Amends 0049, which gave domux no rename of its own.
**Decision:** `domux agent name <name>`, over `agent.rename`, names the session in the pane it runs
in, and only when that session has no name. The `SessionStart` context asks the agent to run it, and
so does the hook of every Claude prompt while the session has no name. The
row shows the name at once, and the next prompt's hook hands the name to Claude Code as the session's
own title.

## Context

A row under a workspace said `claude` until someone typed `/rename` in the session, so several
agents side by side could not be told apart in the Navigator. The agent knows what the work is
soon after its first prompt, but it cannot run `/rename`, and Claude Code has no command that
renames a running session from outside.

0049 refused a rename in domux because two names could disagree and the row would have to choose
one. These rules answer that.

## Rules

- **Only a session with no name is named.** `agent.rename` refuses a session that has one and says
  what it is, so an agent never replaces the name you gave.
- **The agent's own name wins.** A name read from the transcript or from Codex's index, or a
  `session_title` in a hook payload, replaces the one `agent.rename` gave.
- **Claude is told once.** `name_untold` on the record says the name has not been handed over. The
  answer to the next `UserPromptSubmit` carries it as `session_title`, and `agent report` prints it
  as `hookSpecificOutput.sessionTitle`, which Claude Code applies as it does a `/rename`. If that
  answer is lost, the row keeps its name and Claude's session stays untitled.
- **Claude's title comes one prompt late.** Claude Code takes a title from `SessionStart` and
  `UserPromptSubmit` only, and the name is made after the first prompt. The row does not wait.
- **Codex and OpenCode are not told.** Neither takes a title from a hook, so the name is
  domux's alone until a Codex `/rename` replaces it.
- **A prompt asks again.** In a live check, Claude Code read the note at `SessionStart`, did the
  work and never named the session: the note comes before there is any work to name. So for Claude
  the hook of each prompt adds one instruction until there is a name. A conditional wording ("if
  this prompt says what the work is") was followed in one run and skipped in the next; the direct
  one was followed in four runs of four, on Haiku. Codex gets the start note only.
- **The context asks only while there is no name.** A resumed session that has a title sends it in
  its `SessionStart` payload, so it is not asked.
- **On a machine, the machine names it.** The call is forwarded behind the `agent.rename`
  capability, because the record and the hook are there.

The record's new field defaults to false, so the handover is unchanged and `HANDOFF_FORMAT` stays.

## Alternatives

- **Type `/rename` into the pane.** It would mix with whatever you are typing there.
- **Write a `custom-title` line to the transcript.** The file is Claude Code's, and domux only reads
  it.
- **Name the session from its first prompt.** It needs no agent, but a prompt's first words are a
  poor name, and often the same for several agents.
