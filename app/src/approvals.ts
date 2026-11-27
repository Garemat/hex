// Approval cards: a model (the assistant, or any MCP client) asked hex to
// act, e.g. start a session or type into one. hexd holds the action; the
// card shows exactly what will run, and nothing happens until you allow it.
// Cards stack in the corner of the window and work with the panel closed.

import { invoke } from "@tauri-apps/api/core";
import type { Approval } from "./protocol";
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

export function showApproval(a: Approval) {
  if (cards.has(a.id)) return;
  const answer = (allow: boolean) => {
    card.classList.add("answered");
    invoke("approve", { id: a.id, allow }).catch((e) => {
      card.classList.remove("answered");
      toast(`Couldn't answer: ${e}`);
    });
  };
  const allow = h("button.btn.primary", { type: "button" }, "Allow");
  const refuse = h("button.btn", { type: "button" }, "Refuse");
  allow.addEventListener("click", () => answer(true));
  refuse.addEventListener("click", () => answer(false));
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
    h("div.appr-acts", {}, refuse, allow),
  );
  card.dataset.timer = String(timer);
  cards.set(a.id, card);
  host().append(card);
  allow.focus();
}

export function resolveApproval(id: number) {
  const card = cards.get(id);
  if (!card) return;
  clearInterval(Number(card.dataset.timer));
  card.remove();
  cards.delete(id);
}

/** Forget every card (hexd re-sends the pending ones when we reconnect). */
export function clearApprovals() {
  for (const id of [...cards.keys()]) resolveApproval(id);
}
