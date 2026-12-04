// Plan limits in the sidebar: how much of each tool's 5 hour and weekly
// allowance the account has used, as the tool itself reports it (hexd reads
// it with the tool's own command). One view for every session.

import { invoke } from "@tauri-apps/api/core";
import { config } from "./config";
import type { LimitWindow, PlanLimits } from "./protocol";
import { cacheColor, h } from "./ui";

let limits: PlanLimits[] = [];

export function setLimits(next: PlanLimits[]) {
  limits = next;
}

/** The 5 hour and weekly windows a tool reported, for the fallback and display. */
export const limitsOf = (tool: string) => limits.find((l) => l.tool === tool);

function resetText(w: LimitWindow): string | null {
  if (w.resets) return w.resets;
  if (!w.resets_ms) return null;
  const at = new Date(w.resets_ms);
  const soon = w.resets_ms - Date.now() < 20 * 3600_000;
  return soon
    ? at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
    : at.toLocaleString([], { weekday: "short", hour: "2-digit", minute: "2-digit" });
}

function meter(w: LimitWindow): HTMLElement {
  const fill = h("span.fill");
  fill.style.width = `${Math.max(2, w.used)}%`;
  fill.style.background = cacheColor(1 - w.used / 100);
  const label = w.label === "week" ? "wk" : w.label;
  return h(
    "span.lim",
    { role: "meter", "aria-valuenow": w.used, "aria-valuemin": 0, "aria-valuemax": 100, "aria-label": `${w.label} limit used` },
    h("span.u", {}, label),
    h("span.bar", {}, fill),
    h(w.used >= 90 ? "b.hot" : "b", {}, `${w.used}%`),
  );
}

export function renderLimitsFoot(el: HTMLElement) {
  const shown = limits.filter((l) => l.windows.length > 0 || l.error);
  if (!config.settings.usage.limits || shown.length === 0) {
    el.hidden = true;
    return;
  }
  el.hidden = false;
  el.replaceChildren(
    ...shown.map((l) => {
      const name = l.name.split(" ")[0];
      const main = l.windows.filter((w) => w.label === "5h" || w.label === "week");
      const at = (ms: number) => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
      const read = l.read_ms ? `As of ${at(l.read_ms)}.` : "Not read yet.";
      const title = [
        `${l.name}${l.plan ? ` (${l.plan})` : ""} plan limits`,
        ...l.windows.map((w) => {
          const r = resetText(w);
          return `  ${w.label}: ${w.used}% used${r ? `, resets ${r}` : ""}`;
        }),
        ...(l.reached ? ["", `${name} says a limit is reached (${l.reached.replace(/_/g, " ")}).`] : []),
        ...(l.error ? ["", `Check at ${at(l.checked_ms)} failed: ${l.error}`] : []),
        "",
        `${read} Click to check now.`,
      ].join("\n");
      const row = h(
        "button.lim-row",
        { type: "button", title },
        h("span.lim-name", {}, name),
        ...(main.length ? main.map(meter) : [h("span.u", {}, "unavailable")]),
        l.error && main.length ? h("span.u", { "aria-label": "last check failed" }, "!") : "",
      );
      row.addEventListener("click", () => void invoke("refresh_limits").catch(() => {}));
      return row;
    }),
  );
}
