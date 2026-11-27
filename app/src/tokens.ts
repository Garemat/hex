// Small pure helpers for the instructions panel (unit tested).

/** Rough token count for text of `bytes` bytes (about 4 bytes a token). */
export const tokens = (bytes: number) => Math.round(bytes / 4);

export function fmtTokens(n: number): string {
  if (n < 1000) return String(n);
  if (n < 1_000_000) return `${(n / 1000).toFixed(n < 10_000 ? 1 : 0)}k`;
  return `${(n / 1_000_000).toFixed(n < 10_000_000 ? 2 : 1)}M`;
}

export interface UsageLike {
  model: string | null;
  context_tokens: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  requests: number;
  cache_ttl_ms: number;
}

const ttlText = (ms: number) => (ms >= 3_600_000 ? "1 hour" : `${Math.round(ms / 60_000)} minutes`);

/** Hover text for a session's usage. */
export function usageSummary(u: UsageLike): string {
  const n = (x: number) => x.toLocaleString("en-US");
  return [
    `Context: ${n(u.context_tokens)} tokens${u.model ? ` · ${u.model}` : ""}`,
    `This conversation: ${n(u.requests)} ${u.requests === 1 ? "request" : "requests"}`,
    `  Output ${fmtTokens(u.output_tokens)} · input ${fmtTokens(u.input_tokens)}`,
    `  Cache reads ${fmtTokens(u.cache_read_tokens)} · writes ${fmtTokens(u.cache_write_tokens)}`,
    `Prompt cache lasts ${ttlText(u.cache_ttl_ms)} after each request`,
  ].join("\n");
}

/** `path` relative to the folder `root`, or null when it's outside. */
export function relativeTo(path: string, root: string | null): string | null {
  const base = root?.replace(/\/+$/, "");
  return base && path.startsWith(base + "/") ? path.slice(base.length + 1) : null;
}
