import { describe, expect, it } from "vitest";
import {
  PRESETS,
  closePane,
  closeTab,
  forgetSession,
  insertAt,
  newTab,
  normalize,
  pane,
  panes,
  place,
  removePane,
  resizeAt,
  sanitize,
  show,
  sizesOf,
  split,
  tabShowing,
} from "./layout";
import type { Layout, SplitNode, Workspace } from "./protocol";

const sessionsOf = (l: Layout | null) => panes(l).map((p) => p.session);

describe("layout trees", () => {
  it("splits a pane at an edge and swaps at the centre", () => {
    const a = pane("a");
    let l: Layout = insertAt(a, a.id, "right", pane("b"));
    expect(l).toMatchObject({ type: "split", dir: "row" });
    expect(sessionsOf(l)).toEqual(["a", "b"]);

    l = insertAt(l, a.id, "top", pane("c"));
    expect(sessionsOf(l)).toEqual(["c", "a", "b"]);

    l = insertAt(l, a.id, "center", pane("d"));
    expect(sessionsOf(l)).toEqual(["c", "d", "b"]);
  });

  it("merges same-direction splits and keeps their shares", () => {
    const l = normalize({
      type: "split",
      dir: "row",
      children: [pane("a"), split("row", pane("b"), pane("c"))],
      sizes: [0.5, 0.5],
    }) as SplitNode;
    expect(l.children).toHaveLength(3);
    expect(sizesOf(l)).toEqual([0.5, 0.25, 0.25]);
  });

  it("collapses a split when a pane is removed", () => {
    const a = pane("a");
    const l = split("col", a, pane("b"));
    const after = removePane(l, a.id);
    expect(after).toMatchObject({ type: "pane", session: "b" });
    expect(removePane(after, (after as { id: string }).id)).toBeNull();
  });

  it("repairs bad sizes", () => {
    const l: SplitNode = { type: "split", dir: "row", children: [pane(), pane()], sizes: [1, -2] };
    expect(sizesOf(l)).toEqual([0.5, 0.5]);
  });

  it("resizes a nested divider within bounds", () => {
    const l = PRESETS.stack(); // row(a, col(b, c))
    const r = resizeAt(l, [1], 0, 0.2) as SplitNode;
    expect(sizesOf(r.children[1] as SplitNode)[0]).toBeCloseTo(0.7);
    const clamped = resizeAt(l, [], 0, 5) as SplitNode;
    expect(sizesOf(clamped)[1]).toBeCloseTo(0.08);
  });
});

describe("workspace", () => {
  function ws(): Workspace {
    const t1 = newTab("hex", split("row", pane("s1"), pane("s2")));
    const t2 = newTab("side", pane(null));
    return { tabs: [t1, t2], active: 0 };
  }

  it("keeps a session in one pane across tabs", () => {
    const w = ws();
    w.active = 1;
    place(w, "s1", w.tabs[1].focused, "center");
    expect(sessionsOf(w.tabs[1].layout)).toEqual(["s1"]);
    expect(sessionsOf(w.tabs[0].layout)).toEqual(["s2"]);
  });

  it("show switches to the tab that has the session", () => {
    const w = ws();
    w.active = 1;
    expect(show(w, "s2")).toBe(true);
    expect(w.active).toBe(0);
    expect(w.tabs[0].focused).toBe(panes(w.tabs[0].layout)[1].id);
  });

  it("show fills the focused slot when the session isn't on screen", () => {
    const w = ws();
    w.active = 1;
    expect(show(w, "s9")).toBe(false);
    expect(sessionsOf(w.tabs[1].layout)).toEqual(["s9"]);
  });

  it("moving a pane onto its own neighbour works", () => {
    const w = ws();
    const [p1, p2] = panes(w.tabs[0].layout);
    place(w, "s1", p2.id, "bottom");
    expect(w.tabs[0].layout).toMatchObject({ type: "split", dir: "col" });
    expect(sessionsOf(w.tabs[0].layout)).toEqual(["s2", "s1"]);
    expect(panes(w.tabs[0].layout).some((p) => p.id === p1.id)).toBe(false);
  });

  it("forgets removed sessions and fixes focus", () => {
    const w = ws();
    w.tabs[0].focused = panes(w.tabs[0].layout)[0].id;
    forgetSession(w, "s1");
    expect(sessionsOf(w.tabs[0].layout)).toEqual(["s2"]);
    expect(w.tabs[0].focused).toBe(panes(w.tabs[0].layout)[0].id);
    expect(tabShowing(w, "s1")).toBe(-1);
  });

  it("closing the last pane or tab leaves something usable", () => {
    const w = ws();
    w.active = 1;
    closePane(w, w.tabs[1].focused!);
    expect(w.tabs[1].layout).toBeNull();
    closeTab(w, 1);
    closeTab(w, 0);
    expect(w.tabs).toHaveLength(1);
    expect(w.active).toBe(0);
  });

  it("sanitize repairs what comes off disk", () => {
    const w = sanitize({ tabs: [{ id: "t", name: "x", layout: split("row", pane("a")), focused: "gone" }], active: 7 });
    expect(w.active).toBe(0);
    expect(w.tabs[0].layout).toMatchObject({ type: "pane", session: "a" });
    expect(w.tabs[0].focused).toBe((w.tabs[0].layout as { id: string }).id);
    expect(sanitize(undefined).tabs).toHaveLength(1);
  });
});

