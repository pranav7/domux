# Changelog

Every release has a section here, newest first, in the [Keep a Changelog](https://keepachangelog.com/en/1.1.0/)
shape: a heading `## [<version>] - <date>` and, under it, `### Added`, `### Changed`, `### Fixed`
or `### Removed` as the release needs. The section opens with one line that says what the
release brings, a short list separated by commas in 50 characters or fewer, with no markdown and
no full stop, and a blank line after it; domux.dev shows that line beside the newest version. The
release pipeline reads this file: the section for the version being released becomes the release
notes, and a missing or empty section stops the release. Versions follow
[semantic versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- An agent can name its own session: `domux agent name <name>` names a session that has no name,
  and domux asks every new agent to run it, so a row says what the agent is doing rather than
  `claude`. Claude Code takes the same name as its session title on your next prompt. A name you
  give with `/rename` always wins.
- Pasting an image into an agent on a machine works as it does here: ctrl+v, cmd+v with only
  an image on the clipboard, or image files dragged onto the terminal. The machine saves the
  image under `pasted/` in its state directory and the agent is given its path. Both machines
  need this version.

### Fixed

- An agent whose tool runs for more than ten minutes, such as a long build or a
  `gh pr checks --watch`, stays on working rather than moving to unknown. Run
  `domux install claude --apply` again so that a tool that fails or is cancelled is seen to end.
- A click on a link in a Claude Code pane opens it. Claude Code opens links on a plain click in
  Ghostty only, and a pane now names its terminal Ghostty. Restart a Claude Code session that was
  already running.

## [0.1.5] - 2026-12-09

Machine rows, project names, ssh fixes

```sh
curl -fsSL https://domux.dev/install.sh | sh
```

After upgrading, run `domux server upgrade`: every pane keeps running, and until you do, a
server and a client from different versions refuse each other. To use a machine, install this
version on both machines.

### Added

- A project has a name of its own. `N` in the Navigator opens the name box on the project
  under the cursor, `domux project rename <project> <name>` names one from a shell, and an empty
  name gives the project back the name of its folder. A machine's project is renamed on the
  machine. The control API has `project.rename` and the event `project.renamed`. A machine on
  0.1.4 cannot rename a project, and the refusal names the version to install there.
- `domux project add devbox:~/code/app` registers a folder on the machine `devbox`, and
  `domux open` takes the same form. The path is read as `scp` reads it: a relative path is under
  the machine's home, and `devbox:` alone is the home. In the control API, `project.add` takes
  `machine`. A machine on 0.1.4 cannot read a path that starts with `~`, and the refusal names
  the version to install there; a full path works on it.
- A connect that you start sets `DOMUX_USER_CONNECT=1` in the environment of `ssh`, and a retry
  that domux makes by itself sets `DOMUX_BACKGROUND_RECONNECT=1`. A ProxyCommand can read them
  to wake a machine only for you. `domux` runs `ssh` with no terminal, so a ProxyCommand that
  checks for one has no way to tell domux from another program.

### Changed

- `project.add` reads `~` and `~/...` against the home of the user the server runs as. Before,
  it refused a path that starts with `~`. `~name` and a relative path are still refused.
- A remote is now called a machine, everywhere. `domux remote add`, `list`, `connect` and
  `remove` are `domux machine add`, `list`, `connect` and `remove`, with no `remote` alias.
  In the control API, the methods `remote.*` are `machine.*`, the events `remote.added`,
  `remote.removed`, `remote.updated` and `remote.state` are `machine.*`, and the `remote`
  field of projects and agent records is `machine`. A state file from 0.1.4 reads as before,
  and `domux server upgrade` from 0.1.4 keeps every pane. See `docs/machines.md`.
- While the Navigator has the focus, the hint row ends with `X remove`, the key that removes
  the project under the cursor.
- While the Navigator's cursor is on a row of a machine that is down, the hint row says
  `⏎ connect` in place of `⏎ open`, since Enter connects to the machine there.
- The Navigator and the switcher list your own projects first, then each machine's projects
  under a row that names the machine, in order of host. The row is a chip with the globe and
  the host, left aligned, and a dashed rule runs after it. The machine's projects start in the
  same column as your own and no longer carry the globe and the host. A machine with no project shows
  its row and the command that adds one. The agent numbers follow the new order. The top bar,
  `domux peek`, `domux agent list` and the agents overlay still mark a machine's project. A theme
  sets the chip's colour with the new role `machine_background`.

### Fixed

- When a machine could not be reached, the toast and `domux machine list` showed what `ssh` printed
  last, such as `Connection closed by UNKNOWN port 65535`, in place of the reason a ProxyCommand
  printed before it. A line that only says the connection ended no longer replaces a line that
  said why.
- The server that `domux link` starts on a machine registers nothing. Before, it registered
  the home directory `ssh` ran it in, which showed up as a project named after your user. A
  server that an upgrade hands over to does not register its directory either, so a server
  with no project still has none after `domux server upgrade`.
- A line `ssh` prints while a machine connects is no longer shown with the host twice, as in
  `devbox: devbox: starting`, when the line already starts with the host, or with the host
  without its user for a machine added as `you@devbox`.

## [0.1.4] - 2026-12-08

Remotes over ssh, clipboard from panes, fixes

```sh
curl -fsSL https://domux.dev/install.sh | sh
```

After upgrading, run `domux server upgrade`: every pane keeps running, and until you do, a
server and a client from different versions refuse each other. To use a remote, install this
version on both machines.

### Added

- Remotes. `domux remote add <host>` connects to the domux server on another machine through your
  own `ssh` and `~/.ssh/config`, and that machine's projects, workspaces, tabs, panes and agents
  show up in your Navigator, switcher, agents overlay and `domux peek`. A remote project is marked
  with a globe and the host after its name. Its panes are drawn here, so scrollback, selection,
  links and copy mode work as in your own panes, and splits, new tabs, closing, focus and zoom run
  on the remote. If the remote has no domux, or one too old, `remote add` offers to install this
  version there, and installs nothing unless you say yes. `domux remote list`, `domux remote
  connect` and `domux remote remove` do the rest. See `docs/machines.md`.
- A dropped link dims the remote's rows and panes and says what `ssh` printed last. domux tries
  again in the background, from 2 seconds up to 2 minutes, with `DOMUX_BACKGROUND_RECONNECT=1` set
  so a ProxyCommand can choose not to start a stopped machine. Selecting a dimmed row connects at
  once.
- `domux server status --json` prints the server's information, with `last_input_at`: when a
  key, paste or mouse report last reached a pane, from a client or a remote.
- A program in a pane can write your clipboard with OSC 52, including a program in an ssh session
  or in a remote's pane. The write goes to the screen that shows the pane, and only by OSC 52, so
  your terminal still decides whether programs may write the clipboard.
- The Navigator numbers the first nine agents, and cmd and a number (`D-1` to `D-9`) opens that
  agent.
- `domux install ghostty` hands cmd and a number from Ghostty's tabs to domux. It shows the lines
  it would add to your Ghostty config, `--apply` writes them, and it asks Ghostty to confirm.
  Reload Ghostty's config afterwards. Once cmd and a number reaches domux, the numbers show only
  while you hold cmd. Until then, and over ssh, on Linux and in other terminals, they show all the
  time, and domux reminds you of the command when you attach in Ghostty.

### Changed

- The switcher (`leader s`) is a quick switch. It opens with the filter field ready, so you type
  part of a project, workspace or agent name straight away, the first match is highlighted, and
  Enter goes there. Down and Up, or `C-n` and `C-p`, pick among the matches. Tab moves to the
  list, where `n`, `c`, `D`, `X` and `?` act on the row as before and `/` comes back to the field.
  Esc clears what you typed, and closes the switcher when there is nothing to clear.
- The filter is fuzzy. The letters you type need only come in order, so `todagent` finds
  `tod-agent-perf`, and words split by a space can match different parts of a row, so
  `audrey tod` finds the `tod` workspace of `audrey-app`. The switcher highlights the best match
  rather than the first, and the list keeps its order. This works in the sidebar and the agents
  overlay too.

### Fixed

- A link Claude Code prints opens on a click. Every pane sets `FORCE_HYPERLINK=1`, so a
  program that asks the terminal before drawing a link draws one. Open a new pane, or restart
  the program, to pick it up.
- Stay awake in full mode on macOS no longer keeps the machine awake after it is turned off. The
  launch daemon that holds the lid loaded itself at every boot, so the lid stayed held overnight
  whether stay awake was on or not. It now loads only while a hold is on, and the lid is given
  back when the hold ends any way at all: turned off after the mode changed, a holder that died,
  or a server that stopped without giving it back. Run `domux stay-awake install --full --apply`
  once to replace the daemon file an earlier version wrote.
- A Claude turn that dies on an API error, such as a rate limit or an overloaded model, now
  leaves its row idle. Claude Code ends such a turn with `StopFailure` and never sends `Stop`, so
  the row kept the working word and the turning star until the session ended. Run
  `domux install claude --apply` again to add the new hook line.
- A row that says working, and whose agent has stopped reporting altogether, now says `unknown`
  after ten minutes rather than working until the session ends. A turn cancelled in the moment
  after you send it, and a hook that never arrives, both leave an agent that said it was starting
  and never said it stopped. `unknown` means an agent is running and nothing is reporting; the
  next hook takes the row back. A row waiting on you is untouched, and so is one whose agent is
  still writing.
- With two screens on one tab, such as an iTerm window and a Ghostty one, the panes now take the
  size of the screen you used last, so the one you are typing in fills its width and height. They
  used to take the smallest screen's size and leave the rest of a larger one blank. A smaller
  screen shows the boxes cut off at its edge until you use it.
- A click in the Navigator lands on the row you see once the list has scrolled. It used to be
  measured as if the list were scrolled to the top, so it switched to another row or did nothing.

## [0.1.3] - 2026-09-18

A Neovim plugin, workspace keys, agent fixes

```sh
curl -fsSL https://domux.dev/install.sh | sh
```

After upgrading, run `domux server upgrade`: every pane keeps running, and until you do, a
server and a client from different versions refuse each other.

### Added

- `c` in the Navigator makes a workspace in the project of the row under the cursor, and `D`
  deletes the workspace under it, asking first. Both are listed under `?`. The operations
  themselves are unchanged, including the `worktree.conf` setup a new slot gets.
- A Neovim plugin, in this repository. With it, `C-h`, `C-j`, `C-k` and `C-l` move between
  Neovim windows and cross into domux panes and the sidebar at the edge, and `C-\` goes back.
  `docs/nvim.md` says how to add it. Any program in a pane can do the same with two new API calls,
  `pane.claim_passthrough` and `pane.release_passthrough`, and the `pane` that `focus.left`,
  `focus.right`, `focus.up`, `focus.down` and `focus.last` now take.

### Changed

- `workspace.delete` takes its workspace as an optional argument, so a key can mean the row
  under the cursor. A call that names none and has no cursor to read is refused rather than
  deleting the workspace the caller is in; `domux workspace delete <ws>` still requires it.
- `C-h`, `C-j`, `C-k`, `C-l` and `C-\` move between panes when Neovim or Vim is in front, unless
  Neovim runs the domux plugin. Before, domux gave the keys to `nvim` and `vim` by name, and
  nothing gave them back. To keep that, set `commands = ["nvim", "vim", "fzf"]` under
  `[keys.passthrough]`.

### Fixed

- An agent started through a wrapper gets a row. A shim, an npm launcher or a script of your own
  stays in front of the pane while the agent runs behind it, and domux read only what was in
  front, so a Codex started as `~/.local/bin/codex` had no row at all. The row says the kind and
  where it is; a session with no hooks reaching domux stays `unknown`.
- An agent a session starts no longer takes its row, even when domux cannot see that the session
  started it. A Codex worker a Claude session ran, and lost the process tree of, replaced the
  Claude row in the Navigator for the rest of that session. A hook now takes a pane from a
  running agent only when it came from that agent.
- `C-l` leaves the sidebar when the pane beside it runs a program the keys pass through to, such
  as `fzf`.

## [0.1.2] - 2026-09-16

Upgrade in place, swap panes, clicks reach Claude

```sh
curl -fsSL https://domux.dev/install.sh | sh
```

After upgrading, run `domux server restart`: a server and a client from different versions
refuse each other, and a server from before this release cannot hand over to
`domux server upgrade`.

### Added

- `domux server upgrade` replaces the running server with a new build and keeps every pane: the
  programs in them go on running, their screens and scrollback come back, and agents keep their
  state, session name and recap. Attached clients leave and attach again on their own. A server
  started before this release cannot hand over, so the first upgrade onto it is a
  `domux server restart`.
- `scripts/dev/deploy.sh` pulls, builds and upgrades the server in one step, for running a build
  of your own checkout.
- `leader {` and `leader }` swap the focused pane with the one before or after it, as tmux's
  `prefix {` and `prefix }` do, and focus goes with the pane. `pane.swap` also takes `left`,
  `right`, `up` and `down`, which have no default key; bind them in `domux.toml`. From a script,
  `domux pane swap <dir>`.

### Changed

- A compacting agent's row draws a still `↓` whose colour breathes, where a working agent's row
  turns the star, so the two tell apart in the Navigator's sidebar too. A theme's `compacting` role
  is the arrow's colour half way through each breath, between `band_compacting_dim` and
  `band_compacting_bright`.
- The install command is `curl -fsSL https://domux.dev/install.sh | sh`. The GitHub URL it
  replaces still works.
- A waiting agent's dot is red until you open that agent's pane and grey once you have, so a
  prompt you have read stops calling you while one that just arrived still does. The dot itself
  stands until the agent is answered, so a row never falls silent while its agent waits, and an
  agent that asks again goes red again. A theme sets the grey with the new `waiting_dot_seen`
  role.
- Versions start at 0.1.0. The releases published as 1.0.0 and 1.0.1 are 0.1.0 and 0.1.1,
  rebuilt from the same code with only the version changed, and the installer and the release
  check accept `v0` tags. domux V1, the Go version, keeps its history on the `v1` branch; its own
  v0.x releases were deleted. Decision record 0048 says why.

### Fixed

- A click in a pane whose program asked for the mouse reaches that program, so Claude Code's own
  interface answers it: the `×` on its sidebar, a click that moves the cursor or expands a result,
  and a drag that selects and copies with Claude Code's own selection. The press, the drag and the
  release all go to the program, and the press still focuses the pane. domux's own drag, double
  click, triple click and link click still work in every other pane. Over such a program, shift and
  a drag reach the terminal's own selection, and `leader [` then a drag uses domux's.
- An agent that another agent starts in its pane, such as a worker run from Claude Code's Bash
  tool, no longer takes over that pane's agent row. The row keeps its session name and its state,
  and the worker gets no row of its own. Restart the server with `domux server restart` for this to
  apply.
- A Codex session renamed with `/rename` shows the new name on its agent row within a second, where
  the row used to say `codex` for the whole session.
- An agent row in the Navigator's sidebar keeps its kind colour after the session is named, so an
  idle row still says which kind is running. The sidebar's row has no second line to name the kind
  on, where the switcher and the agents overlay both do.

## [0.1.1] - 2026-09-13

Themes, a leader you pick, Linux fixes

```sh
curl -fsSL https://raw.githubusercontent.com/pranav7/domux/main/install.sh | sh
```

Themes, an installer that asks for your leader and stay awake, and fixes for the hooks and for
attach that showed up on Linux. After upgrading, run `domux server restart`: the attach protocol
changed, so a 0.1.0 server and a 0.1.1 client refuse each other. The default leader is now `C-s`.

### Added

- Themes. `[theme] name` in `domux.toml` picks the colours the chrome draws in: `domux`, the colours
  domux has always drawn; `terminal`, which takes them from the terminal's background, foreground and
  palette; or a theme file under `~/.config/domux/themes/`. The default is `auto`, which draws
  `terminal` on an Omarchy desktop and `domux` everywhere else, and always over ssh. Under `terminal` on
  Omarchy, the chrome follows a theme change while you stay attached.
  [docs/themes.md](https://github.com/pranav7/domux/blob/main/docs/themes.md) says how to choose one
  and how to write one.
- The installer asks you to select your leader, from `C-s`, `C-a`, `C-b` and `C-Space` or any key
  name you type, and writes it under `[keys]` in the config file. `DOMUX_LEADER` answers without
  asking, and without a terminal the installer writes `C-s`.
- The installer asks whether to set up stay awake for a closed lid on Linux as well as macOS. A
  yes writes `mode = "full"` under `[stay_awake]` in the config file, after the sudo setup on
  macOS, and the installer says which keys turn stay awake on inside domux.

### Changed

- The attach protocol is version 4, so run `domux server restart` after upgrading: a server and a
  client from either side of the upgrade refuse each other.
- The default leader is now `C-s`, in place of `C-a`. To keep `C-a`, put `leader = "C-a"` under
  `[keys]` in `~/.config/domux/domux.toml` and run `domux config reload`, or pick `C-a` when the
  installer asks. Running the installer again on a machine that relied on the old default, and
  pressing enter or giving it no terminal, writes `C-s`.
- Pressed twice, the leader sends `C-s` to the pane. A shell at its prompt usually leaves flow
  control on, and there `C-s` pauses the pane's output until `C-q`.
- The installer marks each finished step with a check mark and says what it detected and did,
  with one line per coding agent whose hooks it installed. The release lookup and the download
  turn a spinner while they wait.
- The installer never replaces a leader or a stay awake mode the config file already sets, and
  it writes to the file `DOMUX_CONFIG_FILE` names when that is set. When it replaces a domux
  binary and writes to the config file, it says to run `domux config reload`.
- At attach the client asks the terminal for its whole palette, not only its background and
  foreground.
- `project.add` in the control API refuses a path that is relative, empty or starts with `~`,
  and says what to send instead. It used to resolve such a path against the server's own
  directory. `domux open` and `domux project add` send full paths, so only `domux api` calls and
  key bindings that pass a path meet the refusal.

### Fixed

- Hooks no longer run a V1 domux left at `~/bin/domux`, which made Claude Code report
  `unknown command "agent"` on every hook. An install writes `~/bin/domux` only when it is the
  binary doing the install, and says which binary the hooks run, or the plugin for OpenCode. To
  repair the hooks, run the curl command again, or run `~/.local/bin/domux install claude --apply`
  (and `codex` or `opencode`) once this version is installed.
- `domux attach` in a repository under a folder project, such as a home directory the first
  server was started in, now offers to register the repository instead of saying nothing, and
  `domux open .` registers the directory it was typed in rather than the server's. A home
  project registered by accident is dropped with `domux project remove`.
- `domux attach` in a worktree of a registered repository, or in a submodule checked out in
  one, no longer asks to register it, wherever the worktree was made, and an offer that fails
  says why in one line and attaches anyway instead of ending the command.

## [0.1.0] - 2026-09-11

First release: panes, the Navigator, agent records

```sh
curl -fsSL https://raw.githubusercontent.com/pranav7/domux/main/install.sh | sh
```

The first release of the Rust domux. domux V1, the Go version built on tmux, lives on the `v1`
branch; `domux import v1` reads what it saved.

### Added

- A terminal multiplexer with its own core, built on the Ghostty terminal library rather than on
  tmux: a server that owns the panes and outlives the client, tabs, panes, splits, zoom and
  scrollback, and a client that holds the terminal.
- Projects and workspaces: a project is a git repository, a workspace is a long running git
  worktree in it. `domux open` registers a directory, and the Navigator lists every project,
  workspace and agent in one place.
- Agent records for Claude Code, Codex and OpenCode: one record per session, with its state, its
  place and the recap the agent wrote. `domux peek` prints them, `leader a` opens the agents
  overlay, and a red dot marks an agent that is waiting on you.
- `domux install <agent> --apply` installs the hooks an agent reports through, following the
  agent's own configuration directory.
- Stay awake: domux holds the machine awake while it runs, and on macOS
  `domux stay-awake install --full --apply` extends that to a closed lid.
- The mouse: the wheel, a drag that selects, clicks on the chrome, and a click that opens the
  link under it.
- A control API every key and CLI subcommand reaches, printable with `domux api schema`.
- `domux import v1`, which creates what V1's saved sessions describe.
- Release builds for macOS (Apple silicon and Intel) and Linux (x86_64 and arm64), and a curl
  installer that verifies the checksum and sets up the hooks.

[Unreleased]: https://github.com/pranav7/domux/compare/v0.1.5...HEAD
[0.1.5]: https://github.com/pranav7/domux/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/pranav7/domux/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/pranav7/domux/compare/v0.1.2...v0.1.3
[0.1.2]: https://github.com/pranav7/domux/compare/v0.1.1...v0.1.2
[0.1.1]: https://github.com/pranav7/domux/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/pranav7/domux/releases/tag/v0.1.0
