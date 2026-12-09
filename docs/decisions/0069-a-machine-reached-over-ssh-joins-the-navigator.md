# 0069: A machine reached over ssh joins the Navigator

**Date:** 2026-12-08
**Status:** Accepted. The author chose three things: a remote machine's projects show up in the
local Navigator like local ones, each remote checkout is a project of its own with a mark, and a
remote pane's screen reaches the laptop as the pane's raw output. The rest of this record is the
design that follows from those three.
Decision record 0071 renames a remote to a machine.
**Decision:** The local server connects to the domux server on another machine through the
system `ssh`, keeps a copy of that server's projects, workspaces, tabs, panes and agent records,
and draws them in its own Navigator, switcher, agents overlay and `peek`, marked with the
machine's name. A remote pane on screen is fed with the pane's raw output, so the local server's
own emulator draws it and every local feature works on it. Every change to a remote object is a
control API call that the remote server runs.

## Context

The author runs coding agents on a cloud machine, `devbox`, so they keep working while the
laptop is closed. `ssh devbox` is the only way to it: a ProxyCommand in `~/.ssh/config` starts
the machine when it is stopped and opens an AWS Session Manager tunnel. The machine stops itself
after 30 idle minutes, the first connection can take a minute, and the connection drops when the
laptop sleeps. The author wants the machine to be one more place in the local domux, with the
same look, feel and keys, and not a domux client running inside an ssh session.

## Prior art

- herdr has two modes. `herdr --remote host` is a separate attach to one remote session.
  Saved machines put local and remote workspaces in one window. Only the machine on screen sends
  pane screens; the others send their workspaces, agent states and notifications. A dropped
  machine stays on screen dimmed, input to it is off, and herdr reconnects with a backoff of up
  to two minutes. Versions do not have to match: the two sides agree on capabilities.
- Rex sends each pane's raw output to every client, and every client runs libghostty on it.
  Its `rex open` opens a link on the laptop, and an image paste uploads the image and types its
  remote path.

## Where the merged view lives

1. **A separate attach**, where the laptop shows the remote server's screen. It is small, but it
   is a second screen and not one more place, which is what the author asked for.
2. **Merged in the client**, as herdr does it. In domux the client only shows frames: the
   server draws the Navigator and owns the agent records and `peek`. Merging there would move
   rendering into the client.
3. **Merged in the local server.** Chosen. The server that already draws the Navigator draws
   the remote's objects too, and the client does not change.

## How a remote pane's screen reaches the laptop

1. **Raw output, with the local emulator drawing it.** Chosen. A remote pane is an ordinary
   pane whose PTY is on another machine: rendering, scrollback, a drag that selects, link
   clicks, copy mode, themes and the mouse all work unchanged.
2. **Cell changes.** Lighter on a slow link, but the laptop would not hold the pane's screen,
   so scrollback, selection and links would each need a remote counterpart.
3. **Nested frames.** As 2, with mouse coordinates translated both ways.

## The words

A **remote** is another machine's domux server that this server connects to, named by its ssh
host, such as `devbox`. The **link** is that connection. A **remote project** is a project that
lives on a remote. Everything else keeps its word: a remote pane is a pane.

## The design

### Adding a remote

`domux remote add <host>` connects once in the foreground, prints what ssh prints while it
connects, checks that the remote speaks a link version this build reads, and records the remote
in `state.json`. `domux remote list`, `domux remote connect <host>` and `domux remote
remove <host>` do what they say. A remote lives in the state file, as a project does, because a
command adds it.

