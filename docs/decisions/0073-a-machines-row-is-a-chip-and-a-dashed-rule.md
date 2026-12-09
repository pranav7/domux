# 0073: A machine's row is a chip and a dashed rule, and its projects move in

**Date:** 2026-12-09
**Status:** Accepted. The author chose the layout from `0073-data/machine-row.html`. Changes the
divider of decision record 0072 into the machine's row, and adds the role `machine_background`.
The order of the sections, the globe and the host, and the dimming stay as 0072 has them.
**Decision:** The row over a machine's projects in the Navigator and the switcher is the machine's
row. It is left aligned: the globe, a blank, the host and a blank sit on a chip in the new ground
`machine_background`, and a dashed rule in `Rule` runs from the chip to the edge. A blank row sits
under it. The machine's projects, with their workspaces and agents, move in by two cells.

## Context

The author looked at the divider of 0072 in a real Navigator and named two problems:

- The machine's name sat on the first project's header. No blank row parted `devbox` from
  `AUDREY-APP`, so the two read as one block.
- Rules stood close together. The divider had a rule on each side of the name, and the header
  under it had one more. Nowhere else in the Navigator do two ruled rows touch, because every
  project holds `main` under its header.

The divider also started its text after a leading rule, so the machine's name did not stand in
the column where the names of projects stand.

## The machine's row

The layout the author chose, at 34 cells:

    NOTES ──────────────────────────
      main

     devbox  ╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌╌

      AUDREY-APP ─────────────────────
        main
        └ remote-ssh-updates ◉         5

- The chip is the globe, a blank, the host and a blank. It starts in the blank cell that the box
  keeps at its left edge, so the globe stands in the first cell of a header's text, as the
  selected row's fill reaches that cell too. The row says so through `ListRow.lead`, the style of
  that cell.
- The globe is in `dim_text` and the host in `soft_text`, the roles a machine's mark takes
  everywhere else. Nothing is bold.
- A blank on no ground and then the rule follow the chip. The rule is `╌` (U+254C) in `Rule`, as
  many as fill the row.
- A box too narrow for all of it drops the rule first. Then the host is shortened with `…`, then
  it goes, and the globe is the last cell to go. The chip keeps the blank after the globe while
  it fits.
- A machine whose link is down dims the row with the rows under it. The dimming step mixes the
  chip's ground toward the terminal's too.
- A machine with no project keeps its row. After a blank row, one line in `faint_text` says
  `domux project add devbox:<path>`, in the cell where a project's header starts.

## The blank row and the indent

One blank row sits under the machine's row, and the projects of the machine move in by
`INDENT`, two cells, as a workspace moves in under its header. The host starts in the same cell
as the names of those projects, so the machine reads as their parent. Under the divider of 0072,
a second project on the machine looked like a local one.

The rows build to the room they have left, which is the box's width less two, and then move in,
so every text keeps its own budget. A filter keeps the machine's row and the blank row under it
while it keeps any row under them (`filter_rows`).

## The ground

The chip needs a ground that is lighter than the sidebar and darker than the selected row.
`machine_background` is a new role: a ground that the guards keep a step from
`overlay_background`, as they do for `fill`. In the built-in `domux` theme it is `#282839`. In
`terminal` it is `blend 1/18`, half of `fill`'s `blend 1/9`.

Two existing grounds do not fit:

- `fill` is the selected row's ground. A chip on it looks selected.
- `top_bar_background` is `shade 1/5` in the built-in themes, but a theme can set it to the
  sidebar's own ground, and in a screenshot the author sent the top row has the same ground as
  the sidebar. The chip would not show.

The text roles are not held to their floor on `machine_background`, as they are not on `fill`.
The chip sits a small step from the ground they are held on.

## The rule

The rule is dashed, not solid, so the machine's row and the project header under it do not read
as a ladder of the same line. `╌` is a box drawing character, so every terminal that draws `─`
draws it, and it needs no change to the protocol.

## What was not chosen

- **A solid rule with a blank row under it.** It fixes the gap but leaves two ruled rows close
  together.
- **A caption with no rule.** The caption is as far from the project above as from the one it
  names, so spacing alone does not say which it belongs to.
- **A curly rule.** A curly underline (SGR `4:3`) needs a style field on the wire cell, which
  carries an underline colour only, and the client's frame writer would emit it itself, because
  ratatui has one underline style. The Linux console and macOS Terminal do not draw it. That is
  a protocol change for a texture.
- **A row of `~`.** Every font draws it, but next to a project name it reads as a home directory
  path.
- **A chip on `fill` or `top_bar_background`.** See The ground.

## Consequences

- With no machines, every frame is what it was.
- `ListRow.divider`, `ListRow::divider` and `render::projects_box::divider` are `machine_row`.
  `ListRow.lead` and `ListRow::with_lead` are new.
- A theme file may set `machine_background`. A theme that does not takes it from the theme it
  extends, so a theme written before this keeps working and shows the chip. `docs/themes.md`
  lists the role.
- The switcher draws the same rows on `overlay_background`, so the guard keeps the chip a step
  from that ground too.
- A machine's project has two cells less width in the Navigator.
- `docs/decisions/0073-data/machine-row.html` is the artboard the author reviewed. Where it and
  this record disagree, the artboard shows what the author chose to see.
