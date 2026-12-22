# 0079: A pane names its terminal Ghostty

**Date:** 2026-12-22
**Status:** Accepted.
**Decision:** A pane answers XTVERSION (`CSI > q`) with `ghostty (domux)`.

## Context

A click on an OSC 8 link in a Claude Code pane did nothing. The program has the mouse there
(decision record 0044), so opening the link is the program's job. Claude Code 2.1.356 opens a
link on a plain click only in a terminal it knows to be Ghostty, which it learns from
`TERM_PROGRAM` or from the XTVERSION reply. A pane carries no `TERM_PROGRAM`, and libghostty's
default reply is `libghostty`. In any other terminal Claude Code wants a modifier on the click,
and Cmd, the one it documents for macOS, cannot travel in a terminal mouse report.

Measured by running Claude Code in a pty with `open` replaced, and clicking a link:

| terminal said | plain click | alt or ctrl click |
| --- | --- | --- |
| nothing, or `libghostty` | nothing | opens |
| `ghostty 1.2.0`, or `ghostty (domux)` | opens | opens |

## Why the query and not the variable

The emulator in a pane is Ghostty's, so the name is true. Setting `TERM_PROGRAM=ghostty` would
also say it, to every program and script that reads the environment, including ones that then
expect Ghostty's application: its config, its shell integration, its command line. The query
is asked by programs that want to know what is parsing their output, and it travels over ssh.
`(domux)` follows the name so a reader of the reply can tell the two apart.

## Consequences

- Any program may now use what it uses in Ghostty. The emulator parses it, but what domux does
  not pass to the outer terminal, such as a desktop notification, is still dropped.
- A pane on a machine is answered by the machine's emulator, so the machine needs this build.
- A program asks once, at its start. One already running keeps the answer it had.
