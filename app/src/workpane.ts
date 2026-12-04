// A piece of work's slot in the grid. One slot follows the work through its
// stages, so attention stays in one place even with several in a tab:
//
//   planning      the planner
//   reviewing     the planner and the reviewer, side by side
//   reconciling   the planner, folding the review in
//   ready         the review first (to settle what the models disagree on),
//                 then the plan, with Build
//   building      the builder (the planner has ended; the plan and review
//                 are in the sidebar)
//   verifying     the builder and the verifier, side by side; findings go
//                 back to the builder, which then finishes once more

import { invoke } from "@tauri-apps/api/core";
import type { App } from "./app";
import { runsAs } from "./agents";
import { config } from "./config";
import { buildDocPane } from "./docpane";
import type { PaneNode, RouteInfo, SessionInfo, Stage, WorkInfo } from "./protocol";
import { provider as providerOf } from "./catalog";
import { cacheRing, contextChip, h, hexmark, modelChip, stateKey, stateText, toast } from "./ui";
import { gitOn } from "./gitflow";
import { buildBranch } from "./buildbranch";

type Face = "review" | "plan" | "planner";
/** At "ready", which face each work shows (the review comes first). */
const faces = new Map<string, Face>();

const join = (folder: string, name: string) => `${folder.replace(/[\\/]+$/, "")}/${name}`;
export const planPath = (w: WorkInfo) => join(w.folder, "PLAN.md");
export const reviewPath = (w: WorkInfo) => join(w.folder, "REVIEW.md");
export const verifyPath = (w: WorkInfo) => join(w.folder, "VERIFY.md");
/** At "ready", whether Build also verifies (when settings say ask). */
const verifyChoice = new Map<string, boolean>();
/** At "ready", where the build would start: the planner's tool, unless
 * it's near its plan limit and another has room (asked of hexd now and
 * then), and whether the user ticked the switch. */
const buildRoute = new Map<string, { route: RouteInfo; at: number }>();
const buildSwitch = new Map<string, boolean>();

function routeBuild(app: App, w: WorkInfo, lead: string | null) {
  const known = buildRoute.get(w.id);
  if (known && Date.now() - known.at < 60_000) return known.route;
  buildRoute.set(w.id, { route: known?.route ?? ({} as RouteInfo), at: Date.now() });
  invoke<RouteInfo>("route", { teams: true, from: lead })
    .then((r) => {
      const before = JSON.stringify(known?.route ?? null);
      buildRoute.set(w.id, { route: r, at: Date.now() });
      if (JSON.stringify(r) !== before) app.layoutChanged();
    })
    .catch(() => {});
  return known?.route ?? null;
}

/** The spell Build should use: the router's, when it moved and the switch is on. */
function buildSpell(w: WorkInfo): string | null {
  const r = buildRoute.get(w.id)?.route;
  if (!r?.spell || r.tool === r.preferred) return null;
  return buildSwitch.get(w.id) ?? true ? r.spell : null;
}

const STAGE_TEXT: Record<Stage, string> = {
  planning: "Planning",
  reviewing: "Second opinion running",
  reconciling: "Folding in the review",
  ready: "Ready to build",
  building: "Building",
  verifying: "Verifying",
  done: "Built",
};

function face(w: WorkInfo): Face {
  const f = faces.get(w.id);
  if (f) return f;
  return w.reviewed ? "review" : "plan";
}

function terminal(app: App, s: SessionInfo | undefined, label?: string): HTMLElement {
  if (!s) return h("div.work-gone", {}, "This session has ended.");
  const host = h("div.pane-body");
  host.append(app.terminals.get(s.id).el);
  app.terminals.revealed(s.id);
  if (!label) return host;
  return h(
    "div.work-col",
    {},
    h("div.work-col-head", {}, h(`span.chip.st-${stateKey(s)}`, {}, hexmark(), label), h("span.sub", {}, stateText(s))),
    host,
  );
}

