# 0071: A remote is called a machine

**Date:** 2026-12-08
**Status:** Accepted. Renames what decision record 0069 calls a remote. Takes the state file's
schema version to 7. Leaves `LINK_VERSION` and `upgrade::HANDOFF_FORMAT` as they were.
**Decision:** The domux server on another computer that this server links to over ssh is a
**machine**. Every name that said remote now says machine, and no old name is kept: the command
is `domux machine add|list|connect|remove`, the control API's methods and events are
`machine.*`, the `remote` field of projects and agent records is `machine`, and the Rust
modules, types and functions follow. A state file or a handover from 0.1.4 still reads.

## Context

The author chose the word for the product. A machine is the domux server on the computer at the
other end of ssh, named by its ssh host. "This machine" still means the local one. Words such as
a git remote or a remote branch are git's, and keep their name.

0.1.4 shipped remotes the same day, so nobody has scripts against `domux remote` or the
`remote.*` API yet. An alias would keep two names for one concept for good, for no one, so
there is none.

## The state file

`state.json` keeps `machines` and each project's `machine`. A file 0.1.4 wrote holds
`remotes` and `remote`, so the schema goes to version 7 and the rung `v6_to_v7` renames both
keys. The ladder is how every other change to the file's shape was read, and the new version
makes 0.1.4 refuse a file it would otherwise misread: it would ignore `machine` and draw every
project of a machine as a local one.

## The handover

The handover carries the agent records as JSON, and a record from a machine carries its host. A
0.1.4 server hands over records with `remote`, so `Agent.machine` reads `remote` as an alias
and writes only `machine`. Everything else the handover carries says nothing of remotes, and
the structure comes from `state.json` through the ladder. So a 0.1.4 server upgrades in place to
this build, and `HANDOFF_FORMAT` stays 1: a new format would make 0.1.4 refuse the upgrade and
end every pane.

## The link

No key on the link spelled remote. Frames are told apart by their kind byte, the tree's fields
name projects, workspaces, tabs, panes and agents, and no call that crosses the link is a
`remote.*` method. So the link did not change, `LINK_VERSION` stays, and a 0.1.4 server and
this build link in both directions.

## Consequences

- `domux remote ...` is an unknown command, and a `remote.*` call is an unknown method.
- `docs/remote.md` is `docs/machines.md`, and `scripts/dev/remote-check.sh` is
  `scripts/dev/machine-check.sh`.
- Decision record 0069 and the changelog for 0.1.4 still say remote: they record what was
  shipped then.
