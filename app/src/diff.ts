// Line diffs in unified format, for sending the user's edits to an agent:
// the exact change is clearer and shorter than describing it.

type Op = { kind: " " | "-" | "+"; line: string };

/** The edit script from `a` to `b` (longest common subsequence of lines). */
function ops(a: string[], b: string[]): Op[] {
  const n = a.length;
  const m = b.length;
  // lcs[i][j]: common lines in a[i..] and b[j..].
  const lcs = Array.from({ length: n + 1 }, () => new Uint32Array(m + 1));
  for (let i = n - 1; i >= 0; i--)
    for (let j = m - 1; j >= 0; j--) lcs[i][j] = a[i] === b[j] ? lcs[i + 1][j + 1] + 1 : Math.max(lcs[i + 1][j], lcs[i][j + 1]);
  const out: Op[] = [];
  let i = 0;
  let j = 0;
  while (i < n || j < m) {
    if (i < n && j < m && a[i] === b[j]) {
      out.push({ kind: " ", line: a[i] });
      i++;
      j++;
    } else if (i < n && (j === m || lcs[i + 1][j] >= lcs[i][j + 1])) {
      // Removals before additions, as diffs usually read.
      out.push({ kind: "-", line: a[i++] });
    } else {
      out.push({ kind: "+", line: b[j++] });
    }
  }
  return out;
}

const split = (text: string) => (text.endsWith("\n") ? text.slice(0, -1) : text).split("\n");

/**
 * How to tell an agent about an edit: the diff for an edit, the new text in
 * full for a rewrite (where a diff is every old line removed then every new
 * one added: longer and harder to read). `null` when nothing changed.
 */
export function describeEdit(before: string, after: string, name: string): { rewrite: boolean; body: string } | null {
  const diff = unifiedDiff(before, after, name);
  if (!diff) return null;
  return diff.length > after.length ? { rewrite: true, body: after.trimEnd() } : { rewrite: false, body: diff };
}

/** A unified diff of `before` → `after` with `context` lines around each change; "" when equal. */
export function unifiedDiff(before: string, after: string, name = "file", context = 2): string {
  if (before === after) return "";
  const script = ops(split(before), split(after));
  const changed = script.map((o, k) => (o.kind !== " " ? k : -1)).filter((k) => k >= 0);
  if (!changed.length) return "";
  // Group changes whose context windows touch into hunks.
  const hunks: [number, number][] = [];
  for (const k of changed) {
    const lo = Math.max(0, k - context);
    const hi = Math.min(script.length - 1, k + context);
    const last = hunks[hunks.length - 1];
    if (last && lo <= last[1] + 1) last[1] = hi;
    else hunks.push([lo, hi]);
  }
  const lines = [`--- a/${name}`, `+++ b/${name}`];
  for (const [lo, hi] of hunks) {
    // Line numbers where the hunk starts, in each version.
    let aStart = 1;
    let bStart = 1;
    for (let k = 0; k < lo; k++) {
      if (script[k].kind !== "+") aStart++;
      if (script[k].kind !== "-") bStart++;
    }
    const body = script.slice(lo, hi + 1);
    const aLen = body.filter((o) => o.kind !== "+").length;
    const bLen = body.filter((o) => o.kind !== "-").length;
    lines.push(`@@ -${aLen ? aStart : aStart - 1},${aLen} +${bLen ? bStart : bStart - 1},${bLen} @@`);
    for (const o of body) lines.push(`${o.kind}${o.line}`);
  }
  return lines.join("\n");
}
