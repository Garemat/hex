// The usage line above the connection status: tokens or API cost added up
// over every open Claude conversation.

import { config } from "./config";
import { costOf, fmtUsd, modelLabel } from "./models";
import type { ModelUsage, SessionInfo } from "./protocol";
import { fmtTokens } from "./tokens";
import { h } from "./ui";

export function renderUsageFoot(el: HTMLElement, sessions: Iterable<SessionInfo>) {
  const mode = config.settings.usage.footer;
  const live = [...sessions].filter((s) => s.usage && s.state.kind !== "exited");
  if (mode === "off" || live.length === 0) {
    el.hidden = true;
    return;
  }
  el.hidden = false;
  const n = (k: "input_tokens" | "output_tokens" | "cache_read_tokens" | "cache_write_tokens" | "context_tokens") =>
    live.reduce((sum, s) => sum + (s.usage?.[k] ?? 0), 0);
  const convs = `${live.length} ${live.length === 1 ? "conversation" : "conversations"}`;
  const inTotal = n("input_tokens") + n("cache_read_tokens") + n("cache_write_tokens");
  const breakdown = [
    `Across ${convs} open in hex:`,
    `  In context now ${fmtTokens(n("context_tokens"))}`,
    `  Output ${fmtTokens(n("output_tokens"))}`,
    `  Input ${fmtTokens(n("input_tokens"))} · cache reads ${fmtTokens(n("cache_read_tokens"))} · writes ${fmtTokens(n("cache_write_tokens"))}`,
  ];

  if (mode === "cost") {
    const byModel: ModelUsage[] = live.flatMap((s) => s.usage?.by_model ?? []);
    const { usd, unpriced } = costOf(byModel);
    const models = [...new Set(byModel.map((m) => modelLabel(m.model)))].join(", ");
    el.title = [...breakdown, "", `At API prices${models ? ` (${models})` : ""}.`, ...(unpriced.length ? [`No price for ${unpriced.join(", ")}: add it under [usage.prices] in settings.toml.`] : [])].join("\n");
    el.replaceChildren(
      h("div", {}, h("b", {}, `≈ ${fmtUsd(usd)}`), unpriced.length ? " +?" : "", " at API prices"),
      h("div.sub", {}, convs),
    );
    return;
  }
  el.title = breakdown.join("\n");
  el.replaceChildren(
    h("div", {}, h("b", {}, fmtTokens(n("context_tokens"))), " in context · ", h("b", {}, fmtTokens(n("output_tokens"))), " out"),
    h("div.sub", {}, `${fmtTokens(inTotal)} in · ${convs}`),
  );
}
