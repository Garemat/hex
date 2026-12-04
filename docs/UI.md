# hex UI guide

How hex's dialogs and settings are built, so that a new option is one
entry rather than a redesign. Written 2026-12-04, from the cast dialog
and Settings review (mockups: the "hex cast & settings" canvas).

Sources checked (2026-12-04):
- Microsoft, *Guidelines for app settings* (Windows, updated 2026-04).
- GNOME HIG, *Boxed lists*. (GNOME's preferences page has moved; not read.)
- VS Code, *Settings* UX guidelines and the `contributes.configuration`
  schema; *Quick picks* UX guidelines.
- Apple's settings page didn't load; nothing here relies on it.

Where they disagree, the choice made for hex is said below.

## Principles

1. **The files are the truth.** Settings live in `settings.toml`,
   `spells.toml`, `agents.toml` and `sandbox.md`. The UI is a view of
   them; editing a file by hand works and shows up in the UI.
2. **Changes apply as you make them.** No Save or OK button (Microsoft:
   "immediately reflect the change"). The footer says where it's saved.
3. **Describe a setting once, as data; draw it with a shared renderer.**
   Adding an option means adding one entry (VS Code's model). Bespoke
   editors only where a row can't do it (below).
4. **Keyboard first.** Every dialog can be driven without the mouse;
   the common path is the default, so Enter does it.
5. **Explain, don't hide, what doesn't apply here.** An option that
   doesn't fit the current choice is shown disabled with the reason
   (Microsoft). An option that can *never* apply in this context (the
   cloud's size on This machine) isn't shown at all.
6. **Defaults are chosen so most people never open the page.**
   (Microsoft: smart defaults, few settings; VS Code: every setting has
   a default.)

## Settings: structure

Settings is its own screen over the whole window, opened from the cog
at the bottom of the sidebar (its dot shows whether hexd is connected)
or `Ctrl+,`. Pages are listed on the left, with search above them and
hex's version and hexd's connection below; the open page is a readable
column on the right, its groups drawn as cards. A round × with "ESC"
under it closes it; Esc clears the search first.

Three levels at most: **page → group → row**.

| Group | Pages |
|---|---|
| Look and feel | Appearance, Keyboard, Gestures and links, Project layouts |
| Work | Assistant, Agents, Reviews, Sandboxes, Custom tools |
| hex | Usage, Startup |

- A page holds groups under short headings, one column, top to bottom.
- Page and group names are nouns, one or two words, without "settings"
  (Microsoft: "Accounts", not "Account settings"; VS Code: no
  "Settings"/"Configuration" in titles).
- Aim for a handful of rows per group. When a group passes about eight,
  split it, or move rare rows under a **More** row that expands in
  place (one level only; Microsoft's expander, GNOME's expander row).
- A page that grows past about four groups is two pages.

### Search

A search box at the top of the nav filters every page by label, help
text and key, and lists the matching rows under their page names.
With settings described as data this is a filter over the registry.
A **Changed** filter shows rows that differ from their default, each
with a reset button.

## Settings: the registry

Each simple setting is one entry in `SETTINGS` in
`app/src/settingsSchema.ts`; the hand-built editors are listed in its
`EXTRAS` so search finds them too:

```ts
{
  key: "sandbox.cloud_idle_minutes",   // its place in settings.toml
  page: "sandboxes",
  group: "Docker cloud",
  order: 20,                           // within the group; gaps of 10
  label: "Pause when idle",
  help: "Stops billing; your next key starts it again",
  type: { choice: [[0, "Never"], [5, "after 5 minutes"], [15, "after 15 minutes"]] },
  default: 5,
  when: () => cloudReady() || "Docker cloud isn't set up",  // optional
  more: false,                         // under the group's More row
}
```

- `type` picks the row: `bool`, `choice`, `number` (min, max, unit),
  `text`, `path` (with Browse), `secret` (never shown back), `lines`
  (a text box; e.g. `sandbox.md`), `list` (see below).
- `when` returns `true`, or the reason it's disabled, shown in place of
  the help text.
- `help` is one line. Longer explanations go behind a **Learn more**
  link to the docs (VS Code: no long descriptions; link the docs).
- The Rust settings structs keep their doc comments; the registry's
  `help` is the user-facing line. A test in the app's `config.rs`
  checks every registry key and default against the Rust `Settings`
  defaults, so neither can drift.

### Row patterns

| Pattern | Use for | Layout |
|---|---|---|
| Toggle row | on/off | label and help left, switch right; clicking the row flips it |
| Choice row | one of a few | dropdown right. Up to 3 short options that are worth seeing at once: segmented buttons instead |
| Value row | number, text, path | input right, about 200 px |
| Text box row | a page of text (`sandbox.md`) | label and help above, box full width, file path below |
| Link row | opens a sub-view or file | label left, `›` right |
| Action row | runs something now | button right, labelled with the verb ("Reset", "Open folder…") |

One control per row, at most two (GNOME).

### Lists

One pattern for every list people add to (kits, agents, routing rules,
custom tools, project layouts):

- Rows in a bordered list, one per item: name and a one-line summary
  left, **Edit** and **×** right.
- **Add …** at the end of the list (GNOME's add row).
- Order that matters (tool order, kit layers): up/down buttons on the
  row. Drag can come later, but the buttons stay (GNOME: move up/down
  are required for accessibility).
- **Edit** opens the item's fields in place, under its row, as
  ordinary rows from the registry's item schema.
- Removing asks nothing; a toast offers **Undo** for a few seconds.

### Bespoke editors

Only where rows can't express it, each written once:
- tool order (limits bars, reordering);
- the agent editor (provider, model per tool, effort, instructions);
- keyboard shortcuts (capture);
- themes (preview cards).

## Copy

- Labels name what people recognise, in sentence case: "Pause when
  idle", not "cloud_idle_minutes" or "Idle Timeout".
- Help says what happens, in a short sentence, without "this setting".
- A disabled row's reason says what would make it available: "Teams
  run here or in a local sandbox".
- Buttons are verbs; a button that opens another view ends with "…".
- Money: say when something is billed, where it's chosen.

## Contrast

Small grey text uses `--faint`, set in each theme to reach 4.5:1 on
its panel colour (Graphite: `#828389`, was `#66676d` at 3:1). Labels
in `--muted`. Don't go lower for text people must read.

## The cast dialog

Same rules, plus keyboard flow, since it's used many times a day.

**Layout** (top to bottom): runs-on tabs; Project; Branch; Spell; Plan
it first; the cast button. Kits, size and billing appear only on the
tabs they belong to.

**From the shortcut to a running session without the mouse:**

1. The shortcut opens it on **This machine**, with the project of the
   focused pane (else the most recent) and **Main clone** selected.
   The spell is the router's pick.
2. **Enter casts.** That's the whole path for most sessions.
3. To change something first:
   - `Ctrl+1/2/3`: This machine, Docker sandbox, Docker cloud.
   - Typing goes to the project picker: it opens, filters as you type,
     `↑`/`↓` move, Enter picks and closes it (focus returns to the
     cast button).
   - `Tab` moves through Branch, Spell and Plan it first; arrows choose
     within a group; Space ticks.
   - `Ctrl+N`: New worktree, with the branch name box focused.
4. Esc closes the picker if it's open, else the dialog.

**Branches: work starts on the main clone; the worktree comes when the
work is known.**
- **Cast** defaults to Main clone. A new worktree, with its branch
  name box, is still one key away (`Ctrl+N`) for when you know the
  branch already.
- **Plan it first** on the main clone is the usual path for real work.
  When you press **Build**, hex creates the worktree: `PLAN.md` copied
  in, and the builder started there, on the planner's runtime.
- **The branch name** is a text field on the Build card, filled in as
  `<type>/<slug of the plan's title>` and editable before you confirm.
  The type is the plan's `kind`, which the planner gives when it saves
  the plan: one of the commit types (feat, fix, docs, chore, refactor,
  perf, test, ci, build, style); `feat` when it doesn't say. Checked
  against the same branch rules as the cast dialog.
- **The assistant** already creates the worktree when it starts work.
- **Docker cloud** always works on a branch: New branch or Existing
  branch, no Main clone.
- A plain session on the main clone can't commit there (the pre-commit
  hook). Moving such a session into a worktree is not offered yet.

**Data, not layout:** the tabs come from the runtimes hexd reports,
the spells from the installed tools, and what each tab offers from
what that runtime supports. A new runtime or tool adds entries, not
markup.

## As built (2026-12-04)

1. Settings as its own screen, from the sidebar's cog; Agents split
   into Agents, Reviews and Sandboxes; `sandbox.md` editable there.
2. The registry (`settingsSchema.ts`), search, and Changed from default.
   Pages still drawn by hand move onto the registry as they're touched.
3. The cast dialog: tabs, project picker, keyboard flow, Plan it first.
4. Build makes the worktree: `save_plan` takes a `kind`; on the main
   clone both Build buttons ask for the branch (`buildbranch.ts`), and
   hexd creates the worktree, saves the plan there, moves the piece of
   work over and starts the builder on the planner's runtime
   (e2e: `a_plan_on_the_main_clone_is_built_on_a_new_branch`).

Since then (same day): the assistant's build tool builds a main-clone
plan on its own branch too; every list uses `listedit.ts`; the routing
switch points, gestures, the assistant's provider, tool, model and
server, and the org kit are registry entries (with `shown`, `also` and
named custom controls for the model and tool pickers); the cast
dialog's sandbox tab lists the kits (`SandboxKits`). Still drawn by
hand, on purpose: themes, shortcuts, tool order, the agent editor, the
API key and connection test, sandbox notes, and Startup.