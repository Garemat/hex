// The assistant panel: ask hex about your sessions ("what's waiting on me?",
// "how far did we get on lunachron?"). The model is the one chosen in
// Settings; it reads sessions through tools that run in the app (see
// src-tauri/src/assistant). Opened from the hex logo or Ctrl+Shift+A.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { App } from "./app";
import { setInlineApprovals } from "./approvals";
import { provider } from "./catalog";
import { config, updateSettings } from "./config";
import { renderMarkdown } from "./markdown";
import { openSettings } from "./settings";
import { h, projectName, sessionLabel, toast } from "./ui";

interface Step {
  id: string;
  summary: string;
  state: "running" | "done" | "failed";
  error?: string;
}

interface Turn {
  question: string;
  answer: string;
  steps: Step[];
  /** null while answering. */
  end: null | "done" | "length" | "refused" | "steps" | "error";
  error?: string;
}

const STORE_KEY = "hex.assistant.open";
const END_NOTE: Record<string, string> = {
  length: "The answer was cut off at the length limit.",
  refused: "The model declined to answer.",
  steps: "Stopped after looking through a lot of sessions. Ask a narrower question to go further.",
};

let app: App;
let panel: HTMLElement;
let focused: () => string | null = () => null;
let isOpen = false;
const turns: Turn[] = [];
let draft = "";
let renderQueued = false;
/** Approvals the assistant asked for, shown in its conversation. */
const approvals = new Map<number, HTMLElement>();

export function initAssistant(a: App, el: HTMLElement, getFocused: () => string | null) {
  app = a;
  panel = el;
  focused = getFocused;
  void listen<{ kind: string; text?: string; id?: string; summary?: string; failed?: boolean; error?: string }>(
    "hex://assistant",
    ({ payload: p }) => {
      const turn = turns[turns.length - 1];
      if (!turn || turn.end) return;
      if (p.kind === "text" && p.text) turn.answer += p.text;
      else if (p.kind === "tool" && p.id) turn.steps.push({ id: p.id, summary: p.summary ?? "", state: "running" });
      else if (p.kind === "tool_done") {
        const step = turn.steps.find((s) => s.id === p.id);
        if (step) {
          step.state = p.failed ? "failed" : "done";
          step.error = p.error;
        }
      }
      queueRender();
    },
  );
  // The assistant's own approvals go in its conversation while it's open,
  // where rejecting can say why. Others (team agents) stay as cards.
  setInlineApprovals(
    (a, card) => {
      if (!isOpen || !a.caller.startsWith("Ask hex")) return false;
      approvals.set(a.id, card);
      render();
      card.scrollIntoView({ block: "nearest" });
      return true;
    },
    (id) => {
      if (approvals.delete(id)) queueRender();
    },
  );
  let wasOpen = false;
  try {
    wasOpen = localStorage.getItem(STORE_KEY) === "1";
  } catch {
    /* storage unavailable */
  }
  if (wasOpen && config.settings.assistant.acknowledged) setOpen(true);
}

export function toggleAssistant(force?: boolean) {
  const want = force ?? !isOpen;
  if (want && !config.settings.assistant.acknowledged) {
    askConsent();
    return;
  }
  setOpen(want);
}

function setOpen(open: boolean) {
  isOpen = open;
  panel.hidden = !open;
  document.getElementById("askBtn")?.setAttribute("aria-pressed", String(open));
  try {
    localStorage.setItem(STORE_KEY, open ? "1" : "0");
  } catch {
    /* storage unavailable */
  }
  if (open) {
    render();
    panel.querySelector<HTMLTextAreaElement>("textarea")?.focus();
  }
}

/** Shown the first time: what the assistant reads, and where it goes. */
function askConsent() {
  const dlg = h("dialog.consent", { "aria-labelledby": "consentTitle" });
  const ok = h("button.btn.primary", { type: "button" }, "Continue");
  const cancel = h("button.btn", { type: "button" }, "Cancel");
  ok.addEventListener("click", () => {
    dlg.close();
    void updateSettings((s) => (s.assistant.acknowledged = true))
      .then(() => setOpen(true))
      .catch((e) => toast(`Couldn't save settings: ${e}`));
  });
  cancel.addEventListener("click", () => dlg.close());
  dlg.addEventListener("close", () => dlg.remove());
  dlg.append(
    h("h2", { id: "consentTitle" }, "Ask hex about your sessions"),
    h(
      "p",
      {},
      "To answer, the assistant reads your sessions: the terminal text of every session, and your Claude conversations (what you asked and what Claude replied).",
    ),
    h(
      "p",
      {},
      "What it reads is sent to the model you set up in Settings. With the Claude API or another online provider, that means their servers; with a model you run yourself, it stays with that server.",
    ),
    h("p.consent-note", {}, "When you ask, it can also start sessions and send messages to them. Each time, hex shows you exactly what will happen and waits for you to allow it."),
    h("div.consent-acts", {}, cancel, ok),
  );
  document.body.append(dlg);
  dlg.showModal();
  ok.focus();
}

function queueRender() {
  if (renderQueued) return;
  renderQueued = true;
  requestAnimationFrame(() => {
    renderQueued = false;
    render();
  });
}

function modelLabel(): string {
  const a = config.settings.assistant;
  if (a.provider === "anthropic") return `${a.model} · Claude API`;
  if (a.provider === "agent") {
    const id = a.tool || config.settings.default_tool;
    const name = (id && provider(id)?.tool) || "your agent tool";
    return a.model ? `${a.model} · ${name}` : name;
  }
  const host = (() => {
    try {
      return new URL(a.base_url).host;
    } catch {
      return a.base_url || "OpenAI";
    }
  })();
  return `${a.model} · ${host || "OpenAI"}`;
}

