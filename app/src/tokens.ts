// Small pure helpers for the instructions panel (unit tested).

/** Rough token count for text of `bytes` bytes (about 4 bytes a token). */
export const tokens = (bytes: number) => Math.round(bytes / 4);

export function fmtTokens(n: number): string {
  return n < 1000 ? String(n) : `${(n / 1000).toFixed(n < 10_000 ? 1 : 0)}k`;
}

/** `path` relative to the folder `root`, or null when it's outside. */
export function relativeTo(path: string, root: string | null): string | null {
  const base = root?.replace(/\/+$/, "");
  return base && path.startsWith(base + "/") ? path.slice(base.length + 1) : null;
}
