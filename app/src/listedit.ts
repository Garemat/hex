// One pattern for every list people add to in Settings (docs/UI.md): kits,
// agents, routing rules, custom tools, project layouts. Each row: its name
// and a one-line summary, then Edit (its fields open in place, under it),
// remove (with Undo), and up/down where order matters; "+ Add …" at the end.

import { h, toast } from "./ui";

export interface ListRow {
  key: string;
  name: string | HTMLElement;
  summary: string;
  /** A small tag after the name ("yours", "changed"). */
  tag?: string;
  /** Its fields, shown under it when open. */
  editor?: () => HTMLElement;
  /** Instead of fields: one thing to do (open its file). */
  action?: { label: string; run: () => void };
  /** Remove it now; `undo` puts it back. */
  remove?: { run: () => void; undo?: () => void; label?: string };
}

export interface ListOptions {
  /** What the list is, for screen readers ("Your sandbox kits"). */
  label: string;
  rows: ListRow[];
  /** The row open for editing (`""`: the new item's form). */
  open: string | null;
  setOpen: (key: string | null) => void;
  /** Order matters: up/down on each row. */
  move?: (index: number, by: number) => void;
  add?: { label: string; run: () => void; form?: () => HTMLElement };
  empty: string;
}

export function listEditor(o: ListOptions): HTMLElement {
  const list = h("div.le", { role: "list", "aria-label": o.label });
  o.rows.forEach((r, i) => {
    const open = o.open === r.key;
    const acts = h("div.le-acts");
    if (o.move) {
      const up = h("button.icon-btn", { type: "button", "aria-label": `Move ${text(r.name)} up`, title: "Move up" }, "↑") as HTMLButtonElement;
      const down = h("button.icon-btn", { type: "button", "aria-label": `Move ${text(r.name)} down`, title: "Move down" }, "↓") as HTMLButtonElement;
      up.disabled = i === 0;
      down.disabled = i === o.rows.length - 1;
      up.addEventListener("click", () => o.move!(i, -1));
      down.addEventListener("click", () => o.move!(i, 1));
      acts.append(up, down);
    }
    if (r.editor) {
      const edit = h("button.btn.small", { type: "button", "aria-expanded": String(open) }, open ? "Done" : "Edit");
      edit.addEventListener("click", () => o.setOpen(open ? null : r.key));
      acts.append(edit);
    } else if (r.action) {
      const act = h("button.btn.small", { type: "button" }, r.action.label);
      act.addEventListener("click", r.action.run);
      acts.append(act);
    }
    if (r.remove) {
      const { run, undo, label } = r.remove;
      const x = h("button.icon-btn.le-x", { type: "button", "aria-label": `Remove ${text(r.name)}`, title: label ?? "Remove" }, "×");
      x.addEventListener("click", () => {
        if (open) o.setOpen(null);
        run();
        toast(`Removed ${text(r.name)}`, undo ? { label: "Undo", run: undo } : undefined);
      });
      acts.append(x);
    }
    const row = h(
      `div.le-row${open ? ".open" : ""}`,
      { role: "listitem" },
      h("div.le-main", {}, h("span.le-name", {}, r.name, r.tag ? h("span.chip.agent-tag", {}, r.tag) : ""), r.summary ? h("span.le-sum", {}, r.summary) : ""),
      acts,
    );
    list.append(row);
    if (open && r.editor) list.append(h("div.le-edit", {}, r.editor()));
  });
  if (!o.rows.length && o.open !== "") list.append(h("p.le-empty", {}, o.empty));
  if (o.add) {
    if (o.open === "" && o.add.form) {
      list.append(h("div.le-edit", {}, o.add.form()));
    } else {
      const add = h("button.le-add", { type: "button" }, `+ ${o.add.label}`);
      add.addEventListener("click", o.add.run);
      list.append(add);
    }
  }
  return list;
}

const text = (n: string | HTMLElement) => (typeof n === "string" ? n : (n.textContent ?? ""));
