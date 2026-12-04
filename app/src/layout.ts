// Split-layout trees and the workspace (tabs) they live in.
//
// Everything here is pure data manipulation, so it is unit tested
// (layout.test.ts) and shared with nothing DOM-related. Layout functions
// return new trees; workspace functions mutate the workspace in place.

import type { DocRef, Layout, PaneNode, SplitDir, SplitNode, Tab, WorkInfo, Workspace } from "./protocol";

export type Zone = "left" | "right" | "top" | "bottom" | "center";

/** Smallest share a split child can be resized to. */
export const MIN_SHARE = 0.08;

let seq = 0;
export function newId(prefix: string): string {
  seq += 1;
  return `${prefix}-${Date.now().toString(36)}-${seq.toString(36)}${Math.random().toString(36).slice(2, 6)}`;
}

export const pane = (session: string | null = null): PaneNode => ({ type: "pane", id: newId("p"), session });

export function split(dir: SplitDir, ...children: Layout[]): SplitNode {
  return { type: "split", dir, children, sizes: children.map(() => 1 / children.length) };
}

export const PRESETS = {
  single: () => pane(),
  columns: () => split("row", pane(), pane()),
  stack: () => split("row", pane(), split("col", pane(), pane())),
  quad: () => split("col", split("row", pane(), pane()), split("row", pane(), pane())),
} satisfies Record<string, () => Layout>;
export type Preset = keyof typeof PRESETS;

export function panes(node: Layout | null, out: PaneNode[] = []): PaneNode[] {
  if (!node) return out;
  if (node.type === "pane") out.push(node);
  else for (const c of node.children) panes(c, out);
  return out;
}

export const findPane = (node: Layout | null, id: string) => panes(node).find((p) => p.id === id);
export const paneShowing = (node: Layout | null, session: string) => panes(node).find((p) => p.session === session);

/** A split's sizes, repaired to one positive share per child summing to 1. */
export function sizesOf(node: SplitNode): number[] {
  const n = node.children.length;
  const raw = node.sizes;
  if (!raw || raw.length !== n || raw.some((x) => !(x > 0))) return node.children.map(() => 1 / n);
  const total = raw.reduce((a, b) => a + b, 0);
  return raw.map((x) => x / total);
}

/** Drop empty splits, collapse single-child splits, merge same-direction nesting. */
export function normalize(node: Layout | null): Layout | null {
  if (!node || node.type === "pane") return node;
  const shares = sizesOf(node);
  const kids: Layout[] = [];
  const sizes: number[] = [];
  node.children.forEach((child, i) => {
    const c = normalize(child);
    if (!c) return;
    if (c.type === "split" && c.dir === node.dir) {
      const inner = sizesOf(c);
      c.children.forEach((cc, j) => {
        kids.push(cc);
        sizes.push(shares[i] * inner[j]);
      });
    } else {
      kids.push(c);
      sizes.push(shares[i]);
    }
  });
  if (kids.length === 0) return null;
  if (kids.length === 1) return kids[0];
  const total = sizes.reduce((a, b) => a + b, 0);
  return { type: "split", dir: node.dir, children: kids, sizes: sizes.map((s) => s / total) };
}

function map(node: Layout, f: (p: PaneNode) => Layout | null): Layout | null {
  if (node.type === "pane") return f(node);
  return normalize({ ...node, children: node.children.map((c) => map(c, f)).filter((c): c is Layout => c !== null) });
}

export function removePane(node: Layout | null, id: string): Layout | null {
  return node && map(node, (p) => (p.id === id ? null : p));
}

export function setSession(node: Layout | null, id: string, session: string | null): Layout | null {
  // A pane that gets another session stops following its piece of work.
  return node && map(node, (p) => (p.id === id ? { ...p, session, doc: null, work: null } : p));
}

/** Put `incoming` at `zone` of pane `target`: the centre replaces its session, an edge splits it. */
export function insertAt(node: Layout, target: string, zone: Zone, incoming: PaneNode): Layout {
  const out = map(node, (p) => {
    if (p.id !== target) return p;
    if (zone === "center") return { ...p, session: incoming.session, doc: incoming.doc ?? null, work: incoming.work ?? null };
    const dir: SplitDir = zone === "left" || zone === "right" ? "row" : "col";
    return zone === "left" || zone === "top" ? split(dir, incoming, p) : split(dir, p, incoming);
  });
  return out ?? incoming;
}