const busy = () => turns.length > 0 && turns[turns.length - 1].end === null;

function send(text: string) {
  const question = text.trim();
  if (!question || busy()) return;
  draft = "";
  const turn: Turn = { question, answer: "", steps: [], end: null };
  turns.push(turn);
  render();
  const id = focused();
  invoke<Turn["end"]>("assistant_ask", {
    ask: { text: question, local_time: new Date().toString(), focused: id },
  })
    .then((end) => (turn.end = end ?? "done"))
    .catch((e) => {
      turn.end = "error";
      turn.error = String(e);
    })
    .finally(render);
}

function openSession(href: string) {
  const prefix = href.slice("#session-".length).toLowerCase();
  const id = [...app.sessions.keys()].find((k) => prefix.length >= 4 && k.startsWith(prefix));
  if (id) app.show(id);
  else toast("That session isn't open any more.");
}

function suggestions(): string[] {
  const out = ["What's waiting on me?", "Summarise what each session is doing"];
  const id = focused();
  const s = id ? app.sessions.get(id) : undefined;
  if (s?.repo) out.unshift(`How far did we get in ${projectName(s)} · ${sessionLabel(s)}?`);
  return out;
}

function render() {
  if (!isOpen) return;
  const scroller = panel.querySelector(".ask-body");
  const pinned = !scroller || scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 40;

  const fresh = h("button.icon-btn", { type: "button", "aria-label": "New conversation", title: "New conversation" }, "↺");
  fresh.addEventListener("click", () => {
    void invoke("assistant_reset").catch(() => {});
    turns.length = 0;
    render();
  });
  const close = h("button.icon-btn", { type: "button", "aria-label": "Close", title: "Close" }, "×");
  close.addEventListener("click", () => setOpen(false));
  const settingsLink = h("button.linkish", { type: "button", title: "Change the model in Settings" }, modelLabel());
  settingsLink.addEventListener("click", () => openSettings("assistant"));
  const head = h(
    "header.ins-head",
    {},
    h("div", {}, h("div.ins-title", {}, "Ask hex"), h("div.sub", {}, settingsLink)),
    h("div.ask-tools", {}, turns.length ? fresh : "", close),
  );

  const body = h("div.ask-body", { "aria-live": "polite" });
  if (!turns.length) {
    const list = h("div.ask-suggest", {});
    for (const q of suggestions()) {
      const b = h("button.ask-chip", { type: "button" }, q);
      b.addEventListener("click", () => send(q));
      list.append(b);
    }
    body.append(
      h("p.ins-empty", {}, "Ask about your sessions: what they're doing, how far they got, what was said in them."),
      list,
    );
  }
  for (const t of turns) {
    body.append(h("div.ask-q", {}, t.question));
    const a = h("div.ask-a", {});
    if (t.steps.length) {
      a.append(
        h(
          "ul.ask-steps",
          {},
          ...t.steps.map((s) =>
            h(`li.st-${s.state}`, { title: s.error ?? "" }, s.summary, s.state === "failed" ? " (failed)" : ""),
          ),
        ),
      );
    }
    if (t.answer) a.append(renderMarkdown(t.answer, { get: () => true, set: () => {} }, (href) => (href.startsWith("#session-") ? openSession(href) : void invoke("open_url", { url: href }).catch((e) => toast(String(e))))));
    if (t === turns[turns.length - 1]) a.append(...approvals.values());
    if (t.end === null && !t.answer && !approvals.size) a.append(h("div.ask-wait", {}, t.steps.length ? "Looking…" : "Thinking…"));
    if (t.end === "error") a.append(errorNote(t.error ?? "Something went wrong."));
    else if (t.end && END_NOTE[t.end]) a.append(h("p.ask-note", {}, END_NOTE[t.end]));
    body.append(a);
  }

  const input = h("textarea.ask-input", {
    rows: 2,
    placeholder: "Ask about your sessions…",
    "aria-label": "Ask hex",
  }) as HTMLTextAreaElement;
  input.value = draft;
  input.addEventListener("input", () => (draft = input.value));
  input.addEventListener("keydown", (e) => {
    e.stopPropagation();
    if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      send(input.value);
    } else if (e.key === "Escape") {
      setOpen(false);
    }
  });
  const go = busy()
    ? h("button.btn", { type: "button" }, "Stop")
    : h("button.btn.primary", { type: "button" }, "Ask");
  go.addEventListener("click", () => (busy() ? void invoke("assistant_stop") : send(input.value)));
  const foot = h("footer.ask-foot", {}, input, go);

  // Keep focus in an approval card (its reason box) across the re-render.
  const inCard = document.activeElement instanceof HTMLElement && document.activeElement.closest(".approval.inline") ? document.activeElement : null;
  const hadFocus = panel.contains(document.activeElement) && document.activeElement?.tagName === "TEXTAREA";
  const caret = hadFocus ? (document.activeElement as HTMLTextAreaElement).selectionStart : null;
  const oldTop = scroller?.scrollTop ?? 0;
  panel.replaceChildren(head, body, foot);
  body.scrollTop = pinned ? body.scrollHeight : oldTop;
  if (inCard) inCard.focus();
  else if (hadFocus) {
    input.focus();
    if (caret !== null) input.setSelectionRange(caret, caret);
  }
}

/** An error, with a way to the setting that fixes it when there is one. */
function errorNote(message: string): HTMLElement {
  const note = h("div.ask-error", { role: "alert" }, h("span", {}, message));
  if (/Settings/.test(message)) {
    const b = h("button.btn", { type: "button" }, "Open settings");
    b.addEventListener("click", () => openSettings("assistant"));
    note.append(b);
  }
  return note;
}
