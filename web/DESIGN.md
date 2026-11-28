# Design: Quark dashboard

Gluon's sibling. Same family rules (state in one plain sentence, the StateLine glyph, no pills,
sodium only for "needs you", red always with a glyph or words, flat surfaces, shadows only on
what floats), with its own identity.

## Identity

- **Mark:** the line a Feynman diagram draws for a quark: a straight line between two vertices
  with its arrow at the middle (`src/brand/Mark.tsx`). Gluon's mark is the curly line that binds
  them.
- **Signature:** quark lines carry traffic. The sign-in plate draws devices and servers joined
  through this one; the Overview's flow (`src/ui/Flow.tsx`) shows devices, this server and other
  servers with arrows that travel at the pace of the traffic and stop when idle or under reduced
  motion.
- **Shell:** a deep indigo rail (`--rail`) in both themes; content on a cool paper ground
  (`--ground`, light) or graphite (dark). The one accent is charge blue (`--charge`): primary
  buttons, selection, focus, the traffic line. Sodium (`--attn`) and fault (`--fault`) keep
  Gluon's meanings.
- **Type:** Archivo (variable width) for everything, condensed (80 to 90%) for headings and
  figures; Atkinson Hyperlegible Mono (shared with Gluon) for paths, addresses in settings, and
  config.

## Rules

- Page headings carry information, never the nav label: "2 things need you.", "15 people",
  the signed-in JID. Settings has a visually hidden heading.
- Every changing number uses tabular figures.
- No border on one side of anything; separation is spacing and tonal steps.
- Motion: `--ease-out` 150 to 250 ms for UI, `--ease-drawer` for sheets, `--motion` is 0 under
  reduced motion (fades stay, travel goes). Pages reached by a click settle in; keyboard and
  first loads appear at once. Skeletons wait 120 ms. Options that open under a setting's switch
  ease in (`@starting-style`); those already open when the page loads don't. A row removed optimistically fades out in
  place, then the rows below, the edge of their surface and the sections after it glide up together
  (WAAPI, `src/routes/keys.tsx`); a rolled-back row fades back in.
- Copy follows Gluon's `docs/COPY.md`: verb-first buttons, errors say what happened and what to do,
  no em dashes, no exclamation marks.
- Phone: the rail becomes a top bar and a swipeable drawer; dialogs become bottom sheets; every
  control is 44px tall on coarse pointers.