/** The split at `path` (child indices from the root). */
export function splitAt(node: Layout | null, path: number[]): SplitNode | null {
  let cur = node;
  for (const i of path) cur = cur?.type === "split" ? cur.children[i] : null;
  return cur?.type === "split" ? cur : null;
}

/** Move the divider after child `index` of the split at `path` by `delta` (a share of that split). */
export function resizeAt(node: Layout, path: number[], index: number, delta: number): Layout {
  const target = splitAt(node, path);
  if (!target || index < 0 || index >= target.children.length - 1) return node;
  const sizes = sizesOf(target);
  const pair = sizes[index] + sizes[index + 1];
  const a = Math.min(pair - MIN_SHARE, Math.max(MIN_SHARE, sizes[index] + delta));
  sizes[index] = a;
  sizes[index + 1] = pair - a;
  const rebuild = (n: Layout, depth: number): Layout => {
    if (n.type === "pane") return n;
    if (n === target) return { ...n, sizes };
    return { ...n, children: n.children.map((c, i) => (i === path[depth] ? rebuild(c, depth + 1) : c)) };
  };
  return rebuild(node, 0);
}

/* ---------- workspace (tabs) ---------- */

export function newTab(name: string, layout: Layout | null = null): Tab {
  return { id: newId("t"), name, layout, focused: panes(layout)[0]?.id ?? null };
}

/** Repair a workspace from disk or another window so the GUI can rely on it. */
export function sanitize(ws: Workspace | null | undefined): Workspace {
  const tabs: Tab[] = (ws?.tabs ?? []).map((t) => {
    const layout = normalize(t.layout ?? null);
    const focused = t.focused && findPane(layout, t.focused) ? t.focused : (panes(layout)[0]?.id ?? null);
    return { ...t, layout, focused };
  });
  if (tabs.length === 0) tabs.push(newTab("Tab 1"));
  const active = Math.min(Math.max(0, ws?.active ?? 0), tabs.length - 1);
  return { tabs, active };
}

export const activeTab = (ws: Workspace) => ws.tabs[ws.active];
export const tabShowing = (ws: Workspace, session: string) => ws.tabs.findIndex((t) => paneShowing(t.layout, session));

function setLayout(tab: Tab, layout: Layout | null) {
  tab.layout = layout;
  if (!tab.focused || !findPane(layout, tab.focused)) tab.focused = panes(layout)[0]?.id ?? null;
}

/** Take `session` out of every tab except `keep` (a session lives in one pane at a time). Panes following a piece of work stay. */
function detach(ws: Workspace, session: string, keep: Tab | null) {
  for (const t of ws.tabs) {
    if (t === keep) continue;
    for (const p of panes(t.layout).filter((q) => q.session === session && !q.work)) setLayout(t, removePane(t.layout, p.id));
  }
}

/** The session a piece of work shows at its stage: the builder once building, else the planner. */
export function workFace(work: WorkInfo): string | null {
  return work.stage === "building" || work.stage === "verifying" || work.stage === "done" ? (work.builder ?? work.planner) : (work.planner ?? work.builder);
}

/**
 * Keep the pane for `work` in step with it: the pane already following it,
 * else the pane showing one of its sessions (which then follows it). Its
 * session becomes the work's current face. Returns whether anything changed.
 */
export function attachWork(ws: Workspace, work: WorkInfo): boolean {
  const face = workFace(work);
  const members = [work.planner, work.reviewer, work.builder, work.verifier].filter((s): s is string => !!s);
  for (const t of ws.tabs) {
    const p = panes(t.layout).find((q) => q.work === work.id) ?? panes(t.layout).find((q) => q.session !== null && members.includes(q.session));
    if (!p) continue;
    if (p.work === work.id && p.session === face) return false;
    t.layout = map(t.layout!, (q) => (q.id === p.id ? { ...q, work: work.id, session: face, doc: null } : q));
    return true;
  }
  return false;
}

/** The tab and pane following `work`. */
export function paneForWork(ws: Workspace, work: string): { tab: number; pane: PaneNode } | null {
  for (const [i, t] of ws.tabs.entries()) {
    const p = panes(t.layout).find((q) => q.work === work);
    if (p) return { tab: i, pane: p };
  }
  return null;
}

