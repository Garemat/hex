// Updates (src-tauri/src/update.rs): look for a newer release now and then,
// and show a button in the title bar when there is one. hex installs it
// itself, or names the package-manager command, or links to the download.

import { invoke } from "@tauri-apps/api/core";
import { h, toast } from "./ui";

type How = { kind: "install" } | { kind: "command"; command: string } | { kind: "download"; url: string };
interface Available {
  version: string;
  notes: string | null;
  how: How;
}

const EVERY = 6 * 60 * 60 * 1000;

/** What the button does, and its tooltip. */
export function describe(a: Available): { label: string; title: string } {
  const label = `Update to ${a.version}`;
  switch (a.how.kind) {
    case "install":
      return { label, title: "Download, install and restart hex. Your sessions come back." };
    case "command":
      return { label, title: `Copies the command that updates hex: ${a.how.command}` };
    case "download":
      return { label, title: "Opens the release page to download the new version." };
  }
}

function show(a: Available) {
  document.getElementById("updateBtn")?.remove();
  const { label, title } = describe(a);
  const btn = h("button.btn.small.update", { id: "updateBtn", type: "button", title }, label);
  btn.addEventListener("click", () => {
    const how = a.how;
    if (how.kind === "command") {
      void invoke("clipboard_write", { text: how.command })
        .then(() => toast(`Copied. Run it in a terminal: ${how.command}`))
        .catch(() => toast(`Run it in a terminal: ${how.command}`));
    } else if (how.kind === "download") {
      void invoke("open_url", { url: how.url }).catch((e) => toast(String(e)));
    } else {
      btn.disabled = true;
      btn.textContent = "Updating…";
      invoke("update_install").catch((e) => {
        btn.disabled = false;
        btn.textContent = label;
        toast(`Couldn't update: ${e}`);
      });
    }
  });
  document.getElementById("castBtn")?.before(btn);
}

async function check() {
  const a = await invoke<Available | null>("update_check").catch(() => null);
  if (a) show(a);
}

/** Look shortly after start, then every few hours. */
export function startUpdateChecks() {
  setTimeout(() => void check(), 15_000);
  setInterval(() => void check(), EVERY);
}
