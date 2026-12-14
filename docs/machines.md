# Machines

A machine is the domux server on another computer that you reach with `ssh`. Once you add one, its
projects show up in your Navigator, switcher, agents overlay and `domux peek` next to your own,
and its agents sit under their workspaces as yours do. Decision record
[0069](decisions/0069-a-machine-reached-over-ssh-joins-the-navigator.md) says why it works the
way it does.

Your own projects come first in the Navigator, by name, as they always did. After them, each
machine has a section of its own, in order of host. The section opens with the machine's row,
and its projects follow by name, in the same column as your own:

```
AUDREY ─────────────────────
  main

 devbox  ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌

AUDREY-APP ─────────────────
  main
  └ ■ claude ◉
```

The globe is the Nerd Font glyph U+F0AC. Ghostty bundles the Nerd Font symbols; another terminal
needs a font that has them, or it draws a box in that cell. The host follows in plain text, one
step brighter than the globe, written as you gave it to `ssh`. The globe and the host sit on a chip
with a ground a little lighter than the selected row's, left aligned with the project names, and a
dashed rule runs from the chip to the edge. A project under the row does not repeat the host. When the Navigator is too
narrow for the whole row, the rule goes first, then the host is shortened, then it goes, and the
globe goes last. A machine with no project still has its row, with the command that adds one
under it: `domux project add devbox:<path>`. The switcher draws the same sections. A filter keeps
the machine's row while it keeps any row under it. Decision record
[0073](decisions/0073-a-machines-row-is-a-chip-and-a-dashed-rule.md) says why the row looks so.

The agent numbers follow the same order, so the agents of your own projects come first.

Where a machine's project is named on its own, it carries the globe and the host after its name:
`AUDREY-APP  devbox` in the agents overlay, which orders the agents by what wants you, and
the top bar names a machine place the same way. `domux agent list` and `domux peek` name the
machine too: a machine's agent ends its second line with ` devbox`, and `--json` gives
it a `machine` field. The machine's own `domux agent list` does not change.

## Add a machine

```sh
domux machine add devbox
```

`devbox` is the name you give `ssh`, so an entry in `~/.ssh/config` works, with its user, key,
jump host and ProxyCommand. domux runs the system `ssh` and has no ssh settings of its own.

`machine add` connects once while you watch, prints what `ssh` prints, and records the machine when
the far end answers with a domux it can link to:

```
Added devbox: 2 projects
```

When no domux server is running on the machine, the link starts one there. That server registers
nothing: `ssh` runs it in your home directory, which is not a project you chose. A server you
start yourself on the machine registers the directory it starts in, as on this one, when it holds
no project yet. An upgrade of a server that holds no project keeps it that way.

When the far end has no domux, or one too old for the link, `machine add` prints the install line,
with this build's version, and asks before it runs it over `ssh`:

```
devbox has no domux this build can link to. This installs domux 0.1.4 there:
curl -fsSL https://domux.dev/install.sh | DOMUX_VERSION=v0.1.4 sh
Install it now? [y/N]
```

Nothing else installs, upgrades or restarts anything on a machine. Run `machine add` again for a
machine you added before, for example when `machine list` says its domux is too old: it checks the
machine again, offers the install when one is needed, and connects.

The other commands:

- `domux machine list` prints each machine with its state and its projects, and under a machine
  that is down, the last line `ssh` printed. Under a live machine it says when the machine's
  projects could not be read.
- `domux machine connect devbox` connects now, while you watch, rather than at the next retry.
- `domux machine remove devbox` forgets the machine and takes its projects out of your Navigator.
  Nothing on the machine changes.

`R` in the Navigator gives the project under the cursor a name, in the same name box `r` opens
for a workspace, and `domux project rename <project> <name>` does the same from a shell. A
machine's project is renamed on the machine, so both machines show the new name, and it stays
after a reconnect. An empty name gives the project back the name of its folder. A name that reads
as a project id, such as `pr_3f2a`, is refused, because the id would find another project first.
A machine that runs domux 0.1.4 cannot rename a project, and domux says so, with the version to
install there.

`domux workspace worktree <path>` on a machine's workspace runs on that machine, whose git lists
the worktree. A machine that runs domux 0.1.5 or older cannot take on a worktree, and domux says
so, with the version to install there. A local domux that is older than a machine drops that
machine's projects that hold an `untitled` workspace until it is upgraded too.

### Add a project on a machine

`domux project add` registers a folder on a machine when you write the host in front of the
path, as `scp` reads it:

```sh
domux project add devbox:~/code/app
```

The machine registers the folder and the project appears under the machine in your Navigator.
The machine reads `~` against its own home, so you do not need to know where that is. A
relative path is under the machine's home too, as with `scp`: `devbox:code/app` is
`~/code/app` on devbox, and `devbox:` alone is the home itself. A full path, such as
`devbox:/srv/app`, is used as you write it. `domux open devbox:~/code/app` does the same and
then moves you to the project.

The host is the part before the first colon, when no `/` comes before that colon. So
`./a:b` and `/x/a:b` are folders on this machine, and `a:b` is the folder `b` on the
machine `a`. To register a local folder whose name has a colon in it, start it with `./`. A
host that is not one of your machines is refused with a sentence that says how to add it.

A machine that runs domux 0.1.4 cannot read a path under its home, such as `devbox:code/app`, and
domux says so: give the full path, such as `devbox:/home/you/code/app`, or install the version it
names there.

