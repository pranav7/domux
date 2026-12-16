# Repository guidelines for domux V2

Rust workspace, five crates under `crates/`:

- `domux-term`: the `Emulator` trait and `GhosttyEmulator`, its one implementation. There is no second emulator and no cargo feature to select. Read `docs/decisions/0001-terminal-emulator.md` and `docs/decisions/0002-ghostty-source-acquisition.md` before touching this crate.
- `domux-core`: pure model, layout, keymap, config, protocol and state types, and the theme model: roles, colour values, chains of themes and the readability guards. No IO, no tokio, no ratatui, no process spawning. Every rule here has a unit test.
- `domux-server`: the core task, panes, rendering, socket, persistence. `src/testing.rs` is the harness every interface test uses.
- `domux-client`: the thin client: raw mode, capabilities, keys out, frames in, clipboard, the attach batch that asks the terminal for its colours, the desktop check and the Omarchy watch.
- `domux`: the `domux` binary. One file per API namespace under `src/cli/`.

The M0 pane spike is gone. M1 lifted its PTY, input and render code into `domux-server` and deleted `crates/m0-spike`; `docs/milestones/m1.md` records what M1 shipped.

## Build and test

- `cargo build --workspace` fetches two pinned inputs on the first build and caches both under `~/.cache/domux`: the Ghostty source, cloned at the commit in `vendor/ghostty-pin.toml`, and the Zig that builds it, from `vendor/zig-pin.toml`. `DOMUX_GHOSTTY_SOURCE_DIR` and `DOMUX_ZIG` point at local copies.
- A cold build can fail while Zig fetches Ghostty's dependencies: `deps.files.ghostty.org` returns `TlsInitializationFailed` intermittently on some networks. The fetch pass already runs with `-j1`; rerun the build. Decision 0002 records the details.
- `crates/domux-term/scripts/bump-ghostty.sh <commit>` is the only thing that edits `vendor/ghostty-pin.toml`. It regenerates the bindings and runs the suite.
- `cargo test --workspace` runs everything. Interface tests live in `crates/domux-server/tests/` and assert on frames: a failing test prints the screen as `|...|` rows with a styles list.
- `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --all --check` must pass before a commit. CI runs `cargo fmt --all --check`, `cargo build --workspace --locked`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace --locked`, in that order.
- `UPDATE_GOLDEN=1 cargo test -p domux-term --test golden` rewrites the golden files. Read the diff against the fixture's intent before committing it: a golden that changed because the emulator changed is the point, and one that changed because a test was loosened is a defect being recorded as correct.
- `crates/domux-term/scripts/ghostty-src.sh` prints the Ghostty tree the build resolved. `build.rs` exports the same path as `DOMUX_GHOSTTY_SRC`, and `tests/header_fingerprint.rs` and `tests/zig_pin.rs` read it, so the bindings are always checked against the headers that were actually compiled.
- `cargo run -p domux -- api schema` prints the control API schema.
- The shell half has its own suites, all POSIX sh: `sh tests/license/run.sh`, `sh tests/release/run.sh` and `sh tests/install/run.sh` (and the same under `TEST_SHELL=bash`). `shellcheck -s sh install.sh scripts/release/*.sh scripts/dev/*.sh tests/lib/assert.sh tests/license/run.sh tests/release/run.sh tests/install/run.sh tests/install/fakebin/*` must pass too, the same list `.github/workflows/ci.yml` gives it: leave out `tests/lib/assert.sh` and shellcheck exits 1 on the files that source it. CI runs all of it on macOS and Ubuntu.
- The Neovim plugin has its own suite: `nvim --headless -l tests/nvim/run.lua`, with Neovim 0.10 or later. It needs no build. It serves a fake control API, and `tests/nvim/requests.jsonl`, which a `domux-core` test parses, keeps that fake honest. CI runs it on macOS and Ubuntu against Neovim 0.10.4 and 0.11.6.
- `cargo about generate --fail -o /dev/null about.hbs` checks that every compiled crate's license is in `about.toml`. Install it with `cargo install cargo-about --version 0.9.2 --locked --features cli`; without `--features cli` nothing is installed.
- Releases: a `v*` tag runs `.github/workflows/release.yml`, which builds four archives with `scripts/release/build-archive.sh`, smoke-tests each on its own platform, verifies `SHA256SUMS`, and publishes the GitHub release with the `CHANGELOG.md` section for that version. The tag must equal `[workspace.package].version`. Versions stay low: the releases start at 0.1.0, and the next one is the next patch unless the author asks for another. A `CHANGELOG.md` section opens with a one-line summary, which domux.dev shows beside the newest version. `gh workflow run release.yml -f version=<x.y.z>` runs everything except the publish. Read `docs/decisions/0039`, `0048` and `docs/milestones/m5.md` before changing any of it.
- `site/` is domux.dev. `.github/workflows/pages.yml` publishes it with `install.sh` at `/install.sh` on every push to `main` that changes either, so the install command is `curl -fsSL https://domux.dev/install.sh | sh`. The page is one HTML file with no build step. Decision `0047` records why.
- Run `domux` only in its own Ghostty tab, never inside tmux. `~/bin/domux` points at `~/.local/share/domux/bin/domux`, a copy that `deploy.sh` makes, so `cargo clean` never removes the installed binary. V1, the Go version, is the `v1` branch and is never built or run from here.
- `scripts/dev/deploy.sh` runs the latest build without ending a pane: it fast-forwards the checkout (`--no-pull` builds it as it is), builds release, copies it to `~/.local/share/domux/bin/domux`, links `~/.local/bin/domux` and `~/bin/domux` to that copy, and runs `domux server upgrade`. It is safe to run from inside a pane.

## Upgrades

`domux server upgrade` replaces the running server with the binary that ran it, by `exec` in the
same process, and every pane keeps running. `docs/decisions/0046` records the design; read it
before changing any of this.

- What crosses is the handover in `handoff/` under the state directory: each pane's master
  descriptor and process id, each pane's screen as a Ghostty snapshot, the agent records with
  their process ids, and the listening socket. `state.json` carries the structure, as at any start.
- `upgrade::HANDOFF_FORMAT` names the handover's shape. A change an older build cannot read bumps
  it, and a server refuses to hand over to a binary that reads another format.
- A pane's PTY is `pane::UnixPty` whether it was spawned or adopted. Its reader stops only between
  two reads, so a byte is either sent to the core or still in the PTY.
- An upgrade never ends a pane for want of something it could do without: a screen that cannot be
  restored gives an empty screen and a resize, and records that cannot be read are dropped.
- A client detached with `SERVER_UPGRADING` replaces itself with `<argv[0]> attach --after-upgrade`.
- `Harness::upgrade` runs the whole handover in the test process with `FakeExec`; only the exec is
  left out. `crates/domux/tests/upgrade.rs` runs the real one.

## Agents

M3 added the agent records. `docs/milestones/m3.md` says what shipped and what is still open, and `docs/decisions/0017`, `0019` and `0020` record the choices the code does not explain on its own. `0026` and `0027` record what MUX-18 to MUX-23 changed about the boxes and the transcript reader, and **`0030` replaces a good deal of both**: it combines the two boxes into the Navigator and takes resume, dismiss and the exited record away. Read it first, then `0033`, which gives `leader a` back: the agents overlay opens in either layout. `0034` then replaces the recap half of `0027`. `0018` is retired with the record it was about.

- One record per AI coding session. `domux_core::model::agent` holds the record and `transition`, a pure function of (state, event), table-tested over every pair. Never add a state or an event without extending that table: a state is a row, an event is a column in every row.
- Two sources write records: hooks, through `agent.report`, and the observer, in `agents::observer`. The observer does three things and only three: it creates an `unknown` record, it binds a process id to a record a hook made, and it ends a record whose own process is gone. It never sets a state, and `transition` says so: `(s, Observed) => s`.
- **A record ends when its session ends, and there is no exited state.** `transition` answers `Option`, where `None` is the record ending, which is what `SessionEnd` and `ProcessGone` mean from every state. Nothing resumes an agent and nothing dismisses one.
- Only `SessionStart` makes a record from a hook. Every other hook that finds none is a message from a session domux is not tracking, and inventing a record for one leaves a row nothing can take away.
- So a record exists whether or not the hooks are installed, and the end is seen either way, but **a lost hook is not made good later**. A `Stop` that never arrives leaves the row `working` with a turning glyph until the row goes quiet, ten minutes later, and the state it goes to is `unknown` rather than the `idle` the lost hook would have set (`0058`). A row on `working` for minutes, or on `unknown` in the middle of a turn, is what hook loss looks like; go and look rather than waiting.
- **A turn that died is a turn that ended.** Claude Code sends `StopFailure` in place of `Stop` when a turn dies on an API error, and `hooks::parse_claude` reads both as `Stop`, so the row goes idle and the error is not kept as a reason (`0057`). A turn cancelled before its request goes out sends no hook at all, and there is no such event to install.
- **A row nothing reports on goes quiet.** `working` and `compacting` are the two states only a hook can leave, so a record whose transcript has not been written for `quiet::AFTER`, ten minutes, moves to `unknown` on the tick (`0058`, `AgentEvent::Quiet`, `agents::quiet`). The transcript's modification time is the evidence and the last hook is not: a turn that calls no tool sends no hook while it writes the whole time. Ten minutes is measured against the longest real in-turn silence in the author's own transcripts, 191 seconds. `waiting` stands however long it takes, a record with no transcript never goes quiet, and the next hook takes the row back. **A tool that runs is not silence**: the record counts tool calls from `PreToolUse` to `PostToolUse` or `PostToolUseFailure` in `open_tools`, and a record with one open never goes quiet, however long the tool takes (`0075`).
- **A nested agent is not the pane's agent.** An agent that another agent started, such as a worker run from a Bash tool, inherits the pane and reports from it. `agent.report` walks up from the process on the other end of the socket, and a hook with two agents above it, counted below the server, changes no record (`0045`, `agents::nested`). Without that check, the two sessions trade the row on every hook.
- **A running agent keeps its pane.** That walk needs the worker's tree to still pass the agent that started it, and a worker the shell that ran it left behind, or a session on a daemon of its own, has no such tree. So the same walk is read a second way: a hook that would take the pane from a record whose own process is alive, and that did not run under that process, changes no record (`0055`, `nested::runs_under`). A session id that changed under a process that did not, which is what `/clear` does, still takes the pane, because its hook ran under the record's process.
- **The agent in front of a pane can be behind a wrapper.** A version manager's shim, an npm launcher or a script of your own stays in front while the agent runs in its group, so the observer asks the process in front first and the rest of its group after, nearest first, and the record holds the agent's own process (`0056`, `agents::front`). A process that left the group, which is what a session on a daemon of its own has done, is not in the pane.
- An agent nobody reports on is `unknown`, never `idle`. A recap that did not arrive is absent. A session name is absent until the agent, you or `agent.rename` sets one. A working word is never shown for a state other than `working`.
- A record ends when its own process id goes away, or when its pane goes away. Never because the foreground changed: an agent running a tool puts that tool in front, and the tool can itself be an agent.
- `unseen` turns on at every arrival at waiting, and when an agent goes from working to idle, which is what `agent::attention` answers. It clears when the agent's pane is focused, when input reaches that pane, and when a tab is selected onto that pane, and on nothing else. Reading the records does not clear it. It reddens the dot, brightens a recap in the switcher, and lifts a row in `sorted_agents` (`0052`).
- **A dot is drawn only while an agent is waiting on you, it is `◉`, and it sits one cell after the name**, in the column the glyph takes (`0042`). **Its colour is whether you have looked**: red (`waiting_dot`) until you open the agent's pane, grey (`waiting_dot_seen`) after, under both built-in themes and any theme that keeps those two roles red and grey (`0052`). The dot itself stands until the agent is answered, so a row never falls silent while its agent is blocked. Working says itself with the turning star and the word, and compacting with a still `↓` whose colour breathes and its own word (`0050`), or either with the glyph alone in the sidebar's two forms (`0038`); idle and unknown draw nothing. The top bar draws no agent count. What turns `waiting` on is a Claude notification that stops for you: `0037` lists the five types, and any other type changes nothing.
- The working word wears a **band**, a bright wave that runs along it and back, carried over from V1 (`render::shimmer` and `theme::Shimmer`). One counter drives it, the glyph and the compacting arrow's breath: the band moves every tick, 70 ms since `0038`, the glyph turns every second one, and the arrow breathes once every 28 (`render::shimmer::breath` and `theme::Breath`). Read `docs/decisions/0032` before changing either rate, `0050` before changing the breath, and `0019` for why the ticker never stops.
- **Every agent row says where its pane sits in its tab** with a pane mark one cell before the name, after the `└` corner where the row has one: `■` for the whole tab, `◧` and `◨` for the two halves side by side, `⬒` and `⬓` for the two halves one above the other, and `◫` for every pane of a tab with three or more (`0076`, `LayoutNode::mark_of`). It comes from the layout, not the zoom, and a record whose pane is in no tab draws a blank cell. It is `dim_text`, and `accent` on the other agent of the tab whose focused pane holds an agent, which each client decides for its own focused pane (`AgentsView::for_client`).
- The row grammar lives in one place, `render::agents_box`, and the Navigator draws it through `one_row` rather than writing a second one. The sidebar's row is one line; the switcher's draws the same line and adds the recap, and, for an agent working in a worktree of its own, that worktree's branch and pull request (`0061`). Only the agents overlay draws the working word. It names the pane after the tab too; decision 0035 records why.
- **Nothing reorders the Navigator.** Projects are alphabetical, workspaces keep their order, and agents sit under their workspace in the order they started, so no row moves while a state changes. `Model::sorted_agents` keeps its attention order for `agent.list` and `peek`.
- **Two surfaces, two questions.** The Navigator says where an agent is and never reorders. The agents overlay, under `leader a` in either layout, says which agent wants you: the agents alone, under a header per project, in `Model::sorted_agents` order. `0033` records it as an experiment the author is running, so weigh it on which surface gets opened.
- **A recap is an entry the agent wrote as a recap**, an `away_summary` or a `/recap`, and never the last thing the agent happened to say. The last one stands until the agent writes another. Claude's session name is the transcript's last `custom-title`. `0034` records all of it and replaces the recap half of `0027`.
- **A Codex session name is the newest line for its session id in `session_index.jsonl`**, which Codex's `/rename` appends to in the Codex home. The home is found from the rollout path the hooks send as `transcript_path`, never from the environment, and a blank name is skipped. Each manifest's `NameSource` says where its kind's name comes from. `0049` records why the index and not the rollout or Codex's database.
- **An agent names its own session, once.** `domux agent name <name>` (`agent.rename`) names the session in its pane only when it has no name, and the `SessionStart` context asks for it, as the hook of each Claude prompt does until it has one. The agent's own name always replaces it. Claude is handed the name as `sessionTitle` by the next `UserPromptSubmit` hook, through `Agent.name_untold`; Codex and OpenCode are not told (`0078`).
- **Nothing but the tick reads a transcript.** The recap lands minutes after the hook that ends the turn, so `agent.report` reads no file and `recap::poll` asks once a second. `session_index::poll` asks for Codex's names on the same tick. A read takes only the bytes the agent appended (`agents::tail`), so the cost does not follow the size of the file.
- Installers preview by default. `--apply` backs up the file it patches, writes `path.tmp` and renames, and is idempotent. Never run `--apply` against `~/.claude`, `~/.claude-bedrock` or `~/.codex` without the author saying so. The same goes for `install ghostty --apply` and the author's Ghostty config (`0066`).
- **An install follows the agent's configuration directory**: `CLAUDE_CONFIG_DIR` when it names one, `--dir` over that, `~/.claude` otherwise. `docs/decisions/0036` says why. A Bedrock session runs `claude` with that variable set, so it reads no file under `~/.claude`: hooks installed there leave its row on `unknown` for the whole session. `agents::install::plan` takes the directory and reads no environment.
- **A hook runs the binary that installed it**: `~/bin/domux` only when that path resolves to the running binary, and the running binary's own path otherwise. `docs/decisions/0040` says why. V1 installed itself at `~/bin/domux`, and a hook that runs V1 fails on every event with `unknown command "agent"`. `agents::install::hook_binary` takes both paths and reads no environment.

## Workspaces

Decision `0077` took worktrees out of domux's hands. Read it, then `0061` and `0065`, before
changing any of this.

- **domux makes no worktrees and removes none.** `workspace.create`, `n` in the Navigator,
  makes an empty workspace in the project's own directory, with the lowest free handle of
  `untitled`, `untitled-2` and on (`WorkspaceHandle::Untitled`). A key opens its tab.
  `workspace.delete`, `D`, removes the workspace and its tabs and never touches git, so a
  worktree and its branch stay on disk. A `workspace-N` slot in a state file is carried over and
  never made new. `workspace.clear`, `.domux/worktree.conf` and `[worktrees] base` are retired:
  a config file that still sets `base` gets a warning.
- **A workspace takes on a worktree once.** `domux workspace worktree <path>` names it from the
  pane the command runs in, as `workspace name` does. When no agent says so, an `agent.report`
  whose working directory is in a worktree of the project does (`workspace::offer_worktree`,
  once per directory). The rule is `Model::take_worktree` and `worktree::containing`, pure and
  unit-tested: never `main`, never a plain folder, never a second time, only a worktree of the
  project as `git worktree list` says and not its own checkout, and a name already set is
  kept. Otherwise the name becomes the branch, or the folder's name when detached. The git
  lookup is `CoreJob::ReadWorktrees`, off the core task.
- **Taking one on moves new panes, not old ones.** The workspace's path becomes the worktree,
  so a new pane opens there and the panes already open stay where they are. A workspace whose
  path is its project's root has no worktree (`Model::worktree_of`), and an untitled one there
  reads no branch fact, since the branch there is `main`'s.
- **The keys in the Navigator** are `n` to make, `r` to name the workspace under the cursor, `R`
  to name its project and `D` to delete. The leader table is unchanged, so `leader n` still
  clears a workspace's name.
- The `SessionStart` context tells the agent its workspace, whether it has a worktree and the
  two commands, and `domux whoami` ends with the workspace and its worktree.

## Stay awake

MUX-15 built it as a slice of M4, and `docs/decisions/0029` records the choices the code does
not explain on its own. Read it before changing any of them.

- The feature is **stay awake**, never "stay alive" and never the name of the program that
  implements it. `caffeinate` and `systemd-inhibit` appear in code and in one error each, and
  nowhere a reader meets in normal use.
- A child process holds the machine awake and dies with the server. `stay-awake.pid` beside
  the state file is how a server that crashed finds the hold it left; a process id is only
  adopted when it is both alive and still the program that was started.
- The dot at the right end of the top bar is the state, green for held and grey for not under
  both built-in themes and any theme that keeps `stay_awake_dot_on` green and
  `stay_awake_dot_off` grey (`0042`). It is drawn outside the right end's priority chain, so
  nothing the bar says takes it away.
- A toast says what changed. It is the surface M4's Notifier draws into, so it lives in
  `toast.rs` and `render/toast.rs` rather than in the stay awake code.
- Full mode is the lid. On Linux it is one more flag on the same child; on macOS it needs the
  launch daemon and the sudoers line that `stay-awake install --full` writes, and that command
  is the only thing in domux that ever asks for sudo. Never run it with `--apply` without the
  author saying so.

## Themes

MUX-38 draws the chrome from a theme. `docs/decisions/0042` records the choices the code does
not explain on its own, and `docs/themes.md` is what a theme's author reads. Read both before
changing any of it.

- Rendering reads roles, never colour constants. A new colour is a new role, with a decision
  record.
- Role names are public: a theme file writes them. Renaming or removing one needs a record.
- Under the `domux` theme every frame is the frame domux drew before themes, and no guard runs.
- A hex value a theme file writes is never moved. The guards move only colours read from the
  terminal's answers, and the built-in `domux` values, such as the kind colours, drawn on a
  ground read from them.
- The terminal is asked once, at attach, in one batch that a device attributes query ends. The
  client never reads the terminal's answers while a session runs.
- Live following is Omarchy's alone. The client watches `current/theme.name`, `colors.toml` and
  `ghostty.conf` under `~/.local/state/omarchy` for a change, reads the colours from `colors.toml`
  or `ghostty.conf` under `current/theme/`, and never writes there. Other terminals under `terminal` pick up a change at the next attach.
- `auto` is decided per client, from that client's desktop, and over ssh it is `domux`.

## Editors

MUX-45 added the Neovim plugin, and `docs/decisions/0054` records the choices the code does not
explain on its own. `docs/nvim.md` is what a user reads. Read both before changing either.

- The plugin lives at the repository root, in `plugin/domux.lua` and `lua/domux/`, so it changes
  in the same pull request as the API it calls. lazy.nvim installs it from this repository,
  pinned to a release.
- `plugin/domux.lua` claims and releases, and maps no key. The keys are the user's, through
  lazy.nvim's `keys` or `require("domux").setup()`.
- A program gets the passthrough keys by name, from `[keys.passthrough] commands`, or by a claim.
  A claim holds while its process is in the pane's foreground process group, checked at the key
  press. `nvim` and `vim` are not in the default list.
- A key pressed while a box has the keys is the box's, whatever the pane beside it runs.
- `focus.<dir>` with `pane` moves only while that pane has the keys, so a late move changes
  nothing.
- Every request the plugin sends is a line in `tests/nvim/requests.jsonl`. A new request is a new
  line, or the suite fails.

## Machines

A local server reaches a machine, the domux server on another computer, over ssh and shows its
projects in its own Navigator. `docs/decisions/0069` records the design, `0071` records why a
remote is now called a machine, and `docs/machines.md` is what a user reads.
Read them before changing any of it.

- The link is one command: `ssh -T -C -o ControlPath=none -o ServerAliveInterval=15 -o
  ServerAliveCountMax=3 -- <host> domux link`, where `domux` is the machine's recorded command
  (`~/.local/bin/domux` when that is the one that answered `machine add`). `--` keeps the host
  from being read as an option, and `Model::add_machine` refuses a command that starts with `-`
  or holds a control character. An attempt the server
  makes by itself sets `DOMUX_BACKGROUND_RECONNECT=1` in ssh's environment; one the user starts
  removes it and sets `DOMUX_USER_CONNECT=1`, which a ProxyCommand reads to wake a machine.
- `LINK_VERSION` and the capability list in the hello are how the link changes. It is its own
  number, apart from `PROTOCOL_VERSION`, and a change to the tree's shape is a change to the link.
- A forwarded call that an older machine cannot run needs a capability, a constant in
  `machine::wire` that `LINK_CAPABILITIES` lists once this build does what it names. The local
  server keeps each machine's hello in `LinkRuntime.hello`, and the router refuses such a call
  before it sends it, through `Links::lacks`, in a sentence that names the machine's version and
  the one to install (`0072`). `project.rename` is the first and `workspace.worktree` another
  (`0077`); `FakeLinkSpawner::route_saying` gives a test a machine that says another hello.
- A project's name is its own: `project.rename`, `domux project rename` and `R` in the Navigator
  set it on whichever machine holds the project, and a blank name gives back the folder's name
  (`Model::rename_project`, `0072`). The name box is `Overlay::NameProject`.
- The copy lives in the model: `Project.machine` and `Agent.machine` name the host, and the local
  mechanisms (the observer, quiet, recaps, session names, the process inspector, the handover)
  skip it. The tree a server serves leaves out its own copies.
- `api::forward` is the router: one arm per method and no catch-all, so a new method does not
  compile until it says where it runs. A change to a machine's object runs the machine's handler,
  never a local copy of it.
- The machine's emulator answers the program; the local emulator only draws, and its answers are
  dropped.
- The mark of a machine is the Nerd Font globe U+F0AC (`domux_core::machine::MACHINE_MARK`),
  one cell wide, in `dim_text`, then the host as plain text in `soft_text`, not bold, after one
  blank. The top bar draws it on no ground of its own. The Navigator and the switcher draw it on
  the chip, in the ground `machine_background` (`0073`).
- **The Navigator and the switcher draw a machine as a section** (`0072`, `0073`): this machine's
  projects first with no heading, then each machine in order of host. A section opens with the
  machine's row (`render::projects_box::machine_row`): the globe, a blank, the host and a blank on
  a chip in `machine_background`, left aligned, then a dashed rule `╌` in `Border` to the edge. A
  blank row follows, and then the machine's projects by name, in the same column as this
  machine's own, with no mark on their headers. A machine with no project keeps its row and,
  after a blank row, one keyless line, `domux project add devbox:<path>`, in `faint_text`. The
  chip starts in the blank cell the box keeps at its left edge, through `ListRow.lead`.
  `ListRow.machine_row` is how `filter_rows` keeps the machine's row, with the blank row under it,
  while any row under it is kept. `Model::projects_in_order` gives the same order, so the agent
  numbers (`0065`) follow it. With no machines, every frame is what it was.
- Everywhere else a machine's project is named on its own, it carries the mark after its name:
  the top bar, `peek` (`<globe> devbox`), `agent list` and the agents overlay, which orders by
  attention. A header too narrow for it drops the host first, then shortens the name, and drops
  the globe last (`render::projects_box::machine_label`, which the top bar uses too).
- A server that `domux link` starts runs `server run --no-seed` and registers nothing, because ssh
  runs `link` in a home directory nobody chose (`0072`). `ServerOptions.project_root` is `None`
  for it. A server an upgrade handed over to seeds nothing either: it is the same server going on.
  Only a server a person starts seeds the directory it starts in (`0010`).
- `project.add` takes `machine`, and the router sends the call to that machine's handler
  without the field (`0072`). The CLI reads `host:path` with scp's rule in `cli::on_machine`:
  a colon before any `/` names a host, and a relative path goes as `~/` and the path. The
  machine expands `~` and `~/...` against `CoreDeps.home`, the home of the user its server
  runs as; `~name` and a relative path are still refused (`api::project::full_path`). A `~`
  path needs the capability `project.add.home`; a full path goes to a 0.1.4 machine as it is.
- **An image pasted into an agent on a machine is uploaded** (`0074`). The client reads the local
  clipboard only while the server's `TakesImages` says a ctrl+v would reach a pane holding an
  agent on a machine, and only on ctrl+v, an empty paste (cmd+v) or a paste of image paths. The
  machine saves the images under `pasted/` and pastes their paths (`pasted::save`). Every other
  ctrl+v is the key, and a machine without `pane.paste_images` is refused through `Links::lacks`.
- `machine add` is the only thing that installs on a machine, and only after a yes. Never run it
  against the author's machines without the author saying so, and never run
  `scripts/dev/machine-check.sh` with a host other than `localhost` without the same.
- Tests use `FakeLinkSpawner` (in `machine::spawn`, behind `Harness::link_to`) or the fake ssh
  that `DOMUX_SSH` names in `crates/domux/tests/machine.rs`. No test runs ssh.

## Rules

- Work on `v2`, or on a milestone branch (`m1`, `m2`, `m3`) that merges into `v2` by pull request. Never commit to `main`, `master`, or `workspace-*`.
- The state directory is `~/.local/share/domux`, the config file `~/.config/domux/domux.toml` and the socket `domux.sock`; every such name comes from `domux_core::names` and `domux_core::paths`. `sessions/` under the state directory is V1's and is only ever read, by `import v1`. Nothing here writes under `~/.claude` or `~/.codex` except `install <kind> --apply`, and never without the author saying so. The cut-over of 2026-09-11 renamed all of these from `domux2`; `names::OLD_NAME` and `domux_server::migrate` are what carry a machine across it, and no other source spells the old name.
- No tmux. No Windows. The mouse is read: the wheel, a drag that selects, clicks on the
  chrome, and a click that opens the link under it. A program that asked for the mouse gets
  the buttons as well as the wheel. Read `docs/decisions/0014-the-mouse.md`,
  `docs/decisions/0024-a-click-opens-the-link-under-it.md`,
  `docs/decisions/0044-a-program-that-asked-for-the-mouse-gets-the-buttons.md` and
  `docs/decisions/0063-scrolling-while-a-drag-selects.md` before changing what any of them do.
- One implementation per operation: a key, a CLI subcommand and an API call reach the same handler in `domux_server::api`.
- One core task owns all mutable state. Atomic writes: `path.tmp`, then rename.
- Test names are `behavior_condition` in snake_case.
- Prose, comments, help and errors: no em dashes, sentence case, plain words, active voice, one term per concept. Use the words of `2026-09-05-domux-v2-domain-model.md` (outside this repository): screen, top bar, tab row, tab, pane, workpanel, sidebar, switcher, agents overlay, overlay, box, accent, focused region, cursor, fill, hint row, footer, prompt. For themes: theme, role, ground, answers. For agents: agent, kind, session id, session name, state, working word, band, glyph, unseen, dot (never any other word for it), recap, reason, hook, observer, manifest, Navigator, agent row, place. `resume`, `dismiss` and `exited` are retired words: decision record 0030 removed what they named. The Agents box is the box inside the agents overlay, and the sidebar's Agents box is the one that goes with `[navigator]`. Never "window" for the screen, "panel" for the sidebar, or "modal", "popup" or "dialog" for an overlay.
- Decisions that the specs left open are recorded under `docs/decisions/`; read them before changing the behaviour they describe. Each milestone's protocol and acceptance criteria are under `docs/milestones/`.
