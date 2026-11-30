// Settings → Custom tools: spells that point an agent tool (or a plain
// shell) at another API: a company gateway, a local model server, any
// OpenAI- or Anthropic-compatible endpoint. Saved to spells.toml. hex never
// stores the key: it keeps the name of a variable or a command that prints
// the key, and looks it up at each launch.

import { invoke } from "@tauri-apps/api/core";
import type { Endpoint, SpellEdit, SpellInfo } from "./protocol";
import { h, toast } from "./ui";

let spells: SpellInfo[] = [];
let saved: (list: SpellInfo[]) => void = () => {};
let editing: string | null = null;

/** The spells as hexd has them now (main.ts passes each list on). */
export function spellsChanged(list: SpellInfo[]) {
  spells = list;
}

/** Tell the app when Settings changes the spells. */
export function onSpellsSaved(f: (list: SpellInfo[]) => void) {
  saved = f;
}

async function save(name: string, spell: SpellEdit | null) {
  const list = await invoke<SpellInfo[]>("save_spell", { name, spell });
  spells = list;
  saved(list);
}

type Runs = "hex-chat" | "claude" | "codex" | "shell" | "other";

const RUNS: [Runs, string, string][] = [
  ["hex-chat", "hex chat", "For a hosted agent: a conversation that reads your project freely and asks before it edits files or runs commands"],
  ["claude", "Claude Code", "Anthropic-compatible endpoint (a gateway such as LiteLLM, or a local server)"],
  ["codex", "Codex", "OpenAI-compatible endpoint, as a provider of its own"],
  ["shell", "Terminal", "Your shell, with OPENAI_BASE_URL, OPENAI_API_KEY and OPENAI_MODEL set for whatever you run in it"],
  ["other", "Another program", "Started with the same OPENAI_* variables"],
];

function runsOf(s: SpellInfo | null): Runs {
  if (!s) return "hex-chat";
  if (s.tool === "claude" || s.tool === "codex" || s.tool === "hex-chat") return s.tool;
  return s.cmd ? "other" : "shell";
}

/** What a spell's card says about it. */
function summary(s: SpellInfo): string {
  const ep = s.endpoint;
  const runs = RUNS.find(([r]) => r === runsOf(s))?.[1] ?? "";
  if (!ep) return runs;
  const key = ep.key_env ? `key from $${ep.key_env}` : ep.key_cmd ? "key from a command" : "no key";
  return [runs, ep.url, ep.model, key].filter(Boolean).join(" · ");
}

export function customTools(rerender: () => void): HTMLElement[] {
  const mine = spells.filter((s) => s.custom && s.endpoint);
  const list = h("div.agent-list", {});
  for (const s of mine) {
    const open = editing === s.name;
    const head = h("button.agent-head", { type: "button", "aria-expanded": String(open) }, h("span.agent-name", {}, s.name), h("span.sub", {}, summary(s)));
    head.addEventListener("click", () => {
      editing = open ? null : s.name;
      rerender();
    });
    const el = h("div.agent", {}, head);
    if (s.description) el.append(h("div.sub.agent-desc", {}, s.description));
    if (open) el.append(form(s, rerender));
    list.append(el);
  }
  if (!mine.length && editing !== "") list.append(h("p.ins-empty", {}, "No custom tools yet."));
  if (editing === "") list.append(h("div.agent", {}, form(null, rerender)));
  const add = h("button.btn", { type: "button" }, "Add a custom tool");
  add.addEventListener("click", () => {
    editing = "";
    rerender();
  });
  return [
    h(
      "fieldset",
      {},
      h("legend", {}, "Custom tools"),
      h(
        "div.preview",
        {},
        "Run hex chat, Claude Code, Codex or a plain terminal against another API: a hosted company agent, a gateway, a local model server, any OpenAI- or Anthropic-compatible endpoint. Each one is a spell, so it shows up in the cast dialog and in routing. Saved to spells.toml.",
      ),
      h(
        "div.preview",
        {},
        "hex never stores the key. Give the name of an environment variable (hexd reads your login shell's variables when it starts) or a command that prints the key, such as secret-tool lookup …, op read … or security find-generic-password -w …. It's looked up at each launch and given only to that session.",
      ),
      list,
      editing === "" ? "" : h("div.setrow", {}, h("span"), h("span.setctl", {}, add)),
    ),
  ];
}