function stepper(w: WorkInfo): HTMLElement {
  const steps: { name: string; state: "done" | "now" | "todo" }[] = [];
  const at = (stages: Stage[]) => stages.includes(w.stage);
  steps.push({ name: "Plan", state: at(["planning", "reconciling"]) ? "now" : "done" });
  if (w.reviewed || w.reviewer || w.stage === "reviewing") {
    steps.push({ name: "Review", state: w.stage === "reviewing" ? "now" : at(["planning"]) ? "todo" : "done" });
  }
  const built = w.stage === "verifying" || w.stage === "done";
  steps.push({ name: "Build", state: w.stage === "building" ? "now" : built ? "done" : "todo" });
  if (w.verify || w.verified || w.stage === "verifying") {
    steps.push({ name: "Verify", state: w.stage === "verifying" ? "now" : w.verified ? "done" : "todo" });
  }
  if (w.publish) {
    steps.push({ name: "PR", state: w.publish.state === "published" ? "done" : w.publish.state === "publishing" ? "now" : "todo" });
  }
  return h(
    "ol.work-steps",
    { "aria-label": "Stage" },
    ...steps.map((s, i) => h(`li.${s.state}`, {}, i ? h("span.arrow", {}, "▸") : "", s.name)),
  );
}

/** At "done": publish (checks, push, draft PR), and where that got to. */
function publishControls(w: WorkInfo): HTMLElement[] {
  const p = w.publish;
  const publish = (label: string, title: string) => {
    const b = h("button.btn.small", { type: "button", title }, label) as HTMLButtonElement;
    b.addEventListener("click", () => {
      b.disabled = true;
      void invoke("publish_work", { work: w.id })
        .catch((e) => toast(`Couldn't publish: ${String(e).split("\n")[0]}`))
        .finally(() => (b.disabled = false));
    });
    return b;
  };
  if (!p) return [publish("Publish", "Run the push checks, push the branch and open a draft PR")];
  if (p.state === "publishing") return [h("span.chip", { title: "Checks, push, then the PR" }, "Publishing…")];
  const link: HTMLElement | null = p.pr_url
    ? (() => {
        const a = h("button.chip.work-pr", { type: "button", title: `${p.pr_url}\nOpen the PR` }, `PR #${p.pr_number ?? ""}`);
        a.addEventListener("click", () => void invoke("open_url", { url: p.pr_url }).catch((e) => toast(String(e))));
        return a;
      })()
    : null;
  const update = publish("Update PR", "Push what's new and refresh the PR's details");
  if (p.state === "published") return link ? [link, update] : [update];
  const why = p.stage === "checks" ? "Checks failed" : p.stage === "push" ? "Push failed" : p.stage === "pr" ? "PR not opened" : "Not published";
  return [
    h("span.chip.st-attention", { title: p.message ?? "" }, why),
    ...(link ? [link] : []),
    publish("Retry", p.message ? `${p.message}\n\nTry again` : "Try again"),
  ];
}

