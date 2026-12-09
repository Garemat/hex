// Markdown previews with collapsible sections. Files are parsed with marked
// and sanitised with DOMPurify (the webview can reach Tauri commands, so no
// file gets to inject live HTML), then each heading becomes a <details>
// holding everything up to the next heading of the same or higher level.

import DOMPurify from "dompurify";
import { marked } from "marked";

/** Split leading `---` front matter (as rules files use) from the body. */
export function splitFrontMatter(text: string): { front: string | null; body: string } {
  const m = /^---\r?\n([\s\S]*?)\r?\n---[ \t]*(?:\r?\n|$)/.exec(text);
  return m ? { front: m[1], body: text.slice(m[0].length) } : { front: null, body: text };
}

export interface SectionMemory {
  /** Whether the section `key` was left open, if the user touched it. */
  get(key: string): boolean | undefined;
  set(key: string, open: boolean): void;
}

/** Headings at this level or above start open; deeper ones start closed. */
const OPEN_LEVEL = 1;

export function renderMarkdown(text: string, memory: SectionMemory, openLink: (href: string) => void): HTMLElement {
  const { front, body } = splitFrontMatter(text);
  const html = marked.parse(body, { gfm: true, async: false }) as string;
  const fragment = DOMPurify.sanitize(html, {
    RETURN_DOM_FRAGMENT: true,
    FORBID_TAGS: ["img", "style", "form", "input", "button", "iframe", "video", "audio", "svg"],
    FORBID_ATTR: ["style", "class", "id"],
  });

  const root = document.createElement("div");
  root.className = "md";
  if (front !== null) {
    const pre = document.createElement("pre");
    pre.className = "md-front";
    pre.textContent = front;
    root.append(pre);
  }

  // Nest sections under their headings.
  const stack: { level: number; into: HTMLElement }[] = [{ level: 0, into: root }];
  const seen = new Map<string, number>();
  for (const node of [...(fragment?.childNodes ?? [])]) {
    const level = node instanceof HTMLElement && /^H[1-6]$/.test(node.tagName) ? Number(node.tagName[1]) : 0;
    if (!level) {
      stack[stack.length - 1].into.append(node);
      continue;
    }
    while (stack[stack.length - 1].level >= level) stack.pop();
    const title = (node.textContent ?? "").trim();
    const n = (seen.get(title) ?? 0) + 1;
    seen.set(title, n);
    const key = `${level}:${title}:${n}`;

    const details = document.createElement("details");
    details.className = `md-sec l${level}`;
    details.open = memory.get(key) ?? level <= OPEN_LEVEL;
    details.addEventListener("toggle", () => memory.set(key, details.open));
    const summary = document.createElement("summary");
    summary.append(node);
    const inner = document.createElement("div");
    inner.className = "md-body";
    details.append(summary, inner);
    stack[stack.length - 1].into.append(details);
    stack.push({ level, into: inner });
  }

  root.addEventListener("click", (e) => {
    const a = (e.target as Element).closest("a");
    if (!a) return;
    e.preventDefault();
    const href = a.getAttribute("href") ?? "";
    if (/^(https?|mailto):/i.test(href) || href.startsWith("#session-")) openLink(href);
  });
  return root;
}
