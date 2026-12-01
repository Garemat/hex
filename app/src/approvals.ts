// Approval cards: a model (the assistant, or any MCP client) asked hex to
// act, e.g. start a session or type into one. hexd holds the action; the
// card shows exactly what will run, and nothing happens until you allow it.
// Cards stack in the corner of the window; the assistant shows its own in
// its conversation while open. Rejecting can say why, for the model.

import { invoke } from "@tauri-apps/api/core";
import type { Approval, TaskInfo } from "./protocol";
import { fmtDuration, h, toast } from "./ui";

let stack: HTMLElement | null = null;
const cards = new Map<number, HTMLElement>();

function host(): HTMLElement {
  if (!stack) {
    stack = h("section.approvals", { "aria-label": "Waiting for your approval", "aria-live": "assertive" });
    document.body.append(stack);
  }
  return stack;
}

/**
 * Somewhere else to show a card: the assistant shows its own approvals in
 * its conversation. Returns whether it took the card.
 */
let inline: (a: Approval, card: HTMLElement) => boolean = () => false;
let onResolved: (id: number) => void = () => {};
export function setInlineApprovals(take: typeof inline, resolved: typeof onResolved) {
  inline = take;
  onResolved = resolved;
}

export function showApproval(a: Approval) {
  if (cards.has(a.id)) return;
  const picks = (a.choices ?? []).map((c) => {
    const box = h("input", { type: "checkbox" }) as HTMLInputElement;
    box.checked = c.on;
    return { key: c.key, box, el: h("label.appr-choice", {}, box, h("span", {}, c.label)) };
  });
  const answer = (allow: boolean, reason?: string) => {
    card.classList.add("answered");
    const choices = Object.fromEntries(picks.map((p) => [p.key, p.box.checked]));
    invoke("approve", { id: a.id, allow, choices, reason: reason?.trim() || null }).catch((e) => {
      card.classList.remove("answered");
      toast(`Couldn't answer: ${e}`);
    });
  };
  const allow = h("button.btn.primary", { type: "button" }, a.labels?.allow ?? "Allow");
  const reject = h("button.btn", { type: "button" }, a.labels?.reject ?? "Reject");
  allow.addEventListener("click", () => answer(true));
  // A choice of hex's own ("Wait"): no reason to give.
  if (a.labels) reject.addEventListener("click", (e) => {
    e.stopImmediatePropagation();
    answer(false);
  });
  const acts = h("div.appr-acts", {}, reject, allow);
  // Rejecting asks why (optional), so the model can adjust rather than stop.
  const why = h("input.appr-why", { type: "text", placeholder: "Why? (optional; the model sees this)", "aria-label": "Why you're rejecting it" }) as HTMLInputElement;
  const send = h("button.btn.primary", { type: "button" }, "Reject");
  const back = h("button.btn", { type: "button" }, "Back");
  const reasonRow = h("div.appr-acts.appr-reason", {}, why, back, send);
  reasonRow.hidden = true;
  reject.addEventListener("click", () => {
    acts.hidden = true;
    reasonRow.hidden = false;
    why.focus();
  });
  back.addEventListener("click", () => {
    reasonRow.hidden = true;
    acts.hidden = false;
    allow.focus();
  });
  send.addEventListener("click", () => answer(false, why.value));
  why.addEventListener("keydown", (e) => {
    e.stopPropagation();
    if (e.key === "Enter" && !e.isComposing) answer(false, why.value);
    else if (e.key === "Escape") back.click();
  });
  const left = h("span.appr-left", {});
  const tick = () => {
    const ms = a.expires_ms - Date.now();
    left.textContent = ms > 0 ? `${fmtDuration(ms)} left` : "lapsed";
  };
  tick();
  const timer = window.setInterval(tick, 1000);
  const card = h(
    "article.approval",
    { role: "alertdialog", "aria-label": a.title },
    h("div.appr-head", {}, h("span.appr-who", {}, `${a.caller} wants to`), left),
    h("div.appr-title", {}, a.title),
    h("dl.appr-details", {}, ...a.details.flatMap(([k, v]) => [h("dt", {}, k), h("dd", {}, v)])),
    ...picks.map((p) => p.el),
    acts,
    reasonRow,
  );
  card.dataset.timer = String(timer);
  cards.set(a.id, card);
  if (inline(a, card)) card.classList.add("inline");
  else host().append(card);
  // Only when nothing else has focus: taking it from a terminal or a box
  // you're typing in would lose what you type, or let an Enter meant for
  // them answer the card.
  const at = document.activeElement;
  if (!at || at === document.body) allow.focus({ preventScroll: true });
}

export function resolveApproval(id: number) {
  const card = cards.get(id);
  if (!card) return;
  clearInterval(Number(card.dataset.timer));
  card.remove();
  cards.delete(id);
  onResolved(id);
}

/** Forget every card (hexd re-sends the pending ones when we reconnect). */
export function clearApprovals() {
  for (const id of [...cards.keys()]) resolveApproval(id);
}

/* ---------- background work ---------- */

const tasks = new Map<number, HTMLElement>();

/**
 * A card for background work (a second opinion): "running" while it goes,
 * then what it used and a button to open the result. Done cards fade after
 * a while; failed ones stay until closed.
 */
export function showTask(t: TaskInfo, open: (path: string, session: string | null) => void) {
  tasks.get(t.id)?.remove();
  const close = h("button.icon-btn", { type: "button", "aria-label": "Dismiss" }, "×");
  const card = h(
    `article.approval.task.${t.state}`,
    { role: "status" },
    h("div.appr-head", {}, h("span.appr-who", {}, t.state === "running" ? "Working…" : t.state === "done" ? "Done" : "Failed"), close),
    h("div.appr-title", {}, t.title),
    h("div.task-detail", {}, t.detail),
  );
  close.addEventListener("click", () => {
    card.remove();
    tasks.delete(t.id);
  });
  if (t.path) {
    const path = t.path;
    const b = h("button.btn.primary", { type: "button" }, `Open ${path.split(/[\\/]/).pop()}`);
    b.addEventListener("click", () => {
      open(path, t.session);
      card.remove();
      tasks.delete(t.id);
    });
    card.append(h("div.appr-acts", {}, b));
  }
  tasks.set(t.id, card);
  host().append(card);
  if (t.state === "done") {
    window.setTimeout(() => {
      if (tasks.get(t.id) === card) {
        card.remove();
        tasks.delete(t.id);
      }
    }, 30_000);
  }
}
