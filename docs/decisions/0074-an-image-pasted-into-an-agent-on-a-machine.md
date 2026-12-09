# 0074: An image pasted into an agent on a machine

**Date:** 2026-12-09
**Status:** Accepted. Takes `PROTOCOL_VERSION` to 8 with `ClientMsg::PasteImages` and
`ServerMsg::TakesImages`, and adds the link capability `pane.paste_images` with
`FromLocal::PasteImages`. Does what decision 0069 left for later under "Not in this record".
Amends decision 0070, which says domux never reads the clipboard.
**Decision:** When the reader presses ctrl+v in a pane that holds an agent on a machine, the
client reads an image from this computer's clipboard and sends it. The machine saves it under
`pasted/` in its state directory and pastes the file's path into the pane, the way a terminal
pastes a dragged file. Cmd+v with only an image on the clipboard, and image files dragged onto
the terminal, take the same route. Every other pane, and every key while the clipboard holds no
image, behave as before.

## Context

An agent on this computer reads an image from the clipboard itself when the reader presses
ctrl+v: Claude Code asks the macOS pasteboard, or `wl-paste` or `xclip` on Linux. An agent on a
machine runs on another computer, which has no clipboard of the reader's, and domux carried only
keys and text over the link. The image never left this computer. The author asked for pasting
into an agent on a machine to work as it does here, with no step of its own.

## Upload and paste the path

Two tools that do the same job were read. herdr's client catches ctrl+v and an empty paste in its
remote mode, reads the clipboard with `osascript` on macOS, sends the PNG to the remote server,
which saves it in a temporary directory readable by the user alone and pastes the path. A file
dropped from Finder goes the same way. Rex uploads the image and types its remote path (0069).

The other way was to answer the agent's own clipboard read on the machine: a stand-in `xclip` and
`wl-paste` in every pane's `PATH` that asks domux for the reader's clipboard. It was turned down:

- It would put programs of domux's into every pane on a machine, where today `machine add` is the
  only thing that installs anything there.
- It covers only an agent that reads the clipboard through those programs. Codex reads it through
  a library that talks to the display server, and the machine has none.
- Any program in a pane could read the reader's clipboard at any time, which 0070 refused because
  domux has no prompt to ask with.

The upload rests on the agent reading a pasted path to an image file as an image, which Claude
Code does, as herdr relies on. Whether Codex does too was not checked when this was written; if
it does not, a Codex pane gets the path as text and can still open the file.

## Only on the reader's key, only into an agent on a machine

The clipboard is read on the reader's own key press, never because a program asked. The server
tells each client, with `ServerMsg::TakesImages`, whether a ctrl+v from it would reach a pane that
holds an agent on a machine (`Core::image_target`): the key must reach the pane
(`input::bound_for_pane`), so an open overlay, a box with the keys, the leader or a chord keeps
it, the focused pane must be a machine's, and an agent record must be on it. The client reads the
clipboard only while that is true.

- A pane of this computer needs nothing: its agent reads the clipboard itself, and ctrl+v is Vim's
  block selection.
- A pane on a machine with no agent keeps ctrl+v as a key, for Vim and the shell there.
- A ctrl+v with no image on the clipboard is sent as the key it is, so an agent's own ctrl+v
  handling, and a program that binds the key, see no difference.

The flag can be a frame late when the focus moves. `ClientMsg::PasteImages` carries what the
client would have sent without images (`PasteInstead`), and a server that finds the pane no longer
takes images handles that message instead.

## The three ways in

- **Ctrl+v.** The key the author pastes images with, and the one Claude Code reads locally.
- **Cmd+v.** Ghostty sends an empty bracketed paste for cmd+v when the clipboard holds an image and
  no text. While the pane takes images, an empty paste reads the clipboard too.
- **A dragged file.** The terminal pastes the file's path, which names a file on this computer
  that the machine does not have. A paste that is nothing but absolute paths to image files, as
  Ghostty, iTerm2 and Terminal escape them (`image::dropped_paths`), sends those files when every
  one is an image here, and is pasted as text otherwise.

## Reading the clipboard

On macOS, `osascript` asks for the clipboard as `«class PNGf»` and writes it to a file of the
client's own in the temporary directory, which the client reads and deletes. AppleScript converts
the clipboard to PNG when it holds another image type it can convert. On Linux, `wl-paste` under Wayland or `xclip` under
X11 lists the clipboard's types, and the first of PNG, JPEG, GIF and WebP is read. A session with
no display, such as a client over ssh, reads nothing, and ctrl+v is a key. A tool gets three
seconds. The format is read from the bytes, never from a name.

A paste carries at most 32 MiB (`image::MAX_PASTE_BYTES`). A larger clipboard puts a line on the
hint row and sends nothing. A frame stops at 64 MiB, and agents shrink an image well below this.

## On the machine

`FromLocal::PasteImages` names the pane and carries the images as raw bytes, not JSON. The machine
writes each to `pasted/<millis>-<n>.<ext>` under its state directory (`paths::pasted_dir_under`),
through `.tmp` and a rename, mode 0600 in a directory of mode 0700, and pastes the paths into the
pane through its own emulator, so a program that asked for bracketed paste gets one. Spaces in a
path are escaped with a backslash, as a terminal does for a dragged file.

The state directory rather than `/tmp`, because every file domux writes lives under the names in
`domux_core::paths`. Each paste deletes the files more than a day old (`pasted::KEEP`), read from
the time in their names, so a file this code did not name is never touched. A day covers a prompt
left half written overnight; the agent has read the file once the turn is sent.

## A machine on an older build

A machine whose hello does not name `pane.paste_images` cannot read the frame. The paste is
refused before it is sent, with the sentence `Links::lacks` writes for every such call:
"devbox runs domux 0.1.5, which cannot paste an image; install domux <version> there".