export function buildWorkPane(app: App, node: PaneNode, w: WorkInfo, focused: boolean): HTMLElement {
  const planner = w.planner ? app.sessions.get(w.planner) : undefined;
  const reviewer = w.reviewer ? app.sessions.get(w.reviewer) : undefined;
  const builder = w.builder ? app.sessions.get(w.builder) : undefined;
  const verifier = w.verifier ? app.sessions.get(w.verifier) : undefined;
  const current = w.stage === "building" || w.stage === "verifying" || w.stage === "done" ? builder : planner;
  const el = h(`section.pane.work-pane.stage-${w.stage}${current ? `.st-${stateKey(current)}` : ""}${focused ? ".focused" : ""}`, {
    "data-pid": node.id,
    "data-work": w.id,
  });
  el.addEventListener("pointerdown", () => app.focusPane(node.id), true);

  const close = h("button.icon-btn", { type: "button", "aria-label": "Close pane", title: "Close pane (the work carries on; it's in the sidebar)" }, "×");
  close.addEventListener("click", () => app.closePane(node.id));
  const switcher: HTMLElement[] = [];
  if (w.stage === "ready") {
    const tab = (f: Face, label: string, show: boolean) => {
      if (!show) return null;
      const b = h("button.work-face", { type: "button", "aria-pressed": String(face(w) === f) }, label);
      b.addEventListener("click", () => {
        faces.set(w.id, f);
        app.layoutChanged();
      });
      return b;
    };
    switcher.push(
      h(
        "div.work-faces",
        { role: "group", "aria-label": "Show" },
        ...[tab("review", "Review", w.reviewed), tab("plan", "Plan", true), tab("planner", "Planner", !!planner)].filter((b): b is HTMLButtonElement => !!b),
      ),
    );
  }
  // At the plan: verify the build when it's done? Asked here when settings
  // say ask (Build reads it).
  const lead = app.spells.find((s) => s.name === planner?.spell)?.tool ?? null;
  const verifierRuns = runsAs("verifier", lead);
  if (w.stage === "ready" && face(w) === "plan" && config.settings.build.verify.when === "ask" && verifierRuns) {
    const box = h("input", { type: "checkbox" }) as HTMLInputElement;
    box.checked = verifyChoice.get(w.id) ?? false;
    box.addEventListener("change", () => verifyChoice.set(w.id, box.checked));
    switcher.push(h("label.inline-check.work-verify", { title: "When the builder finishes, the verifier checks the build against the plan" }, box, h("span.label", {}, `Verify on ${verifierRuns}`)));
  }
  // At the plan: the planner's tool near its limit? Offer to build elsewhere.
  if (w.stage === "ready" && face(w) === "plan") {
    const r = routeBuild(app, w, lead);
    if (r?.note && r.tool && r.tool !== r.preferred && r.spell) {
      const box = h("input", { type: "checkbox" }) as HTMLInputElement;
      box.checked = buildSwitch.get(w.id) ?? true;
      box.addEventListener("change", () => buildSwitch.set(w.id, box.checked));
      const name = providerOf(r.tool)?.tool ?? r.spell;
      switcher.push(h("label.inline-check.work-verify", { title: r.note }, box, h("span.label", {}, `Build on ${name}`)));
    } else if (r?.note) {
      switcher.push(h("span.chip.st-attention", { title: r.note }, "Near its limit"));
    }
  }
  // Publishing is for repos with hex's git workflow on.
  if (w.stage === "done" && (w.publish || gitOn(w.repo?.root ?? w.folder))) switcher.push(...publishControls(w));
  const head = h(
    "header.pane-head.work-head",
    { title: w.folder },
    h("div.title", {}, h("span.proj", {}, w.repo?.name ?? w.folder.split(/[\\/]/).pop() ?? ""), h("span.br", {}, w.title || "New plan")),
    stepper(w),
    h("div.spacer"),
    ...switcher,
    h(`span.chip.work-stage`, {}, STAGE_TEXT[w.stage]),
    // The session on screen: its model, context and cache, as on any pane.
    ...(current ? [modelChip(current), contextChip(current), cacheRing(current)] : []),
    close,
  );

  let body: HTMLElement;
  switch (w.stage) {
    case "planning":
    case "reconciling":
      body = terminal(app, planner);
      break;
    case "reviewing":
      body = h("div.work-split", {}, terminal(app, planner, "Planner"), terminal(app, reviewer, "Second opinion"));
      break;
    case "ready": {
      const f = face(w);
      if (f === "planner") {
        body = terminal(app, planner);
        break;
      }
      const doc = buildDocPane(app, { ...node, doc: { path: f === "review" ? reviewPath(w) : planPath(w), session: w.planner } }, focused, {
        embedded: true,
        build:
          f === "plan"
            ? {
                enabled: true,
                why: "End the planner and start building from this plan, here",
                run: () =>
                  void buildBranch(w.folder)
                    .then((branch) => {
                      // Cancelled: nothing starts.
                      if (branch === null) return;
                      return invoke("build_work", { work: w.id, verify: verifyChoice.get(w.id) ?? null, spell: buildSpell(w), branch: branch ?? null });
                    })
                    .catch((e) => toast(`Couldn't start the build: ${e}`)),
              }
            : undefined,
      });
      if (f === "review") {
        const next = h("button.btn.small.primary", { type: "button" }, "Continue to the plan");
        next.addEventListener("click", () => {
          faces.set(w.id, "plan");
          app.layoutChanged();
        });
        body = h(
          "div.work-doc",
          {},
          h("div.doc-note.old", {}, "Read the second opinion first: settle anything the models disagree on with the planner, then go on to the plan.", next),
          doc,
        );
      } else {
        body = h("div.work-doc", {}, doc);
      }
      break;
    }
    case "verifying":
      body = h("div.work-split", {}, terminal(app, builder, "Builder"), terminal(app, verifier, "Verifier"));
      break;
    default:
      body = terminal(app, builder);
  }
  el.append(head, body);
  return el;
}
