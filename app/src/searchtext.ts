// Pure helpers for the search box (unit tested in search.test.ts).

import type { SearchHit } from "./protocol";

/** Split `text` around the match so it can be highlighted. */
export function highlight(text: string, at: number, length: number): [string, string, string] {
  const chars = [...text];
  return [chars.slice(0, at).join(""), chars.slice(at, at + length).join(""), chars.slice(at + length).join("")];
}

/** Hits grouped by session, sessions in the order their first hit appears. */
export function group(hits: SearchHit[]): Map<string, SearchHit[]> {
  const out = new Map<string, SearchHit[]>();
  for (const hit of hits) {
    const list = out.get(hit.session) ?? [];
    list.push(hit);
    out.set(hit.session, list);
  }
  return out;
}

export type Source = SearchHit["source"];

/** A search box entry split into filters and the text to find. */
export interface Query {
  text: string;
  /** Kinds of text to search; empty means all. */
  sources: Source[];
  /** Only sessions whose project name contains this (case-insensitive). */
  project: string | null;
  /** Only sessions whose branch contains this (case-insensitive). */
  branch: string | null;
}

const SOURCE_KEYS: Record<string, Source> = {
  me: "you",
  you: "you",
  claude: "agent",
  ai: "agent",
  agent: "agent",
  term: "terminal",
  terminal: "terminal",
  shell: "terminal",
};
const PROJECT_KEYS = new Set(["project", "in", "p"]);
const BRANCH_KEYS = new Set(["branch", "b"]);

/**
 * Leading `key:` filters, in any order, then the text: `me: Hello Claude`,
 * `in:lunachron claude: calendar`, `branch:fix term: panic`. A word ending in
 * `:` that isn't a filter starts the text.
 */
export function parseQuery(input: string): Query {
  const q: Query = { text: "", sources: [], project: null, branch: null };
  let rest = input.trimStart();
  for (;;) {
    const m = /^([a-z]+):\s*/i.exec(rest);
    if (!m) break;
    const key = m[1].toLowerCase();
    const after = rest.slice(m[0].length);
    if (key in SOURCE_KEYS) {
      const source = SOURCE_KEYS[key];
      if (!q.sources.includes(source)) q.sources.push(source);
      rest = after;
    } else if (PROJECT_KEYS.has(key) || BRANCH_KEYS.has(key)) {
      // The value runs to the next space (or is quoted).
      const v = /^"([^"]*)"\s*|^(\S+)\s*/.exec(after);
      if (!v || m[0].length !== m[1].length + 1) break; // `project: x` has no value
      const value = v[1] ?? v[2];
      if (PROJECT_KEYS.has(key)) q.project = value;
      else q.branch = value;
      rest = after.slice(v[0].length);
    } else {
      break;
    }
  }
  q.text = rest.trim();
  return q;
}

/** Put a query back together, e.g. after a filter chip is toggled. */
export function formatQuery(q: Query): string {
  const quote = (v: string) => (/\s/.test(v) ? `"${v}"` : v);
  const name: Record<Source, string> = { you: "me", agent: "claude", terminal: "term" };
  return [
    ...(q.project ? [`in:${quote(q.project)}`] : []),
    ...(q.branch ? [`branch:${quote(q.branch)}`] : []),
    ...q.sources.map((s) => `${name[s]}:`),
    q.text,
  ]
    .filter(Boolean)
    .join(" ");
}
