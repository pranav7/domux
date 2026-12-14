# 0076: An agent row says where its pane sits in its tab

**Date:** 2026-12-14
**Status:** Accepted. Adds one cell to the agent row of 0038 and 0061.
**Decision:** Every agent row draws a pane mark, one cell after the tree line, then a blank, then
the name. The mark says where the agent's pane sits in its tab: `■` for the whole tab, `◧` and
`◨` for the left and right of a tab split side by side, `⬒` and `⬓` for the top and bottom of a
tab split one above the other, and `◫` for one of three panes or more. It is drawn in
`dim_text`. When the focused pane holds an agent and its tab holds another, the other agent's mark
is drawn in `accent`. The sidebar, the switcher and the agents overlay draw it directly before the
name, through `render::agents_box::line_one`, which `one_row` and the agents overlay's rows
share. The agents overlay draws no corner, so there the mark leads the row.

## Context

Two agents split side by side in one tab drew the same two rows as two agents in two tabs. The
author's DOMUX project had two claude rows under `main`, both in tab `t_a3c3`, and nothing said
so. 0077 makes this matter more: one workspace can now hold agents that work in different
worktrees, so the two halves of a tab can sit far apart in the agents overlay.

The author reviewed artboards of two forms before this was built: a line per tab with its agents
under it, and a mark on each agent row. The mark won because it works wherever the row is drawn,
and costs a cell rather than a row.

## The mark

- **The filled part of the square is the agent's own pane.** `■` is filled all over because the
  pane is the whole tab. `◧` is the left of two, `⬓` the bottom of two.
- **It comes from the tab's layout.** One pane is `■`. Two panes are the two halves of the split
  that holds them, in its direction. Three or more are `◫` for every pane, because one cell cannot
  draw an L shape. The mark says the layout, not the zoom: a zoomed pane keeps the mark of its
  place.
- **Every row has one.** An earlier draft left the cell blank for a whole tab, since that is the
  usual case. The author read the blank as something missing, so a whole tab draws `■`, and the
  column lines up on every row.
- **A mark the server cannot know is a blank cell.** A record whose pane the model holds in no
  tab draws a blank, not a guess. A machine's tree always carries its tabs' layouts, so an agent
  on a machine draws its mark like any other.
- **The partner's accent is the one colour.** It answers "where is the other half of this tab?"
  without moving a row. Nothing else about the row changes when a pane is focused.
- **The focused pane is each client's own**: the pane focused in the tab that client is on,
  whether the keys are in that pane or in a box. The frame's `AgentsView` is built once and
  each client draws it with its own focused pane (`AgentsView::for_client`).
- **It costs two cells of the name**, the mark and its blank. The name gives way as it does today,
  and the agent number keeps its place. The switcher's recap moves two cells in with the name,
  so it still sits under the name.

## Width

All six glyphs are one cell wide in `unicode-width` and in the Ghostty emulator, and a test in
`crates/domux-server/tests/pane_mark.rs` draws each through `GhosttyEmulator` and asserts the
cell after it. A font that draws one of them two cells wide would break the row, which is why the
test reads the emulator and not a table.

## Alternatives

- **A line per tab, with its agents under it.** Clear when both agents are under one workspace,
  and wrong when they are not: the tab line would have to appear in two places.
- **The mark in place of the tree line**, as `◧ claude`. It keeps the name where it is, but every
  agent row loses the `└` that says it sits under its workspace.
- **A blank cell for a whole tab.** Rejected in review, as above.