describe("openDoc", () => {
  it("opens a document beside its session, without moving focus, once", async () => {
    const { openDoc, paneShowingDoc, sanitize, pane } = await import("./layout");
    const s = pane("s1");
    const other = pane("s2");
    const ws = sanitize({ tabs: [{ id: "t1", name: "a", layout: other, focused: other.id }, { id: "t2", name: "b", layout: s, focused: s.id }], active: 0 });
    expect(openDoc(ws, { path: "/w/PLAN.md", session: "s1" })).toBe(true);
    const found = paneShowingDoc(ws, "/w/PLAN.md")!;
    expect(found.tab).toBe(1);
    expect(ws.tabs[1].layout).toMatchObject({ type: "split", dir: "row", children: [{ session: "s1" }, { doc: { path: "/w/PLAN.md" } }] });
    expect(ws.tabs[1].focused).toBe(s.id);
    expect(ws.active).toBe(0);
    expect(openDoc(ws, { path: "/w/PLAN.md", session: "s1" })).toBe(false);
    // No session shown anywhere: beside the focused pane of the active tab.
    openDoc(ws, { path: "/w/REVIEW.md", session: "gone" });
    expect(paneShowingDoc(ws, "/w/REVIEW.md")!.tab).toBe(0);
  });
});

describe("work panes", () => {
  it("follow their work, and stay when the planner goes", async () => {
    const { attachWork, forgetSession, paneForWork, sanitize, pane } = await import("./layout");
    const p = pane("planner");
    const ws = sanitize({ tabs: [{ id: "t", name: "a", layout: p, focused: p.id }], active: 0 });
    const work = { id: "w1", folder: "/w", repo: null, title: "", stage: "planning" as const, planner: "planner", reviewer: null, builder: null, plan: null, reviewed: false, created_ms: 0 };
    expect(attachWork(ws, work)).toBe(true);
    expect(paneForWork(ws, "w1")!.pane).toMatchObject({ id: p.id, work: "w1", session: "planner" });
    expect(attachWork(ws, work)).toBe(false);
    // Building: the same pane now shows the builder; ending the planner keeps it.
    attachWork(ws, { ...work, stage: "building", builder: "builder" });
    forgetSession(ws, "planner");
    expect(paneForWork(ws, "w1")!.pane).toMatchObject({ id: p.id, session: "builder" });
  });

  it("let another session take the pane", async () => {
    const { attachWork, paneForWork, sanitize, pane, show, panes } = await import("./layout");
    const p = pane("planner");
    const ws = sanitize({ tabs: [{ id: "t", name: "a", layout: p, focused: p.id }], active: 0 });
    attachWork(ws, { id: "w1", folder: "/w", repo: null, title: "", stage: "planning", planner: "planner", reviewer: null, builder: null, plan: null, reviewed: false, created_ms: 0 });
    show(ws, "other");
    expect(panes(ws.tabs[0].layout)[0]).toMatchObject({ session: "other", work: null });
    expect(paneForWork(ws, "w1")).toBeNull();
  });
});
