# 0077: A workspace no longer makes a worktree

**Date:** 2026-12-14
**Status:** Accepted. Replaces the slots of the architecture spec and the subject of 0007.
Retires `workspace.clear`, `.domux/worktree.conf` and `[worktrees] base`.
**Decision:** domux makes no worktrees. `workspace.create`, `n` in the Navigator, makes an
empty workspace in the project's own directory, with the handle `untitled`, then `untitled-2`
and on. The agent makes the worktree, and the workspace takes it on, once: when an agent in it
runs `domux workspace worktree <path>`, or, when no agent says so, when an agent's hook reports a
working directory inside a worktree of the project. Taking it on sets the workspace's path to the
worktree and its name to the worktree's branch. `workspace.delete` removes the workspace and
never touches git. The agent learns the commands from the context domux gives it at
`SessionStart`.

## Context

A slot was a worktree and a branch that domux made, under `.domux/worktrees/workspace-N`. The
agents make worktrees of their own: Claude Code makes them under `.claude/worktrees/` and moves
into them, and an agent can run `git worktree add` from a Bash tool. So a slot and the agent's
worktree disagreed: the workspace row said one branch while the agent committed to another, and
0061 added a tail to the switcher row to say so. A workspace made for new work gave the agent a
worktree it did not use.

The author wanted to start new work the way they already do, in a tab of its own, and let the
agent decide where the work lives. The hierarchy is projects, workspaces, tabs, panes, agents. A
workspace is where a piece of work lives on screen; the worktree is the agent's.

## The agent says, and domux keeps the rules

The agent knows when it starts work in a worktree and what the work is. domux guessing it from
file paths or from `git worktree list` would be reading the agent's mind from outside. So the
context domux prints at `SessionStart` tells the agent which workspace it is in and gives it two
commands:

- `domux workspace worktree <path>` ties the caller's workspace to that worktree.
- `domux workspace name <name>` names the workspace. It is the command a person runs too.

Both find the workspace the way `workspace name` already does, from the pane the command runs
in, so an agent can only change its own workspace. The server keeps the rules, and refuses in a
sentence that says why:

- `main` is the project's own checkout and never takes on a worktree.
- A workspace takes on a worktree once. A second call, or a call on a workspace that already has
  one, is refused.
- The path must be a worktree of the project, as `git worktree list` says, and not its main
  checkout.
- A name already set is kept. Taking on a worktree names the workspace after its branch only when
  it has no name. A detached worktree gives the folder's name.

## The fallback

An agent that does not run the command still has its working directory in every hook. When an
`agent.report` says the agent works in a worktree of the project, and its workspace could take
one on, the workspace takes it on. Claude Code's own `--worktree` and `EnterWorktree` are seen
this way. A worktree that an agent makes and never moves into, such as one made to read files
from another branch, is not taken on, which is right: the work does not live there. The author
accepted that an agent that ignores the context and works by full paths leaves its workspace
`untitled`, and `r` names it.

## What changes

- **Keys in the Navigator:** `n` makes a workspace, `r` names the workspace under the cursor and
  `R` its project. `c` makes nothing. The leader table is unchanged, so leader `n` still clears
  a workspace's name.
- **Panes:** a new pane in a workspace opens in its path, which is the worktree once it has one.
  Panes already open stay where they are.
- **The row:** line 1 is the name. Line 2 is the branch and pull request as before, without the
  branch when it equals the name. An untitled workspace draws `◌ untitled` in `faint_text`, and
  while it works in the project's own directory it has no line 2: the branch there is `main`'s,
  so it reads no branch fact.
- **Two agents in one workspace:** the first worktree wins. An agent that works in another has the
  0061 tail in the switcher.
- **Deleting:** `D` removes the workspace and its tabs. A worktree and its branch stay on disk,
  for the agent or for git to remove. The confirmation says so.
- **Folder projects:** `n` works, and their workspaces never take on a worktree.
- **Carried over:** a `workspace-N` slot in a state file stays as it is, with its worktree. It is
  never made new, and deleting it now leaves its worktree on disk too. `project.add` still
  registers the `workspace-N` worktrees it finds under `.domux/worktrees`.
- **Machines:** `workspace.worktree` runs on the machine that holds the workspace, behind a link
  capability, so an older machine refuses it through `Links::lacks`.
- **Versions:** an `untitled` handle is a new shape in `state.json`, so the schema goes to 8
  with a rung that changes nothing, and an older build refuses the file by its version rather
  than setting it aside as corrupt. The link keeps `LINK_VERSION`: a newer machine with an
  `untitled` workspace is read by an older local server, which drops that one project from its
  tree, as it drops any project it cannot read, until it is upgraded. `PROTOCOL_VERSION` and
  `HANDOFF_FORMAT` do not change: neither carries a workspace.
- **Retired:** `workspace.clear` and its key and confirmation, `.domux/worktree.conf` with its
  `link`, `copy` and `run` lines, and `[worktrees] base`. A config file that still sets
  `base` gets a warning, not an error. Claude Code's `.worktreeinclude` is where an agent's
  worktree gets its untracked files now.

## Alternatives

- **domux keeps making worktrees, and the agent is told to use them.** Two makers of worktrees
  for one piece of work. Claude Code does not move into a worktree it did not make.
- **domux takes on a worktree when it sees one made.** The real case it would get wrong: an agent
  ran `git worktree add /tmp/row-ready-design` to read design files and worked in the main
  checkout.
- **domux reads the paths an agent's edit tools write.** It would work for Claude's Edit and
  Write, but not for Bash, and it is the agent's knowledge read from outside.
- **A separate "session" over the workspace.** "Session" is the agent's word already: session id
  and session name.
