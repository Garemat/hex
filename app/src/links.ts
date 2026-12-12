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
    if (m[0].startsWith("//")) continue; // `//host/share`: another computer, not a path to look up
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
    // `file:////host/share/x` and `file:///%5C%5Chost%5Cshare`: an empty host,
    // but a path that Windows reads as another computer.
    if (path.replace(/\\/g, "/").startsWith("//")) return null;
    return /^\/[A-Za-z]:\//.test(path) ? path.slice(1) : path; // file:///C:/x on Windows
  } catch {
    return null;
  }
}

/** What a link printed in a terminal points at, as far as hex will go. */
export type Link =
  | { kind: "url"; target: string }
  | { kind: "path"; target: string }
  /** Not opened, and why. */
  | { kind: "blocked"; reason: string };

/**
 * Terminal output is anyone's text, so a link in it is opened only if it is a
 * web or mail link or a file on this computer. A `file://` link naming
 * another computer (on Windows that is an SMB connection, which leaks the
 * user's NTLM hash) and every other scheme are blocked.
 */
export function classifyLink(uri: string): Link {
  if (/^file:/i.test(uri)) {
    const path = fileUrlPath(uri);
    return path
      ? { kind: "path", target: path }
      : { kind: "blocked", reason: "a link to a file on another computer" };
  }
  if (/^(https?:\/\/|mailto:)/i.test(uri)) return { kind: "url", target: uri };
  const scheme = /^([a-z][a-z0-9+.-]*):/i.exec(uri)?.[1];
  return { kind: "blocked", reason: scheme ? `a ${scheme}: link` : "a link hex doesn't recognise" };
}

/**
 * Whether the words a hyperlink shows say where it goes. An OSC 8 link's text
 * and its target are independent, so `src/main.rs` can lead anywhere. A
 * `:line:col` the text adds doesn't count against it.
 */
export function shownMatchesTarget(shown: string, target: string): boolean {
  const text = shown.trim().replace(/:\d+(?::\d+)?$/, "").toLowerCase();
  if (!text) return false;
  let decoded = target;
  try {
    decoded = decodeURIComponent(target);
  } catch {
    // keep the raw text
  }
  const to = decoded.toLowerCase();
  return to.includes(text) || target.toLowerCase().includes(text);
}
