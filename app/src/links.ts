// Finding file paths in a line of terminal text. Pure (unit tested in
// links.test.ts); whether a candidate is a real file is checked in Rust.

export interface Candidate {
  text: string;
  /** String indices, end exclusive. */
  start: number;
  end: number;
}

const URL_RE = /\b[a-z][a-z0-9+.-]*:\/\/[^\s<>"'`]+/gi;
// Either something with a slash (`src/x.ts`, `./a`, `~/b`, `/abs/c`) or a bare
// file name with an extension (`README.md`), with an optional `:line:col`.
const PATH_RE =
  /(?<![\w/~.@+-])(~?[\w.@+~-]*\/[\w.@+~/-]*[\w@+~-]|~|[\w@+~-][\w.@+~-]*\.(?=[A-Za-z0-9]{0,9}[A-Za-z])[A-Za-z0-9]{1,10})(?::\d+(?::\d+)?)?/g;
const MAX_PER_LINE = 24;

export function pathCandidates(line: string): Candidate[] {
  const urls = [...line.matchAll(URL_RE)].map((m) => [m.index, m.index + m[0].length]);
  const out: Candidate[] = [];
  for (const m of line.matchAll(PATH_RE)) {
    const start = m.index;
    const end = start + m[0].length;
    if (urls.some(([a, b]) => start < b && end > a)) continue; // part of a URL
    if (!/[A-Za-z]/.test(m[0])) continue; // version numbers, times, …
    out.push({ text: m[0], start, end });
    if (out.length >= MAX_PER_LINE) break;
  }
  return out;
}

/** `file:///home/x/a%20b.md` → `/home/x/a b.md` (null if not a local file URL). */
export function fileUrlPath(url: string): string | null {
  if (!/^file:\/\//i.test(url)) return null;
  try {
    const u = new URL(url);
    if (u.host && u.host !== "localhost") return null;
    const path = decodeURIComponent(u.pathname);
    return /^\/[A-Za-z]:\//.test(path) ? path.slice(1) : path; // file:///C:/x on Windows
  } catch {
    return null;
  }
}