When the remote has no domux, or one too old for the link, `remote add` prints the install
line with this build's version pinned, `curl -fsSL https://domux.dev/install.sh |
DOMUX_VERSION=v<x.y.z> sh`, and asks before running it over ssh. Nothing else ever installs,
upgrades or restarts anything on a remote. `remote add` on a host already recorded runs the same
checks and the same offer, and then connects, so the advice a version mismatch gives leads
somewhere.

A command ssh runs on the remote gets a shell that does not read the login profile, so
`~/.local/bin`, where the installer puts domux, is often not on its `PATH`. When `domux` is not
found there (ssh exits 127), `remote add` tries `~/.local/bin/domux` and records the command
that answered. The link runs the recorded command, and nothing but `remote add` changes it.

### The link

The local server runs

    ssh -T -C -o ControlPath=none -o ServerAliveInterval=15 -o ServerAliveCountMax=3 -- <host> domux link

`ControlPath=none` keeps the connection the link's own and keeps the ProxyCommand's messages on
ssh's stderr, where the link reads them. `--` ends ssh's options, so nothing after it is read as
one. `domux` there is the remote's recorded command, and a command that starts with `-` or holds
a control character is refused when the remote is added. The
variable `DOMUX_SSH` names a program to run in place of `ssh`, with the same arguments; the
server reads it when it starts and `remote add` when it runs. It is how the end to end tests put
a fake ssh in front of a second scratch server, and it helps when a link needs debugging.

On the remote, `domux link` starts the server if none is running, connects to its socket, sends
the control API call `link.open`, and then copies bytes between its stdio and the socket.
`link.open` turns the connection into a link, as `events.subscribe` turns one into a stream.

On the link each message is a length, a type and a body. Bodies that describe things are JSON;
pane output and pane input are raw bytes. The first message each way is a hello with the domux
version, `LINK_VERSION` and a list of capabilities. `LINK_VERSION` is its own number, apart
from `PROTOCOL_VERSION`: the attach protocol between a server and its own client can change in
any release, and the link has to work across versions. A link version the other side does not
read ends the link with a sentence that names both versions.

What the remote sends:

- **The tree**: its projects, workspaces, tabs, layouts, the facts of each pane (working
  directory, foreground command, title, whether a program holds the passthrough keys), each
  workspace's branch and pull request, and its agent records. One complete document at hello and
  after every change, at most every 100 ms. A complete document cannot leave the copy half
  updated, and it is small. A project or agent record in it that this build cannot read is
  dropped and the rest is kept. A tree that cannot be read at all leaves the copy as it was and
  the link up; a toast says so once per attempt, and `remote list` says it under the remote
  until a tree that reads arrives. It holds the server's own objects only: the remote projects and
  agents in its own copy are left out, so a machine that is a remote for one laptop and has
  remotes of its own never passes on another machine's copy.
- **A pane's screen**, when the local server starts watching that pane: Ghostty's VT formatter
  output for the pane, with its modes, cursor, styles, links, keyboard modes and working
  directory, then the pane's raw output from that point on.
- **A focus request**, when a program in a watched pane asks to move the focus out of itself
  (the Neovim plugin's `focus.<dir>`, 0054). The view is on the laptop, so the laptop moves it.
  When a client attached to the remote itself shows the pane and acted after anyone on the
  link, the person using the program is at the remote, and the remote moves its own focus.
- **Replies** to calls.

What the local server sends:

- **Calls**: control API requests in the remote's own ids.
- **Watch** and **unwatch** for a pane, with its size; **input** and **resize** for a watched
  pane; **seen** for a pane the local view focused.
- **The terminal's colours** that the attached client read, so the remote's answers to a
  program's colour query match the laptop's terminal.
- **A keepalive** every 15 seconds. ssh's own keepalive ends ssh on the laptop when the remote
  stops answering, but not the remote's `domux link` when the laptop vanishes, so the remote
  closes a link that has sent a keepalive and then nothing for 45 seconds. An older remote skips
  the frame as a type it does not know, and a link from an older laptop, which sends none, is
  never timed out, so the frame needs no new link version.

### The copy in the local server

The local model holds a remote's projects next to the local ones, each marked with its remote.
Local ids are made locally, and each link keeps a table from the remote's ids to local ones, so
a local id never collides and stays the same across trees, reconnects and restarts. The CLI and
the API on the laptop take the local ids. The copy is written to `state.json`, so a remote's
projects are on screen, dimmed, from the moment the server starts.

A remote project draws as a project, alphabetical among the others, with the mark after its
name: the Nerd Font globe U+F0AC (`nf-fa-globe`, one cell wide), then the host, `AUDREY <globe>
devbox ───`. The globe is in the header's `dim_text` and the host in `soft_text`, one step
brighter, not bold, as plain text with one blank before it and no ground of its own: a pill's
fill merged with the fill band of a selected row directly under the header. The host is written
as given because an ssh name is case sensitive. The mark is the only difference, and it is drawn
with existing roles, so it adds none. The top bar and the tab row on the panes name a remote
place the same way, and `peek` and `agent list` write it as plain text, `<globe> devbox`.

A header too narrow for all of it drops the host first, because the globe already says the
project is a remote's. Then the name is shortened as any header's is, down to one grapheme and
`…`, and the globe is the last thing to go, because it is what tells a remote project from a
local one of the same name. The top bar's label gives way in the same order, with the workspace
cut before the name.

The globe is text in a role, so it dims with its row: an unfocused or down remote's header greys
as a whole, globe included. An emoji globe, U+1F310, was tried first and dropped: the terminal
draws it in its own colours, too loud beside the dim header and unable to dim with it. Ghostty
bundles the Nerd Font symbols, so U+F0AC draws without a patched font; a terminal without them
draws its missing-glyph box in that cell.

### Remote panes

A remote pane's runtime holds a PTY handle that sends its writes and resizes over the link. Its
emulator is fed from the link. The remote's emulator is the one the program talks to, so it
answers the program's queries, and the local emulator's answers are dropped. The process
inspector does not look at remote panes; their facts come in the tree.

A remote pane is watched while an attached client shows it. Watching sends the size, then the
screen, then the output. Unwatching stops the output; watching again replaces the local
emulator with a fresh screen. A pane nobody looks at costs nothing on the link. A clipboard
write that a program in a watched pane makes with OSC 52 crosses in the output and reaches the
laptop's clipboard through the same path as a local pane's write (0070); one in the screen does not.

The screen comes from Ghostty's VT formatter rather than a snapshot, because a snapshot is tied
to one Ghostty commit and the two machines can run different builds. The formatter leaves three
things out, so they do not cross: the OSC 8 links on cells already drawn when the watch starts
(a link drawn after it crosses in the output), the background an erase gave a cell that holds no
text, and the primary screen under an alternate one, so when a program that holds the alternate
screen exits, the laptop's primary screen is blank until something draws on it or the pane is
watched again. The palette is left out on purpose: it is the laptop's, and the colours message
carries it.

The local server encodes keys with the local emulator, whose modes the screen it was given
carries. A key the keymap does not take, a paste and a mouse report go to the remote pane as
input. Passthrough by name uses the foreground command from the tree, and a claim uses the held
flag the remote sets on its tick.

### Changing remote things

Every API handler whose target is remote sends the call to the remote, with the ids translated,
and the change comes back in the next tree. A forwarded method's params are part of the link, as
the tree is: a remote can run an older build whose params deny a field it does not know, so a
field the caller did not give is left out rather than sent as `null`, and a new field a
forwarded method takes has to be one an older remote can do without. This keeps one implementation per operation: the
remote's handler is the one that runs. A tab, pane or workspace made inside a remote project is
made on the remote. Focus and zoom inside a remote tab are calls too. Only the fields that hold
ids are translated; text such as a tab name or what `pane.send_text` types is sent as written.

Input typed straight after a call that moves where input lands has to reach the pane that call
leaves focused. So input bound for a remote's pane waits while a call to that remote that moves
it is in flight: a focus, a zoom, a split, a close, a swap, a new tab or a closed tab. Nothing
else holds input: the leader, the chrome and the boxes never wait, and a slow call that moves
nothing, such as `workspace.create`, holds nothing. Held input records the tab it was typed in
and goes to that tab's focused pane when the reply arrives, encoded by that pane's emulator,
whatever the leader or a box did meanwhile. After 5 seconds without a reply it goes anyway, with
a toast. A held click or scroll is dropped with a toast, because the screen it was aimed at has
moved, and a held click ends the drag it began; so is input for a tab that is gone.

### Agents

A remote's agent records show up in the Navigator, the agents overlay, `peek` and the laptop's
`domux agent list`, with their place and a `remote` field. `unseen` clears on the laptop by
the laptop's own rules: focusing the agent's pane, input reaching it, or a tab selected onto it.
Whenever those rules clear a remote record in the copy, the laptop sends **seen** for its pane,
and the remote clears the record, so it is cleared for every viewer. Input over the link does not
clear it on the remote by itself, so a key released after `leader a` does not take a dot away,
as for a local pane. The remote's own `domux agent list --json` lists only its own agents and
keeps its shape.

### A link that drops

A link is `connecting`, `live` or `down`. While it is down, the remote's rows stay where they
are, dimmed, input to its panes is refused with a toast, and the last line ssh printed says why.
A link counts as having worked once it has been live for 30 seconds after its first tree; one
that ends then is tried again at once, and one that ends sooner is a failed attempt. The local
server tries again in the background, from 2 seconds up to 2 minutes, with
`DOMUX_BACKGROUND_RECONNECT=1` in ssh's environment, so a ProxyCommand that honours it does not
wake a stopped machine. Selecting a remote's row while its link is down, or `domux remote
connect`, connects in the foreground without that variable, and ssh's lines appear as toasts
while it connects. Nothing about a host is special-cased: domux shows what ssh printed.

`domux server upgrade` drops the links and connects them again afterwards. The remote's panes
are on the remote, so the upgrade does not touch them.

### Input time

`domux server status --json` prints the server's information, with `last_input_at`: the time
the last key, paste or mouse report reached any pane, from a client or a link, in RFC 3339 UTC,
and null before the first. The cloud machine's idle check reads it.

## Not in this record

- Image paste into a remote agent (the image goes to a file on the remote and its path is
  pasted). It comes next.
- A command that upgrades a remote's domux.
- Any network path other than ssh.

## Consequences

- The laptop shows the remote's agents with its own: one Navigator, one `peek`.
- A remote pane feels local because it is drawn locally. Every keystroke still crosses the
  link, so typing has the link's round trip.
- The link is a second protocol that has to stay readable across versions. `LINK_VERSION` and
  the capability list are how it changes.
- A change to the tree's shape is a change to the link, not to the attach protocol.
