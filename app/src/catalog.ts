// Model providers and their models, from hexd (Codex's own list; hex's list
// for Claude Code), and the dropdowns every model choice uses: pick a
// provider, then one of its models, or type another.

import { invoke } from "@tauri-apps/api/core";
import { h } from "./ui";

export interface ModelInfo {
  id: string;
  name: string;
  description: string | null;
  efforts: string[];
}

export interface ProviderInfo {
  /** The tool's program: "claude", "codex". */
  id: string;
  name: string;
  tool: string;
  models: ModelInfo[];
  efforts: string[];
  source: string;
  /** The tool is installed where hexd can find it. */
  installed: boolean;
  /** It can run hex's teams and checkers. */
  teams: boolean;
  /** It can run hex's assistant. */
  assistant: boolean;
}

let list: ProviderInfo[] = [];
let loading: Promise<void> | null = null;
const listeners: (() => void)[] = [];

/** The providers whose tool is installed (the ones worth offering). */
export const providers = () => list.filter((p) => p.installed);
/** Every provider hex knows, installed or not. */
export const allProviders = () => list;
export const provider = (id: string) => list.find((p) => p.id === id);
export const onProviders = (f: () => void) => listeners.push(f);
/** "Anthropic · Claude Code". */
export const providerLabel = (p: ProviderInfo) => `${p.name} · ${p.tool}`;

/** Fetch the list (once; `fresh` asks again, e.g. after Codex updated it). */
export function loadProviders(fresh = false): Promise<void> {
  if (loading && !fresh) return loading;
  loading = invoke<ProviderInfo[]>("list_providers")
    .then((p) => {
      list = p;
      for (const f of listeners) f();
    })
    .catch(() => {
      loading = null;
    });
  return loading;
}

const OTHER = "\u0000other";

/**
 * A dropdown of `providerId`'s models: "Default" (the tool's choice, empty),
 * its models, and "Other…" to type a name (local or new models). A value
 * not in the list shows as itself.
 */
export function modelSelect(providerId: string, value: string, label: string, onChange: (model: string) => void, opts: { defaultLabel?: string; only?: (m: ModelInfo) => boolean } = {}): HTMLElement {
  const p = provider(providerId);
  const models = (p?.models ?? []).filter(opts.only ?? (() => true));
  const known = !value || models.some((m) => m.id === value);
  const select = h(
    "select.setsel.model-select",
    { "aria-label": label, title: p ? `Models from ${p.source}` : "" },
    h("option", { value: "" }, opts.defaultLabel ?? `Default (${p?.tool ?? "the tool"}'s choice)`),
    ...models.map((m) => h("option", { value: m.id, title: m.description ?? "" }, m.name === m.id ? m.id : `${m.name}`)),
    known ? "" : h("option", { value }, value),
    h("option", { value: OTHER }, "Other…"),
  ) as HTMLSelectElement;
  select.value = value;
  const wrap = h("span.model-pick", {}, select);
  select.addEventListener("change", () => {
    if (select.value !== OTHER) return onChange(select.value);
    // Type a model the list doesn't have.
    const input = h("input.settext", { type: "text", placeholder: "Model name", "aria-label": label, spellcheck: false, autocomplete: "off" }) as HTMLInputElement;
    input.addEventListener("change", () => onChange(input.value.trim()));
    input.addEventListener("keydown", (e) => {
      e.stopPropagation();
      if (e.key === "Escape") {
        select.value = value;
        input.replaceWith(select);
      }
    });
    select.replaceWith(input);
    input.focus();
  });
  return wrap;
}

/** Effort levels any of the providers take, in order. */
export function allEfforts(): string[] {
  const order = ["low", "medium", "high", "xhigh", "max", "ultra"];
  const seen = new Set(list.flatMap((p) => p.efforts));
  return order.filter((e) => seen.has(e)).concat([...seen].filter((e) => !order.includes(e)));
}