function form(s: SpellInfo | null, rerender: () => void): HTMLElement {
  const ep: Endpoint = { ...(s?.endpoint ?? { url: "" }) };
  const row = (label: string, sub: string, control: HTMLElement) =>
    h("label.setrow", {}, h("span", {}, h("span", {}, label), sub ? h("span.sub.block", {}, sub) : ""), h("span.setctl", {}, control));
  const text = (value: string, label: string, placeholder: string) =>
    h("input.settext", { type: "text", value, placeholder, "aria-label": label, spellcheck: false, autocomplete: "off" }) as HTMLInputElement;

  const name = text(s?.name ?? "", "Name", "e.g. work-gpt");
  name.disabled = !!s;
  const runs = h("select.setsel", { "aria-label": "Runs" }, ...RUNS.map(([v, label]) => h("option", { value: v }, label))) as HTMLSelectElement;
  runs.value = runsOf(s);
  const runsNote = h("span.sub.block", {});
  const program = text(s?.cmd && runsOf(s) === "other" ? s.cmd : "", "Program", "e.g. aider");
  const programRow = row("Program", "On PATH, or a full path", program);
  const url = text(ep.url, "Endpoint URL", "https://llm.example.com/v1");
  const keyFrom = h(
    "select.setsel",
    { "aria-label": "Key from" },
    h("option", { value: "none" }, "No key"),
    h("option", { value: "env" }, "An environment variable"),
    h("option", { value: "cmd" }, "A command"),
  ) as HTMLSelectElement;
  keyFrom.value = ep.key_env ? "env" : ep.key_cmd ? "cmd" : "none";
  const key = text(ep.key_env ?? ep.key_cmd ?? "", "Key variable or command", "");
  const keyRow = row("Key", "", key);
  const model = text(ep.model ?? "", "Model", "the endpoint's default");
  const wire = h("select.setsel", { "aria-label": "API" }, h("option", { value: "responses" }, "Responses"), h("option", { value: "chat" }, "Chat Completions")) as HTMLSelectElement;
  wire.value = ep.wire_api ?? "responses";
  const wireRow = row("API", "What the endpoint speaks (Codex only)", wire);
  const description = text(s?.description ?? "", "Description", "Shown in the cast dialog");

  const sync = () => {
    runsNote.textContent = RUNS.find(([r]) => r === runs.value)?.[2] ?? "";
    programRow.hidden = runs.value !== "other";
    wireRow.hidden = runs.value !== "codex";
    keyRow.hidden = keyFrom.value === "none";
    key.placeholder = keyFrom.value === "env" ? "e.g. WORK_LLM_KEY" : "e.g. secret-tool lookup hex work-llm";
  };
  runs.addEventListener("change", sync);
  keyFrom.addEventListener("change", sync);
  sync();

  const saveBtn = h("button.btn.primary", { type: "button" }, s ? "Save" : "Add");
  const cancel = h("button.btn", { type: "button" }, "Cancel");
  cancel.addEventListener("click", () => {
    editing = null;
    rerender();
  });
  saveBtn.addEventListener("click", () => {
    const n = name.value.trim().toLowerCase().replace(/[^a-z0-9_-]+/g, "-");
    if (!n) return name.focus();
    if (!s && spells.some((x) => x.name === n)) return toast(`There's already a spell called ${n}`);
    if (!/^https?:\/\//.test(url.value.trim())) {
      toast("The endpoint URL starts with http:// or https://");
      return url.focus();
    }
    if (runs.value === "other" && !program.value.trim()) return program.focus();
    if (keyFrom.value !== "none" && !key.value.trim()) return key.focus();
    const r = runs.value as Runs;
    const edit: SpellEdit = {
      description: description.value.trim() || null,
      tool: r === "claude" || r === "codex" || r === "hex-chat" ? r : null,
      cmd: r === "other" ? program.value.trim() : r === "shell" ? null : (s?.tool === r ? (s.cmd ?? null) : null),
      endpoint: {
        url: url.value.trim(),
        key_env: keyFrom.value === "env" ? key.value.trim() : null,
        key_cmd: keyFrom.value === "cmd" ? key.value.trim() : null,
        model: model.value.trim() || null,
        wire_api: r === "codex" && wire.value !== "responses" ? wire.value : null,
      },
    };
    saveBtn.disabled = true;
    save(n, edit)
      .then(() => {
        editing = null;
        toast(`Saved ${n}. Start it from the cast dialog.`);
        rerender();
      })
      .catch((e) => {
        saveBtn.disabled = false;
        toast(`Couldn't save ${n}: ${e}`);
      });
  });

  const buttons = h("span.setctl", {}, cancel, saveBtn);
  if (s) {
    const remove = h("button.btn", { type: "button" }, "Remove");
    let armed = false;
    remove.addEventListener("click", () => {
      // Two clicks: the first arms it (the app can't show a confirm box).
      if (!armed) {
        armed = true;
        remove.textContent = "Click again to remove";
        return;
      }
      save(s.name, null)
        .then(() => {
          editing = null;
          toast(`Removed ${s.name}`);
          rerender();
        })
        .catch((e) => toast(`Couldn't remove ${s.name}: ${e}`));
    });
    buttons.prepend(remove);
  }

  return h(
    "div.agent-edit",
    {},
    row("Name", "Letters, digits and dashes", name),
    h("label.setrow", {}, h("span", {}, h("span", {}, "Runs"), runsNote), h("span.setctl", {}, runs)),
    programRow,
    row("Endpoint URL", "The API's base URL", url),
    row("Key from", "", keyFrom),
    keyRow,
    row("Model", "Unless you pick one when starting it", model),
    wireRow,
    row("Description", "", description),
    h("div.setrow", {}, h("span"), buttons),
  );
}