/** Place `session` at `zone` of `target` in the active tab (null target: an empty tab). */
export function place(ws: Workspace, session: string, target: string | null, zone: Zone): void {
  const tab = activeTab(ws);
  detach(ws, session, tab);
  const existing = paneShowing(tab.layout, session);
  if (existing && existing.id === target) {
    tab.focused = existing.id;
    return;
  }
  if (existing) setLayout(tab, removePane(tab.layout, existing.id));
  if (!tab.layout || !target || !findPane(tab.layout, target)) {
    if (!tab.layout) {
      const p = pane(session);
      tab.layout = p;
      tab.focused = p.id;
      return;
    }
    // Target vanished (e.g. it was the pane we just moved): split beside the first pane.
    target = panes(tab.layout)[0].id;
    if (zone === "center") zone = "right";
  }
  if (zone === "center") {
    tab.layout = setSession(tab.layout, target, session);
    tab.focused = target;
  } else {
    const p = pane(session);
    tab.layout = insertAt(tab.layout, target, zone, p);
    tab.focused = p.id;
  }
}

/**
 * Bring `session` into view: switch to the tab showing it, else put it in the
 * focused pane of the active tab. Returns whether the active tab changed.
 */
export function show(ws: Workspace, session: string): boolean {
  const t = tabShowing(ws, session);
  if (t >= 0) {
    const changed = t !== ws.active;
    ws.active = t;
    ws.tabs[t].focused = paneShowing(ws.tabs[t].layout, session)!.id;
    return changed;
  }
  const tab = activeTab(ws);
  place(ws, session, tab.focused, "center");
  return false;
}

/** The pane showing document `path`, and its tab. */
export function paneShowingDoc(ws: Workspace, path: string): { tab: number; pane: PaneNode } | null {
  for (const [i, t] of ws.tabs.entries()) {
    const p = panes(t.layout).find((q) => q.doc?.path === path);
    if (p) return { tab: i, pane: p };
  }
  return null;
}

/**
 * Open `doc` in a pane: beside its session's pane (in that session's tab),
 * else beside the focused pane of the active tab. Focus stays where it is.
 * Returns false when it was already open.
 */
export function openDoc(ws: Workspace, doc: DocRef): boolean {
  if (paneShowingDoc(ws, doc.path)) return false;
  const incoming: PaneNode = { type: "pane", id: newId("p"), session: null, doc };
  const home = doc.session ? tabShowing(ws, doc.session) : -1;
  const tab = home >= 0 ? ws.tabs[home] : activeTab(ws);
  const beside = (doc.session && paneShowing(tab.layout, doc.session)) || findPane(tab.layout, tab.focused ?? "") || panes(tab.layout)[0];
  if (!tab.layout || !beside) {
    tab.layout = incoming;
    tab.focused = incoming.id;
  } else {
    tab.layout = insertAt(tab.layout, beside.id, "right", incoming);
  }
  return true;
}

/** Remove every pane showing `session` (it was killed and removed). */
export function forgetSession(ws: Workspace, session: string): void {
  detach(ws, session, null);
}

/** Close the panes following piece of work `work` (it was removed). */
export function forgetWork(ws: Workspace, work: string): void {
  for (const t of ws.tabs) {
    for (const p of panes(t.layout).filter((q) => q.work === work)) setLayout(t, removePane(t.layout, p.id));
  }
}

export function closePane(ws: Workspace, id: string): void {
  const tab = activeTab(ws);
  setLayout(tab, removePane(tab.layout, id));
}

export function addTab(ws: Workspace, tab: Tab): void {
  ws.tabs.push(tab);
  ws.active = ws.tabs.length - 1;
}

export function closeTab(ws: Workspace, index: number): void {
  ws.tabs.splice(index, 1);
  if (ws.tabs.length === 0) ws.tabs.push(newTab("Tab 1"));
  if (index < ws.active) ws.active -= 1;
  ws.active = Math.min(ws.active, ws.tabs.length - 1);
}

/** A name for a new tab that doesn't clash with existing ones. */
export function nextTabName(ws: Workspace): string {
  const taken = new Set(ws.tabs.map((t) => t.name));
  let n = ws.tabs.length + 1;
  while (taken.has(`Tab ${n}`)) n += 1;
  return `Tab ${n}`;
}
