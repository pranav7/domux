# Remotes

A remote is the domux server on another machine that you reach with `ssh`. Once you add one, its
projects show up in your Navigator, switcher, agents overlay and `domux peek` next to your own,
and its agents sit under their workspaces as yours do. Decision record
[0069](decisions/0069-a-machine-reached-over-ssh-joins-the-navigator.md) says why it works the
way it does.

A remote project is drawn as a project, in its place by name, with a globe and the host after
its name:

```
AUDREY ─────────────────────
  main
AUDREY  devbox ────────────
  main
  └ claude ◉
```

The globe is the Nerd Font glyph U+F0AC, drawn in the header's colour, so it dims with the row.
Ghostty bundles the Nerd Font symbols; another terminal needs a font that has them, or it draws
a box in that cell. The host follows in plain text, one step brighter than the header, written
as you gave it to `ssh`. When the Navigator is too narrow for all of it, the host goes first,
then the name is shortened, and the globe goes last. The top bar names a remote place the same
way. `domux agent list` and `domux peek` name the remote too: a remote's agent ends its second
line with ` devbox`, and `--json` gives it a `remote` field. The remote's own
`domux agent list` does not change.

## Add a remote

```sh
domux remote add devbox
```

`devbox` is the name you give `ssh`, so an entry in `~/.ssh/config` works, with its user, key,
jump host and ProxyCommand. domux runs the system `ssh` and has no ssh settings of its own.

`remote add` connects once while you watch, prints what `ssh` prints, and records the remote when
the far end answers with a domux it can link to:

```
Added devbox: 2 projects
```

When the far end has no domux, or one too old for the link, `remote add` prints the install line,
with this build's version, and asks before it runs it over `ssh`:

```
devbox has no domux this build can link to. This installs domux 0.1.4 there:
curl -fsSL https://domux.dev/install.sh | DOMUX_VERSION=v0.1.4 sh
Install it now? [y/N]
```

Nothing else installs, upgrades or restarts anything on a remote. Run `remote add` again for a
remote you added before, for example when `remote list` says its domux is too old: it checks the
remote again, offers the install when one is needed, and connects.

The other commands:

- `domux remote list` prints each remote with its state and its projects, and under a remote
  that is down, the last line `ssh` printed. Under a live remote it says when the remote's
  projects could not be read.
- `domux remote connect devbox` connects now, while you watch, rather than at the next retry.
- `domux remote remove devbox` forgets the remote and takes its projects out of your Navigator.
  Nothing on the remote changes.

`domux project remove --all` lets every project on this machine go. A remote's projects stay
until you remove the remote with `domux remote remove`.

### Where domux is on the remote

The link runs `ssh devbox domux link`. An `ssh` command runs in a shell that does not read your
login profile, so `~/.local/bin`, where the installer puts domux, is often not on its `PATH`.
When `domux` is not found, `remote add` tries `~/.local/bin/domux` and records the one that
answered. `remote list --json` shows it as `command`.

## Remote panes

A remote pane is a pane. Its program runs on the remote, and this machine draws it from what
the program prints, so copy mode, a drag that selects, a click on a link, the wheel and your
theme work on it as on one of yours. Every key you type in it crosses the link, so typing has
the link's round trip. A program there that holds the passthrough keys, by name or by a claim,
gets them here too.

A remote pane's screen and output cross the link only while a client shows it. A pane that
nobody looks at costs nothing on the link, and when you show it again it starts from a fresh
copy of the remote's screen. That copy leaves out three things: a link already on the screen
(one drawn after it works), the background of an erased cell with no text, and the screen under
a full-screen program such as an editor. When that program exits, the pane here is blank where
the remote's shows what was under it, until something draws there or you show the pane again.

A key you type right after a split, a close, a swap, a new or closed tab, a focus move or a zoom
in a remote tab waits for the remote to answer, so it lands in the pane that call left focused.
After 5 seconds it goes anyway, with a toast. A click or a scroll that waited is dropped, with a
toast, because the screen it aimed at has moved.

## When a link drops

A link is `connecting`, `live` or `down`. When it is down, the remote's rows stay where they
were, with the states they had last, and are drawn dimmed one step more than the rest of the
Navigator, globe included. A remote pane on screen keeps the last screen it was sent, dimmed the
same step. A key you type in it is refused with a toast that says the remote is not connected,
with the last line `ssh` printed under it. When the link is live again, the remote's rows and
panes are drawn at full strength, and each pane on screen starts again from a fresh copy of the
remote's screen.

domux tries again by itself, after 2 seconds at first and then less often, up to every 2
minutes. A link that ends after it has been live for 30 seconds is tried again at once; one that
ends sooner counts as a failed try. Select a row of a remote that is down, in the Navigator, the
switcher or the agents overlay, and domux connects to it now, while you watch: what `ssh` prints
shows in a toast.

When the remote sends its projects in a form this build cannot read, the link stays up and the
remote's rows stay as they were last. A toast says so, and `domux remote list` says it under
the remote until the remote sends something this build can read. Run the same domux version on
both machines.

### Do not wake a stopped machine

When domux tries again by itself, `ssh` runs with `DOMUX_BACKGROUND_RECONNECT=1` in its
environment. `remote add`, `remote connect` and anything else you start yourself run `ssh`
without it. A ProxyCommand can read it to leave a stopped machine stopped until you ask for it:

```
Host devbox
  ProxyCommand sh -c 'if [ -n "$DOMUX_BACKGROUND_RECONNECT" ] && ! devbox-is-running; then echo "devbox: stopped, not starting it" >&2; exit 1; fi; exec devbox-start-and-connect %h %p'
```

`devbox-is-running` and `devbox-start-and-connect` stand for your own commands. The line the
ProxyCommand prints last is what `domux remote list` shows under the remote.

## Another ssh

`DOMUX_SSH` names the program domux runs in place of `ssh`. The server reads it when it starts,
and `remote add` reads it when it runs. It gets the arguments `ssh` would get. domux's own tests
use it to put a fake `ssh` in front of a second scratch server.

`scripts/dev/remote-check.sh <host>` tries a link from a scratch server, so your own server is
not touched: it adds the remote, prints what this machine then holds, types `echo remote-check`
into the first remote pane and reads it back. With `localhost` the far end is a second scratch
server too.

## Not there yet

- Pasting an image into an agent on a remote.
- A command that upgrades a remote's domux.
- Any way to reach a remote other than `ssh`.
