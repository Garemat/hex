// Drag a session (a sidebar row or a pane header) onto the grid: a pane's
// edges split it, its middle swaps the session in.
//
// Uses pointer events rather than HTML5 drag-and-drop, which webviews
// (WebKitGTK in particular) handle unreliably.

import type { App } from "./app";
import type { Zone } from "./layout";
import { activeTab, findPane } from "./layout";
import { h, hexmark, projectName, sessionLabel, stateKey } from "./ui";

const LABELS: Record<Zone, string> = {
  center: "Show here",
  left: "Split left",
  right: "Split right",
  top: "Split above",
  bottom: "Split below",
};

function zoneFor(r: DOMRect, x: number, y: number): Zone {
  const fx = (x - r.left) / r.width;
  const fy = (y - r.top) / r.height;
  const edge = Math.min(fx, 1 - fx, fy, 1 - fy);
  if (edge > 0.25) return "center";
  if (edge === fx) return "left";
  if (edge === 1 - fx) return "right";
  if (edge === fy) return "top";
  return "bottom";
}

/** The part of `r` a drop at `zone` would occupy. */
function zoneRect(r: DOMRect, zone: Zone) {
  const half = { w: r.width / 2, h: r.height / 2 };
  switch (zone) {
    case "left":
      return { left: r.left, top: r.top, width: half.w, height: r.height };
    case "right":
      return { left: r.left + half.w, top: r.top, width: half.w, height: r.height };
    case "top":
      return { left: r.left, top: r.top, width: r.width, height: half.h };
    case "bottom":
      return { left: r.left, top: r.top + half.h, width: r.width, height: half.h };
    default:
      return { left: r.left, top: r.top, width: r.width, height: r.height };
  }
}

interface Drag {
  session: string;
  x0: number;
  y0: number;
  src: HTMLElement;
  active: boolean;
  target: { pane: string | null; zone: Zone } | null;
}

export function installDrag(app: App) {
  let drag: Drag | null = null;
  let suppressClick = false;
  const ghost = h("div.ghost", { hidden: true });
  const overlay = h("div.drop-overlay", { hidden: true }, h("span"));
  document.body.append(ghost, overlay);

  const end = (commit: boolean) => {
    const d = drag;
    drag = null;
    if (!d?.active) return;
    ghost.hidden = true;
    overlay.hidden = true;
    document.body.classList.remove("dragging");
    d.src.classList.remove("drag-source");
    suppressClick = true;
    setTimeout(() => (suppressClick = false), 0);
    if (commit && d.target) app.place(d.session, d.target.pane, d.target.zone);
  };

  document.addEventListener(
    "pointerdown",
    (e) => {
      if (e.button !== 0) return;
      const src = (e.target as HTMLElement).closest<HTMLElement>("[data-drag-session]");
      if (!src || (e.target as HTMLElement).closest("button, input")) return;
      drag = { session: src.dataset.dragSession!, x0: e.clientX, y0: e.clientY, src, active: false, target: null };
    },
    true,
  );

  document.addEventListener(
    "pointermove",
    (e) => {
      if (!drag) return;
      if (!drag.active) {
        if (Math.hypot(e.clientX - drag.x0, e.clientY - drag.y0) < 6) return;
        const s = app.sessions.get(drag.session);
        if (!s) {
          drag = null;
          return;
        }
        drag.active = true;
        ghost.className = `ghost st-${stateKey(s)}`;
        ghost.replaceChildren(hexmark(), h("span", {}, projectName(s)), h("span.mono", {}, sessionLabel(s)));
        ghost.hidden = false;
        document.body.classList.add("dragging");
        drag.src.classList.add("drag-source");
      }
      e.preventDefault();
      ghost.style.transform = `translate(${e.clientX + 14}px, ${e.clientY + 12}px)`;

      drag.target = null;
      overlay.hidden = true;
      const under = document.elementFromPoint(e.clientX, e.clientY) as HTMLElement | null;
      const paneEl = under?.closest<HTMLElement>(".pane");
      const empty = under?.closest<HTMLElement>(".stage-empty");
      let rect: { left: number; top: number; width: number; height: number } | null = null;
      let label = "";
      if (paneEl) {
        const pid = paneEl.dataset.pid!;
        const r = paneEl.getBoundingClientRect();
        const zone = zoneFor(r, e.clientX, e.clientY);
        const here = findPane(activeTab(app.ws).layout, pid)?.session === drag.session;
        rect = zoneRect(r, zone);
        label = here ? "Already here" : LABELS[zone];
        if (!here) drag.target = { pane: pid, zone };
      } else if (empty) {
        rect = empty.getBoundingClientRect();
        label = "Show here";
        drag.target = { pane: null, zone: "center" };
      }
      if (rect) {
        Object.assign(overlay.style, {
          left: `${rect.left + 6}px`,
          top: `${rect.top + 6}px`,
          width: `${rect.width - 12}px`,
          height: `${rect.height - 12}px`,
        });
        overlay.firstElementChild!.textContent = label;
        overlay.hidden = false;
      }
    },
    true,
  );

  document.addEventListener("pointerup", () => end(true), true);
  document.addEventListener("pointercancel", () => end(false), true);
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && drag?.active) end(false);
  });
  // A drag ends with a click on whatever is underneath; swallow it.
  document.addEventListener(
    "click",
    (e) => {
      if (!suppressClick) return;
      suppressClick = false;
      e.stopPropagation();
      e.preventDefault();
    },
    true,
  );
}