`X` in the Navigator removes the project under the cursor, on whichever machine holds it, and
the hint row says so while the Navigator has the focus. `domux project remove --all` lets every
project on this machine go. A machine's projects stay
until you remove the machine with `domux machine remove`.

### Where domux is on the machine

The link runs `ssh devbox domux link`. An `ssh` command runs in a shell that does not read your
login profile, so `~/.local/bin`, where the installer puts domux, is often not on its `PATH`.
When `domux` is not found, `machine add` tries `~/.local/bin/domux` and records the one that
answered. `machine list --json` shows it as `command`.

## Panes on a machine

A machine's pane is a pane. Its program runs on the machine, and this machine draws it from what
the program prints, so copy mode, a drag that selects, a click on a link, the wheel and your
theme work on it as on one of yours. Every key you type in it crosses the link, so typing has
the link's round trip. A program there that holds the passthrough keys, by name or by a claim,
gets them here too.

The screen and output of a machine's pane cross the link only while a client shows it. A pane that
nobody looks at costs nothing on the link, and when you show it again it starts from a fresh
copy of the machine's screen. That copy leaves out three things: a link already on the screen
(one drawn after it works), the background of an erased cell with no text, and the screen under
a full-screen program such as an editor. When that program exits, the pane here is blank where
the machine's shows what was under it, until something draws there or you show the pane again.

A key you type right after a split, a close, a swap, a new or closed tab, a focus move or a zoom
in a machine's tab waits for the machine to answer, so it lands in the pane that call left focused.
After 5 seconds it goes anyway, with a toast. A click or a scroll that waited is dropped, with a
toast, because the screen it aimed at has moved.

## When a link drops

A link is `connecting`, `live` or `down`. When it is down, the machine's rows stay where they
were, with the states they had last, and are drawn dimmed one step more than the rest of the
Navigator, its row included. A machine's pane on screen keeps the last screen it was sent, dimmed the
same step. A key you type in it is refused with a toast that says the machine is not connected,
with the last line `ssh` printed under it. When the link is live again, the machine's rows and
panes are drawn at full strength, and each pane on screen starts again from a fresh copy of the
machine's screen.

domux tries again by itself, after 2 seconds at first and then less often, up to every 2
minutes. A link that ends after it has been live for 30 seconds is tried again at once; one that
ends sooner counts as a failed try. Select a row of a machine that is down, in the Navigator, the
switcher or the agents overlay, and domux connects to it now, while you watch: what `ssh` prints
shows in a toast, after the host. A line that already starts with the host and a colon, as a
ProxyCommand's own lines can, is shown as it is. While the Navigator's cursor is on a row of a
machine that is down, the hint row says `⏎ connect` in place of `⏎ open`.

The reason a link failed is the last line `ssh` printed that says why. A line `ssh` prints as
the connection ends, such as `Connection closed by UNKNOWN port 65535`, says only that it
ended, so it does not take the place of the line a ProxyCommand printed before it:

```
devbox could not be reached: AWS sign-in expired, run: aws sso login
```

When the machine sends its projects in a form this build cannot read, the link stays up and the
machine's rows stay as they were last. A toast says so, and `domux machine list` says it under
the machine until the machine sends something this build can read. Run the same domux version on
both machines.

### Do not wake a stopped machine

When domux tries again by itself, `ssh` runs with `DOMUX_BACKGROUND_RECONNECT=1` in its
environment. `machine add`, `machine connect`, selecting a row of a machine that is down and
anything else you start yourself run `ssh` with `DOMUX_USER_CONNECT=1` in its place. domux
runs `ssh` with no terminal, so a ProxyCommand that wakes a machine only for a terminal can
wake it for `DOMUX_USER_CONNECT` too. Either variable lets it leave a stopped machine stopped
until you ask for it:

```
Host devbox
  ProxyCommand sh -c 'if [ -n "$DOMUX_BACKGROUND_RECONNECT" ] && ! devbox-is-running; then echo "devbox: stopped, not starting it" >&2; exit 1; fi; exec devbox-start-and-connect %h %p'
```

`devbox-is-running` and `devbox-start-and-connect` stand for your own commands. The line the
ProxyCommand prints last is what `domux machine list` shows under the machine.

## Pasting an image

Paste an image into an agent on a machine as you would into one here: ctrl+v, cmd+v when the
clipboard holds only an image, or drag image files onto the terminal. domux reads the image on
this computer, the machine saves it under `pasted/` in its state directory, and the agent is given
the file's path, which it reads as an image. Files there are deleted once they are a day old.

This works only in a pane that holds an agent, and only with an image on the clipboard: any other
ctrl+v reaches the pane as the key. On Linux the client needs `wl-paste` or `xclip`. Both
machines need domux 0.1.6 or later; an older machine says so in a toast.

## Another ssh

`DOMUX_SSH` names the program domux runs in place of `ssh`. The server reads it when it starts,
and `machine add` reads it when it runs. It gets the arguments `ssh` would get. domux's own tests
use it to put a fake `ssh` in front of a second scratch server.

`scripts/dev/machine-check.sh <host>` tries a link from a scratch server, so your own server is
not touched: it adds the machine, prints what this machine then holds, types `echo machine-check`
into the first pane on the machine and reads it back. With `localhost` the far end is a second
scratch server too.

## Not there yet

- A command that upgrades a machine's domux.
- Any way to reach a machine other than `ssh`.
