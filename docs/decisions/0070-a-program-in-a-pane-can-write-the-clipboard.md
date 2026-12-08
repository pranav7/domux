# 0070: A program in a pane can write the clipboard

**Date:** 2026-12-08
**Status:** Accepted. Amends decision record 0044, which says domux reads no OSC 52 from a pane.
**Decision:** A program in a pane that writes the clipboard with OSC 52 reaches the reader's
clipboard. The emulator under the pane takes the write, and the server sends its text as
`ServerMsg::Clipboard` to every client whose screen shows the pane, or, when no screen shows it,
to the client with the latest input. The client writes it to its terminal with the same OSC 52
writer that copy mode uses. A program that asks to read the clipboard gets no answer.

## Context

A program in a pane wrote OSC 52 and domux dropped it. The case that shows it most is ssh: in a
pane that runs ssh to another machine, a tool on that machine that stands in for `pbcopy` or
`xclip` writes OSC 52, because that machine has no clipboard of its own to write. Its bytes come
back through ssh into the pane, and domux kept them. The laptop's clipboard was never written.

Until now only copy mode sent `ServerMsg::Clipboard`. libghostty-vt already parses OSC 52 and
offers a callback for each clipboard write, with the text decoded from base64. domux did not
register it, so libghostty dropped every write.

## Write only

A write puts text the program already has on the reader's clipboard. A read hands the program
whatever the reader copied last, which can be a password copied in another application. A
program in a pane is often one domux cannot see the end of: a remote shell, a script, a file
being printed. Reading the clipboard would let any of them take what the reader copied without
asking, and domux has no prompt to ask with.

So the read callback stays unregistered. libghostty then answers a read query with nothing, and
the program sees a terminal that does not support reads, which every OSC 52 program handles.

Only the standard clipboard's plain text is passed on. The client's writer writes the standard
clipboard, macOS has no primary selection, and `ServerMsg::Clipboard` carries a string. A write
to the selection or primary clipboard, a request to clear the clipboard, and text that is not
UTF-8 are dropped.

## Which client gets it

Several clients can be attached, and each one is a terminal with its own clipboard.

- **Every client that shows the pane.** A client shows a pane when its current tab holds the pane
  and the tab is not zoomed on another pane. This is the rule the bell uses, narrowed by zoom.
  The reader who just pressed the key that copied is looking at the pane, so the text arrives
  where they are.
- **The client with the latest input, when no client shows the pane.** A program can copy after
  the reader has moved to another tab, for example when a long command ends. The client with the
  latest input is the one the reader is most likely at, and it is the client the API already
  uses when a call names none.

Sending to every attached client was considered and rejected: a second client left attached on
another machine would have its clipboard overwritten by a pane its reader cannot see.

Sending only to the client with the latest input was considered and rejected too: two clients
on the same pane are two readers looking at it, and either may be the one who copied.

## A pane on another machine

The rule needs nothing for ssh. Every byte a pane's program prints passes through the pane's
emulator, whether the program runs on this machine or on a machine reached over ssh, so an OSC 52
that a remote tool writes is taken in the same place as a local one. There is no remote side to
install and no change to the attach protocol.

## Consequences

- A copy in a remote tool, in a remote Neovim with an OSC 52 clipboard provider, or in a program
  inside a pane on this machine, reaches the clipboard of the terminal domux runs in.
- The terminal decides the rest. A terminal that refuses OSC 52 writes, or asks first, does so
  for these writes as it does for copy mode's. A client whose terminal does not take OSC 52 falls
  back to its own clipboard tool and reports `ClipboardFailed` as before.
- Claude Code copies with the desktop's own tool and writes OSC 52 as well (0044). On this
  machine the clipboard is now written twice with the same text.
- A program can put text on the clipboard without the reader's say. That is what OSC 52 is, and
  Ghostty and tmux with `set-clipboard on` allow the same.
- A write that arrives while no client is attached is dropped.
