// The sandboxes panel: every Docker sandbox, on this machine and in Docker's
// cloud, and what it's doing, so there's no need to open Docker's own UI.
// A sandbox a running session uses goes with that session; the rest can be
// stopped or removed here.

import { invoke } from "@tauri-apps/api/core";
import type { App } from "./app";
import type { SandboxEntry } from "./protocol";
import { fmtDuration, h, projectName, sessionLabel, toast } from "./ui";

const REFRESH_MS = 5000;

let dialog: HTMLDialogElement | null = null;

interface List {
  sandboxes: SandboxEntry[];
  notes: string[];
}

export function toggleSandboxes(app: App) {
  if (dialog?.open) {
    dialog.close();
    return;
  }
  const summary = h("div.sbx-summary", {}, "Looking…");
  const body = h("div.sbx-body", {});
  const notes = h("div.sbx-notes", {});
  const dlg = h(
    "dialog.sbx",
    { "aria-label": "Sandboxes" },
    h("div.sbx-head", {}, h("h2", {}, "Sandboxes"), summary, h("kbd", {}, "Esc")),
    notes,
    body,
  ) as HTMLDialogElement;
  dialog = dlg;
  document.body.append(dlg);

  let timer: number | undefined;
  let seq = 0;
  // A row asking "remove?" keeps asking until answered.
  let confirming: string | null = null;
  const busy = new Set<string>();
  let last: List = { sandboxes: [], notes: [] };

  const key = (b: SandboxEntry) => `${b.cloud ? "cloud" : "local"}:${b.name}`;

  const act = (b: SandboxEntry, action: "stop" | "remove") => {
    busy.add(key(b));
    confirming = null;
    render(last);
    invoke("sandbox_action", { name: b.name, cloud: b.cloud, action })
      .then(() => toast(`${action === "stop" ? "Stopped" : "Removed"} ${b.name}`))
      .catch((e) => toast(`Couldn't ${action} ${b.name}: ${e}`))
      .finally(() => {
        busy.delete(key(b));
        void refresh();
      });
  };

  const row = (b: SandboxEntry, now: number): HTMLElement => {
    const k = key(b);
    const session = b.session ? app.sessions.get(b.session) : undefined;
    const state = b.paused ? "paused" : b.status || "unknown";
    const running = b.status === "running" && !b.paused;
    const billed = b.cloud && running;
    const facts: (string | HTMLElement)[] = [b.agent || "sandbox"];
    if (b.cloud && b.cpus) facts.push(`${b.cpus} vCPU, ${Math.round((b.memory_mib ?? 0) / 1024)} GB`);
    if (b.created) facts.push(`made ${fmtDuration(now - Date.parse(b.created))} ago`);
    if (billed && b.expires) {
      const left = Date.parse(b.expires) - now;
      if (left > 0) facts.push(`stops by itself in ${fmtDuration(left)} unless hex extends it`);
    }
    const who = session
      ? h("button.sbx-session", { type: "button", title: "Show this session" }, `${projectName(session)} · ${sessionLabel(session)}`)
      : b.session
        ? h("span.sbx-dim", {}, "hex's, for a session that has ended")
        : b.folder
          ? h("span.sbx-dim", {}, b.folder.split("/").filter(Boolean).pop() ?? "")
          : h("span.sbx-dim", {}, "not made by hex");
    if (session) who.addEventListener("click", () => {
      dlg.close();
      app.show(session.id);
    });

    const actions = h("div.sbx-actions", {});
    if (busy.has(k)) {
      actions.append(h("span.sbx-dim", {}, "Working…"));
    } else if (b.live) {
      actions.append(h("span.sbx-dim", { title: "It stops when the session ends, and goes when you remove the session" }, "Ends with its session"));
    } else if (confirming === k) {
      const yes = h("button.btn.danger", { type: "button" }, "Remove");
      const no = h("button.btn", { type: "button" }, "Keep");
      yes.addEventListener("click", () => act(b, "remove"));
      no.addEventListener("click", () => {
        confirming = null;
        render(last);
      });
      actions.append(h("span.sbx-ask", {}, b.cloud ? "Remove it and its files?" : "Remove it? Your project files stay."), no, yes);
    } else {
      if (b.status === "running") {
        const stop = h("button.btn", { type: "button" }, "Stop");
        stop.addEventListener("click", () => act(b, "stop"));
        actions.append(stop);
      }
      const remove = h("button.btn", { type: "button" }, "Remove…");
      remove.addEventListener("click", () => {
        confirming = k;
        render(last);
      });
      actions.append(remove);
    }

    return h(
      `div.sbx-row.st-${state.replace(/[^a-z]/g, "")}`,
      {},
      h("span.sbx-state", { title: billed ? "Running in Docker's cloud: billed per second" : "" }, h("span.sbx-dot"), state, billed ? h("span.sbx-billed", {}, "billed") : null),
      h("div.sbx-main", {}, h("div.sbx-name", {}, h("span.mono", {}, b.name), who), h("div.sbx-facts", {}, facts.join(" · "))),
      actions,
    );
  };

  const render = (list: List) => {
    last = list;
    const now = Date.now();
    const local = list.sandboxes.filter((b) => !b.cloud);
    const cloud = list.sandboxes.filter((b) => b.cloud);
    const runningCloud = cloud.filter((b) => b.status === "running" && !b.paused).length;
    const running = list.sandboxes.filter((b) => b.status === "running" && !b.paused).length;
    summary.textContent = list.sandboxes.length
      ? `${running} running${runningCloud ? `, ${runningCloud} of them in the cloud (billed)` : ""} · ${list.sandboxes.length} in all`
      : "None";
    notes.replaceChildren(...list.notes.map((n) => h("p", {}, n)));
    const section = (title: string, rows: SandboxEntry[], empty: string) =>
      h("section", {}, h("h3", {}, title), ...(rows.length ? rows.map((b) => row(b, now)) : [h("p.sbx-dim.sbx-empty", {}, empty)]));
    body.replaceChildren(
      section("Docker's cloud", cloud, "No cloud sandboxes."),
      section("This machine", local, "No sandboxes on this machine."),
    );
  };

  const refresh = async () => {
    const mine = ++seq;
    try {
      const list = await invoke<List>("list_sandboxes");
      if (mine === seq && dlg.open) render(list);
    } catch (e) {
      if (mine === seq) summary.textContent = `Couldn't list sandboxes: ${e}`;
    }
  };

  const tick = async () => {
    await refresh();
    if (dlg.open) timer = window.setTimeout(tick, REFRESH_MS);
  };

  dlg.addEventListener("click", (e) => {
    if (e.target === dlg) dlg.close();
  });
  dlg.addEventListener("close", () => {
    clearTimeout(timer);
    dlg.remove();
    if (dialog === dlg) dialog = null;
  });
  dlg.showModal();
  void tick();
}
