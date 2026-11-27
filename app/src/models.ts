// Model facts for usage display: short names, context windows and API
// prices. Built-in tables (Anthropic first-party prices, late 2026) are
// extended or overridden from settings.toml `[usage]`, matched by the
// longest model id prefix. Pure; unit tested in models.test.ts.

export interface Price {
  /** Dollars per million tokens. */
  input: number;
  output: number;
  cache_read?: number | null;
  cache_write_5m?: number | null;
  cache_write_1h?: number | null;
}

export interface ModelUsageLike {
  model: string;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_5m_tokens: number;
  cache_write_1h_tokens: number;
}

const M = 1_000_000;
/** Used when nothing matches: the smallest window current Claude models have. */
const FALLBACK_WINDOW = 200_000;

export const CONTEXT_WINDOWS: Record<string, number> = {
  "claude-fable-5": M,
  "claude-mythos-5": M,
  "claude-opus-5": M,
  "claude-opus-4-8": M,
  "claude-opus-4-7": M,
  "claude-opus-4-6": M,
  "claude-sonnet-5": M,
  "claude-sonnet-4-6": M,
  "claude-haiku-5-5": M,
  "claude-haiku-4-5": 200_000,
};

export const PRICES: Record<string, Price> = {
  "claude-fable-5-2": { input: 8, output: 40, cache_read: 0.2 },
  "claude-mythos-5-2": { input: 8, output: 40, cache_read: 0.2 },
  "claude-fable-5": { input: 10, output: 50 },
  "claude-mythos-5": { input: 10, output: 50 },
  "claude-opus-5-5": { input: 4, output: 20, cache_read: 0.2 },
  "claude-opus-5": { input: 5, output: 25 },
  "claude-opus-4": { input: 5, output: 25 },
  "claude-sonnet-5-5": { input: 2, output: 10, cache_read: 0.1 },
  "claude-sonnet-5": { input: 2, output: 10 },
  "claude-sonnet-4-6": { input: 3, output: 15 },
  "claude-haiku-5-5": { input: 0.1, output: 0.5 },
  "claude-haiku-4-5": { input: 1, output: 5 },
};

/** Tables from settings.toml `[usage]`, set by config.ts. */
export const overrides = { windows: {} as Record<string, number>, prices: {} as Record<string, Price> };

/** The entry whose key is the longest prefix of `model`. */
export function lookup<T>(model: string, ...tables: Record<string, T>[]): T | undefined {
  let best: { len: number; value: T } | undefined;
  // Later tables win ties, so settings override the built-ins.
  for (const table of tables) {
    for (const [key, value] of Object.entries(table)) {
      if (model.startsWith(key) && (!best || key.length >= best.len)) best = { len: key.length, value };
    }
  }
  return best?.value;
}

/** `claude-opus-5-5` → `Opus 5.5`; anything else is shown as it is. */
export function modelLabel(id: string): string {
  const m = /^claude-([a-z]+)-(\d+)(?:-(\d{1,2}))?(?:-\d{8})?(\[.*\])?$/.exec(id);
  if (!m) return id;
  const family = m[1][0].toUpperCase() + m[1].slice(1);
  return `${family} ${m[2]}${m[3] ? `.${m[3]}` : ""}`;
}

export function contextWindow(model: string | null, windows: Record<string, number> = overrides.windows): number {
  if (!model) return FALLBACK_WINDOW;
  if (/\[1m\]$/i.test(model)) return M;
  return lookup(model, CONTEXT_WINDOWS, windows) ?? FALLBACK_WINDOW;
}

/** Cost in dollars at API prices; `unpriced` lists models with no price. */
export function costOf(usage: ModelUsageLike[], prices: Record<string, Price> = overrides.prices): { usd: number; unpriced: string[] } {
  let usd = 0;
  const unpriced: string[] = [];
  for (const u of usage) {
    const p = lookup(u.model, PRICES, prices);
    if (!p) {
      if (u.model && !unpriced.includes(u.model)) unpriced.push(u.model);
      continue;
    }
    const read = p.cache_read ?? p.input * 0.1;
    const w5 = p.cache_write_5m ?? p.input * 1.25;
    const w1 = p.cache_write_1h ?? p.input * 2;
    usd +=
      (u.input_tokens * p.input +
        u.output_tokens * p.output +
        u.cache_read_tokens * read +
        u.cache_write_5m_tokens * w5 +
        u.cache_write_1h_tokens * w1) /
      M;
  }
  return { usd, unpriced };
}

export function fmtUsd(usd: number): string {
  return usd < 10 ? `$${usd.toFixed(2)}` : `$${Math.round(usd).toLocaleString("en-US")}`;
}
