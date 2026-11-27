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
