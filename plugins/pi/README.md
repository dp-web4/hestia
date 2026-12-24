# Hestia adapter for the Pi coding agent (`pi`) — adapter in progress

Pi ([earendil-works/pi](https://github.com/earendil-works/pi), fork `dp-web4/pi`) is a provider-agnostic terminal coding agent. This adapter governs Pi's tool calls on the shared core: a Pi extension that is Pi's missing hook engine (`hooks/index.ts`), the certified shim (`hooks/pre_tool_use.py`), the shared outcome witness (`hooks/witness.py`) and a registration template (`hooks/hooks.json`). Every decision is `hestia_single_gate.decide()`; the shim translates and the extension transports.

> **Status: adapter in progress, not merged-ready.** The four files under `hooks/` are governance-marker paths (`plugins/*/hooks`), so they are **held**, not committed: `held/README-pi-adapter.md` carries them with the shared-closure, ledger and suite changes as one patch for the operator to apply. Until it is applied, `tests/gate_contract_test.py` and the shim-certification rows fail in CI by design (absence is a failure, not a skip). One matrix row stays open even with the patch: see "Coverage" below.

> **Fidelity: source-verified at Pi `a187d38`, exercised under Pi's own test harness and the built CLI, against a stub daemon.** Not yet run against a real Hestia daemon, and not yet run by a live Pi seat.

## The harness, from its source

| | Pi |
|---|---|
| executable | `pi` (npm `@earendil-works/pi-coding-agent`) |
| hook engine | **none.** Interception is an in-process extension handler, `pi.on("tool_call", h)` (`core/extensions/types.ts`, `ToolCallEventResult { block?, reason?, terminate? }`) |
| extension load | `<agent dir>/extensions/*.ts` or `*/index.ts` (agent dir `~/.pi/agent`, or `PI_CODING_AGENT_DIR` / `--agent-dir`); project `.pi/extensions/` after project trust; `settings.json` `extensions` and `packages` lists; `-e <path>` |
| gate event | `tool_call`, after argument validation, before execution; `event.input` is the object the tool runs with and is mutable |
| witness event | `tool_result` (`content`, `details`, `isError`); a blocked call gets no `tool_result` |
| a handler throws | the call is **blocked** (`agent-loop.ts` `prepareToolCall` turns the error into the tool's error result) |
| timeout | none; Pi waits on a `tool_call` handler indefinitely |
| nested calls | a tool calling tools (`ctx.executeTool`, codemode scripts) runs each through the same `tool_call` hooks with `parentToolCallId`; ids are `<parent>/<n>` |
| built-in tools | `bash {command}`, `read {path}`, `write {path, content}`, `edit {path, edits[{oldText,newText}]}`, `ls {path?}`, `find {pattern, path?}`, `grep {pattern, path?, glob?}`; MCP tools are `mcp__<server>__<tool>` |

The agent-atlas descriptor (`talk-to/pi`) records `fails_open: unknown`. From the source it is fail-closed at the extension boundary (a throwing handler blocks); the atlas should be corrected after review.

## How the adapter maps it

**The bridge is the hook engine Pi lacks, and decides nothing.** `hooks/index.ts` reads `hooks.json` beside it, in the nested `hooks.<Event>[].hooks[].command` layout every other JSON harness uses, so the common gate's `harness_bound`, `deploy/register-members.py` and the agent inventory read it unchanged. On `tool_call` it runs each PreToolUse command with the event on stdin and lets the call run **only** on exit 0 with one stdout JSON object whose `decision` is `allow`. A non-zero exit (the template's emergency exit 2 included), a kill at the registered timeout, unparseable stdout, a spawn failure, a missing or unreadable registration, an entry without a timeout, or no applicable entry at all: each blocks. There is no `|| printf` backstop as on antigravity, because none is needed. On `tool_result` it runs the PostToolUse commands and ignores what they say.

**Allowed input is frozen.** A later extension's `tool_call` handler can mutate `event.input` after the gate allowed it, and Pi does not re-validate. The bridge deep-freezes an allowed input, so that mutation throws, and Pi blocks a call whose handler throws: what runs is what was judged, or nothing runs.

**The invoker declares its clock.** The bridge passes `HESTIA_HOOK_TIMEOUT_S` (the registered timeout it enforces) to the hook, the common gate's contract for a non-harness invoker; the gate takes the smaller of that and the registration it reads.

**Translation (`to_event`).**

| Pi | lineage |
|---|---|
| `bash` `command` (+ event `cwd`) | `Bash` `command` |
| `read` / `write` / `edit` `path` | `Read` / `Write` / `Edit` `file_path` |
| `edit` `edits[{oldText,newText}]` | `edits[{old_string,new_string}]`, and top-level `old_string`/`new_string` for a single edit |
| `ls` `path` (omitted: the session cwd) | `LS` `path` |
| `find` `pattern`, `path` (omitted: the cwd) | `Glob` `pattern` joined to `path`, `path` |
| `grep` `pattern`, `path` (omitted: the cwd), `glob` | `Grep` `pattern` (a regex, never reach), `path`, `glob` |
| a `file://` path | the local path Pi's `normalizePath` makes of it; a URL with a host is refused |
| `mcp__<server>__<tool>`, extension tools | their own name, unchanged |

The event's `cwd` is Pi's `ctx.cwd`, where every built-in resolves a relative path and runs bash. `tool_use_id` is `pi:<session>:<toolCallId>`, because a provider's call id alone is not unique across sessions; the witness core keys the gate's action and the outcome on it.

**The witness.** `hooks/witness.py` is the shared witness shim, byte-identical to codex's except its identity lines. The bridge renders the outcome as `PostToolUse` or `PostToolUseFailure` with `tool_response.is_error`, which `hestia_witness_core` already reads; no shared change.

## Install (manual today)

1. Apply the held patch (`held/README-pi-adapter.md`).
2. Copy `plugins/pi/hooks/index.ts` to `~/.pi/agent/extensions/hestia/index.ts`. This also creates the registration directory, which is what lets `deploy/register-members.py` see Pi as present.
3. Run `deploy/install-members.sh` (installs `pre_tool_use.py` and `witness.py` into `~/.pi/agent/extensions/hestia/hooks/` and renders `hooks.json`), and give the seat its vault projection (`tools/seed_seat_config.py --add-missing --apply`).
4. Start `pi`; every tool call now goes through the gate. `pi -e <path>` and `--agent-dir` work as usual; the shim's registration path follows `PI_CODING_AGENT_DIR`.

`install-members.sh` installs only files a registration command names, so it does not install the bridge itself (step 2). That is an open deploy question, not a design choice.

## Coverage (docs/PRD_GOVERNANCE_EVIDENCE_COVERAGE.md section 8)

Run `python3 plugins/pi/tests/pi_e2e_conformance.py --pi-checkout <pi checkout with npm ci done> [--node-bin <dir>]`. It drives Pi's real extension discovery and loader, AgentSession, agent loop and built-in tools with Pi's faux provider (no model, no key), plus the built `pi` CLI in print mode when `dist/cli.js` exists, against a stub daemon that records what the gate and witness send. `tests/gate_contract_test.py` is the hermetic half CI runs.

| row | result |
|---|---|
| allow | pass (read, bash, write, edit, ls; grep/find admitted, their binaries may be absent offline) |
| ordinary governed deny | pass (society deny: blocked, command never ran, `rule_id` `society.safety`) |
| scope / MRH deny | pass (`mrh.path`; ls/find/grep/relative-path forms in the contract test) |
| self-access deny | pass (`gate.self_access`) for the installed gate, the bridge `index.ts`, its `hooks.json`, a new global or project-local Pi extension and Pi's settings, with the closure change applied (contract test A1 and e2e `self-write-bridge`, re-run on revision 2). **Limitation:** the floor names Pi's default layout (`.pi/agent/extensions`, `.pi/extensions`, `.pi/agent/settings.json`, `.pi/settings.json`). An agent dir relocated with `--agent-dir` / `PI_CODING_AGENT_DIR` to a path without `.pi/agent` is not covered: install Hestia's Pi seat only into the default agent dir |
| witness-delivery failure / recovery | pass (outcome refused while the daemon fails, spooled, delivered warm by the next drain) |
| rule attribution | pass (`rule_id` in its own field on every decision row) |
| authority / adjudicator | pass (`adjudicator: plugin-gate:pi`, `plugin_id: pi`) |
| receipt and reconciliation | pass for outcomes (warm join to the gate's action); decisions refused while the daemon is down are kept in `telemetry/gate-decisions-pi.jsonl` but nothing replays them (fleet-wide, not Pi-specific) |
| canary visibility | **limitation**: Hestia has no end-to-end governance canary to drive (section 6 unimplemented fleet-wide) |
| GATE_PROFILE section 6 | pass: unknown verdict (`escalate`) denies, daemon down denies, broken interpreter (exit 127) blocks, hook timeout blocks in ~1 s, missing registration blocks, entry without timeout blocks |

## Limitations that are Pi's, not the adapter's

- **Governance needs the extension loaded.** `pi --no-extensions` (`-ne`) disables discovery, and a Pi embedded through its SDK without the extension runs ungoverned. The agent inventory reads `hooks.json`; it cannot see whether the bridge was loaded.
- **Extensions run in Pi's process with full permissions.** A project-trusted `.pi/extensions/*.ts` or a settings `extensions`/`packages` entry is code that runs without a `tool_call`. The held closure change governs writes to those places; it cannot govern code already there.
- **User shell (`!`, `!!`) is not a tool call.** Pi's `user_bash` event is the user's own act and is not gated (as on other harnesses).
- **An earlier extension's mutation is judged; a later one's fails closed.** Extension load order decides which.
- **`powershell`** (Windows) keeps its own name; the law's shell grammar is POSIX, so it is judged as an unknown tool, not as shell.
- **Lineage.** Pi is provider-agnostic: the model behind a session can be any vendor, so no static lineage is declared for NOT-SAME grading (`core/src/arbiter.rs` returns none for `pi`). An open question for review.
