# 0070: A program in a pane can write the clipboard

**Date:** 2026-12-08
**Status:** Accepted. Amends decision record 0044, which says domux reads no OSC 52 from a pane.
Takes `PROTOCOL_VERSION` to 7 with `ServerMsg::ClipboardFromPane`.
**Decision:** A program in a pane that writes the clipboard with OSC 52, OSC 1337 Copy or the
Kitty clipboard protocol (OSC 5522) reaches the reader's clipboard, by OSC 52 only. The emulator
under the pane takes the write, and the server sends its text as `ServerMsg::ClipboardFromPane`
to every client whose screen shows the pane, or, when no screen shows it, to the client with the
latest input. A client whose terminal takes OSC 52 writes it there; any other client drops it
and says nothing. A program that asks to read the clipboard is not given it.

## Context

A program in a pane wrote OSC 52 and domux dropped it. The case that shows it most is ssh: in a
pane that runs ssh to another machine, a tool on that machine that stands in for `pbcopy` or
`xclip` writes OSC 52, because that machine has no clipboard of its own to write. Its bytes come
back through ssh into the pane, and domux parsed them and passed nothing on. The laptop's
clipboard was never written.

Until now only copy mode sent a clipboard message. libghostty-vt already parses OSC 52, OSC 1337
Copy and OSC 5522, and offers one callback for a write in any of them, with the text decoded.
domux did not register it, so libghostty dropped every write.

## Write only

A write puts text the program already has on the reader's clipboard. A read hands the program
whatever the reader copied last, which can be a password copied in another application. A
program in a pane is often one domux cannot see the end of: a remote shell, a script, a file
being printed. Reading the clipboard would let any of them take what the reader copied without
asking, and domux has no prompt to ask with.

So the read callback stays unregistered. libghostty then answers an OSC 52 read with nothing,
which every OSC 52 program handles, and answers an OSC 5522 read with `EPERM`.

## What is kept

Only the standard clipboard's plain text is passed on. The client writes the standard clipboard,
macOS has no primary selection, and the message carries a string. The emulator answers a write
that keeps nothing as unsupported, which an OSC 5522 program reads as `ENOSYS` and OSC 52 and
OSC 1337 discard. That covers a write to the selection or primary clipboard, a request to clear
the clipboard, a write whose only representations are not plain text, such as an OSC 5522 write
of `text/html` alone, and text that is not UTF-8.

A write is at most 8 MiB of text (`CLIPBOARD_MAX_BYTES`). That is libghostty's cap on one OSC
sequence, so an OSC 52 or OSC 1337 write never reaches it. An OSC 5522 write is built from many
sequences and libghostty lets it grow to 64 MiB by default, which no frame can carry to a client
(`proto::MAX_FRAME`), and a message the socket cannot frame ends that client's stream. So the
emulator sets libghostty's limit to the same 8 MiB, libghostty fails a longer write with
`EFBIG`, and the callback drops anything longer as well.

## Only by OSC 52

Copy mode falls back to `pbcopy`, `wl-copy` or `xclip` when the client's terminal does not take
OSC 52, and puts `ClipboardFailed` on the hint row when there is no route at all. A write from a
pane does neither, for two reasons:

- **The terminal stays in charge.** A terminal that does not take OSC 52 has said that programs
  may not write its clipboard. Writing it anyway through the desktop's own tool would go around
  that, for a program the reader never asked to copy anything.
- **A program can write in a loop.** One process per write, and a hint per failure, is a cost
  the reader pays for a program they did not start the copy in.

So the server sends a message of its own, `ServerMsg::ClipboardFromPane`, and the client writes
it with OSC 52 when its capabilities say the terminal takes it, and drops it otherwise. A
separate message was chosen over a field in the hello or a flag on `ServerMsg::Clipboard`
because the client already holds the one fact the choice needs, and copy mode's message keeps its
meaning. It changes a message shape, so `PROTOCOL_VERSION` goes to 7.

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
install. A remote pane in the Navigator (0069) is fed from the link rather than a PTY, and its
output's clipboard writes go through the same path as a local pane's.

## Consequences

- A copy in a remote tool, in a remote Neovim with an OSC 52 clipboard provider, or in a program
  inside a pane on this machine, reaches the clipboard of the terminal domux runs in, when that
  terminal takes OSC 52.
- A terminal that refuses OSC 52 writes, or asks first, does so for these writes as it does for
  copy mode's. A client whose terminal does not take OSC 52 gets no write from a pane, and no
  hint says so.
- Claude Code copies with the desktop's own tool and writes OSC 52 as well (0044). On this
  machine the clipboard is now written twice with the same text.
- A program can put text on the clipboard without the reader's say. That is what OSC 52 is, and
  Ghostty and tmux with `set-clipboard on` allow the same.
- A write that arrives while no client is attached is dropped, and is not kept for the next
  client.
- A client and a server on either side of protocol 7 refuse each other with the restart
  sentence, as at every bump.
