# hex-chat: a terminal client for a hosted agent

Status: built 2026-11-30 on `release/v0.2`. Tested against a stand-in
endpoint (tool calls, approvals refused when nobody can answer, saved
conversations) and against Ollama with qwen3:4b (it listed the project,
read two files without asking, and answered). Not yet tried against a
real hosted agent.

## The goal

A company runs its own agent (Claude with company plugins, skills and
policies) on a cluster, behind an OpenAI-compatible endpoint. Developers
talk to it from a terminal, and it can act on their machine (read the
repo, edit files, run tests). Policy lives in one place, the hosted agent;
the terminal side is a thin client that does what the agent asks, with the
developer's approval for anything that changes something.

Agent CLIs such as opencode or Qwen Code are the wrong shape for this:
they're agents themselves. They send their own ~10k-token prompt and tool
set with every turn (measured 2026-11-30), run their own tools outside the
hosted agent's policies, and pick up local files on their own (opencode
copies `~/.claude/CLAUDE.md` into every prompt). hex-chat sends a short
prompt and its local tools, and nothing else unless the developer adds it.

## Shape

- `hex-chat`, a binary shipped beside hexd like `hex-git`. Run it in any
  terminal, or as a spell: `cmd = "hex-chat"` with an `endpoint`. It reads
  the endpoint from `OPENAI_BASE_URL`, `OPENAI_API_KEY` and `OPENAI_MODEL`,
  which hex already sets for a spell's endpoint (the key from `key_env` or
  `key_cmd`, never stored).
- Chat Completions with streaming; the conversation is sent each turn
  (the API is stateless). The streaming client is the one hex's assistant
  already uses, moved into a shared `hex-llm` crate.
- System prompt: short and replaceable (`HEX_CHAT_SYSTEM`, or
  `~/.config/hex/chat.md`). Default: you're talking to a developer in a
  terminal; answer conversationally, and use the local tools when the task
  needs their machine. Plus an environment note: folder, OS, git branch.
- Commands: `/file <path>` (attach a file), `/new`, `/help`, `/quit`.
  Piped input is sent as the first message (`git diff | hex-chat "review
  this"`).

## Acting on the developer's machine

Standard OpenAI tool calling. hex-chat lists its tools in each request;
the hosted agent offers them to its model next to its own server-side
tools and hands calls to them back to the client (`tool_calls`), then
continues when the results come back. **The hosted agent has to support
this**: accept tools a client declares and return their calls rather than
run them.

| Tool | Does | Approval |
| --- | --- | --- |
| `read_file` | Reads a text file (a line range for big ones) | Inside the project: none |
| `list_files` | Lists files matching a glob | Inside the project: none |
| `search` | Regex search across files (respects .gitignore) | Inside the project: none |
| `write_file` | Creates or replaces a file | Always asks |
| `edit_file` | Replaces exact text in a file (must match once) | Always asks |
| `run_command` | Runs a shell command in the project folder | Always asks |

- The project is the git root of the folder hex-chat started in (or that
  folder). Any path outside it asks, reads included.
- Approval happens in the terminal: the action and its details (the
  command, or a diff for edits), then `[y]es / [n]o / [a]lways for this
  kind of action this session`. A no goes back to the agent as a refusal,
  with the developer's reason if they type one. Inside hex the session
  shows as needing you while it waits (OSC 7501).
- Results are capped (head and tail kept, with a note of what was cut)
  and secrets are redacted (hex-git's redaction) before they leave the
  machine. Commands run in a process group of their own and time out
  after 10 minutes.

## Stopping the agent

Esc stops it at any point, as in Claude Code (Ctrl-C too, and on Windows
only Ctrl-C for now): mid-reply, at an approval, or while a command runs
(the command's whole process group is stopped). The turn ends there:
calls not yet run are answered "cancelled" (the API needs an answer for
each), a note says the developer stopped it, and the prompt comes back.
While the agent works, hex-chat reads keys one at a time to catch Esc;
arrow and function keys, which also start with Esc, don't stop it, and
other typing is dropped rather than sent later unseen.

## In hex

- A tool adapter (`hex-chat`): hex picks the conversation id up front
  (`--session <id>`), so a session comes back after a restart in the same
  conversation, like Claude Code. Conversations are saved as JSONL in hex's
  state folder.
- State through OSC 7501: working while it streams or runs a tool, needs
  you at an approval, idle at the prompt.
- Settings → Custom tools gets "hex chat" as a choice next to Claude Code,
  Codex and the terminal.

## Later

- The Responses API, for endpoints that keep the conversation themselves.
- Approvals through hex's cards when running inside hex.
- Server-supplied approval hints (the hosted agent marking a call as safe
  or as needing review), on top of the client's own rules, never instead.
