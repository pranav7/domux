# 0072: Machines get a divider in the Navigator, and projects get a name of their own

**Date:** 2026-12-08
**Status:** Accepted. The author approved the design. Replaces decision record 0069's "alphabetical
among the others, with the mark after its name" for the Navigator and the switcher. Amends 0041:
the server now expands a leading `~`. Amends 0010: a server that `domux link` started registers
nothing. Decision record 0073 changes the divider into the machine's row.
**Decision:** The Navigator lists this machine's projects first, with no heading, and then one
section per machine, alphabetical by host, under a divider that names the machine. A project has
a name of its own that `project.rename` sets, on whichever machine holds the project.
`domux project add devbox:~/foo` registers a folder on a machine. A server that `domux link`
started registers nothing, and a toast does not say the host twice.

## Context

The author added `devbox` as a machine (then called a remote, 0071). Three things went wrong in the first minute:

- devbox's first project was `UBUNTU`. ssh runs `domux link` in the home directory, `link`
  started devbox's server there, and a server that holds no projects registers the directory it
  started in (0010). So devbox registered `/home/ubuntu`.
- The connect toast read `devbox: devbox: starting devbox-pranav (about a minute)`. domux puts
  `devbox: ` in front of each line ssh prints, and the author's ProxyCommand already writes it.
- A project on devbox sat among the local ones in name order, with a globe and the host on its
  header. Two projects called `audrey-app`, one on each machine, were told apart only by that
  mark, and devbox's projects were scattered through the list.

The author also could not find how to remove a project (`X` in the Navigator), could not rename
`UBUNTU`, and had no way to register a folder on devbox from the laptop.

## The Navigator

This machine's projects come first, in name order, with no heading, so a Navigator with no
machines is drawn exactly as before. After them comes one section per machine, in order of host,
each under a divider:

    AUDREY ─────────────────────
      main
    ── <globe> devbox ───────────
    AUDREY-APP ─────────────────
      main
      └ claude ◉

The divider is a rule in the `Rule` role, the globe in `dim_text` and the host in `soft_text`,
the same roles the mark on a header used, so no role is added. A machine's projects follow it in
name order, and their headers drop the globe and the host, because the divider says it once for
all of them. The divider dims with its machine's rows when the link is down.

A machine with no projects still gets its divider, with one line under it that says how to add
one: `domux project add devbox:<path>`. Without it a machine that holds nothing would not be on
screen at all.

`Model::projects_in_order` gives the same order, local first, then by host, then by name, so the
agent numbers that `cmd` and a number open (0065) keep following the Navigator. The switcher
draws the same rows, so it gets the dividers too. A filter typed in the Navigator keeps a divider
while any row under it is kept.

The mark on each header stays everywhere a machine's project is named on its own: the top bar,
`peek`, `agent list` and the agents overlay. The agents overlay orders by attention (0033), so a
machine's agents are not together there, and each of its headers still needs the mark.

## A project's name

A project's name came from the last part of its path, and nothing changed it. `project.rename`
sets it, and `domux project rename <project> <name>`, the API and `N` in the Navigator reach the
same handler. `N` opens the same name box as `n` does for a workspace. A blank name gives the
project back the name of its folder. Two projects may have the same name, as two workspaces may:
the resolver already says a name is ambiguous, and an id always works.

A rename of a machine's project is sent to that machine and run by its handler (0069), and the new name
comes back in the next tree. So both machines show it, and it survives a reconnect.

## A folder on a machine

`domux project add devbox:~/projects/foo`, typed on the laptop, registers `~/projects/foo` on
devbox. The CLI reads the path with scp's rule: a colon before any `/` means `host:path`, so
`./a:b` is still a local folder. A path on a machine that is relative is relative to that machine's
home, as scp reads it, so `devbox:projects/foo` goes out as `~/projects/foo`, and `devbox:` alone
as `~`. `ProjectAddParams` takes the host as `machine`, and the call is sent to that machine's
handler like any other change to a machine.

The laptop does not know devbox's home, so devbox's server expands the `~`. That changes
0041, where the server expanded nothing and refused a path that starts with `~`. 0041 refused it
because the server could not know what the caller meant. A server can know its own home, and
`~` and `~/` mean that home in every shell, so `project.add` now expands those two against the
home directory of the user the server runs as. `~user` is still refused, and a relative path
still is too, because the server still cannot tell which directory it was typed in.

The server checks that the host is a machine it has, so a typo is told so rather than sent
anywhere.

## An older machine

A forwarded call's params are part of the link (0069), and a 0.1.4 machine knows no
`project.rename` and refuses a path that starts with `~`. Its own refusals would say
`unknown method` and "only a shell expands", which send the reader the wrong way. So the hello
names two capabilities, `project.rename` and `project.add.home`. The local server keeps the
capabilities and the version each machine said hello with, and refuses a call the machine cannot
run before sending it: `devbox runs domux 0.1.4, which cannot rename a project; install
domux <this version> there`. `LINK_VERSION` stays 1: nothing an older build reads has changed.

## A server that `domux link` started

0010 seeds the directory a server starts in when the model holds no projects, so that a server
always has somewhere to be. That holds for a server a person started. A server that `domux link`
started was started by ssh, in a home directory nobody chose, and its seed is what made
`UBUNTU`. So `link` starts the server with `server run --no-seed`, and that server starts with
no projects. A server with no projects is already a state domux handles: `attach` offers to
register the directory it was typed in, and a machine's projects come from
`domux project add <host>:<path>` on the laptop. A server that an upgrade hands over to seeds
nothing, so a server with no projects stays empty on the way through, and so does one a person
emptied with `project remove --all`. `server restart` is a new start that a person asked for,
so it seeds as 0010 says.

## The toast

A line ssh prints while a foreground link connects is shown as `<host>: <line>`. A line that
already starts with `<host>:` is shown as it is.

## Removing a project

`X` in the Navigator removes a project, and sends the call to the machine for a machine's project. The
hint row said nothing about it. While the Navigator has the focus, the hint row now ends with
`X remove`.

## What was not chosen

- **`machine add` asks for folders after it connects.** It only helps once. `host:path` adds a
  folder on a machine at any time, with the command that already adds a local one.
- **A heading for the local projects too.** With no machines it would change every Navigator for
  nothing. Local projects coming first, unheaded, says the same thing.
- **Expanding `~` on the laptop.** The laptop would need devbox's home, which no message
  carries. devbox knows it.
- **A rename that is only the laptop's.** devbox's tree carries the name, so a name kept only
  in the copy would be overwritten by the next tree, and devbox's own Navigator would still
  say `UBUNTU`.

## Consequences

- With no machines, the Navigator, the switcher and every frame are what they were.
- A machine's projects are together, under its name, and its empty state says how to fill it.
- `project.rename` and `project.renamed` are new in the API. `N` in the Navigator is new.
- `project.add` reads `~` and `~/...`, and takes `machine`.
- A laptop on this version linked to a 0.1.4 machine refuses rename and `host:path` with a sentence
  that names the machine's version. Everything else works as before.
