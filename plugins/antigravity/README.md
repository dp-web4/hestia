# Hestia adapter for Google Antigravity CLI (`agy`)

Antigravity is Google's agentic IDE and CLI and the successor to Gemini CLI, which Google has deprecated (#1746). This adapter governs the CLI on the shared core: one certified shim (`hooks/pre_tool_use.py`), the shared outcome witness (`hooks/witness.py`), and a registration template (`hooks/hooks.json`). Every decision is `hestia_single_gate.decide()`; the shim only translates.

> **Fidelity: documented, not yet live-verified.** Antigravity is closed source. Everything below is read from Google's documentation ([hooks](https://antigravity.google/docs/hooks), [build-plugins](https://antigravity.google/docs/build-plugins), [plugins](https://antigravity.google/docs/plugins), read 2026-11-28). The contract test (`tests/gate_contract_test.py`) pins what the adapter does with that contract. It cannot show that the documented contract is what `agy` actually sends; the first live run (#1746 ask 4) has to. Until then, treat the event field names and the timeout behaviour as claims.

## The harness, as documented

| | Antigravity | Gemini CLI (for contrast) |
|---|---|---|
| executable | `agy` | `gemini` |
| hook file | `~/.gemini/config/hooks.json` (global), `<workspace>/.agents/hooks.json` (project), `<plugin>/hooks.json` | `~/.gemini/settings.json`, `.gemini/settings.json` |
| file shape | top level keyed by an arbitrary **group** name: `{"<group>": {"PreToolUse": [{"matcher", "hooks": [...]}]}}` | `{"hooks": {"BeforeTool": [...]}}` |
| gate event | `PreToolUse` | `BeforeTool` |
| witness event | `PostToolUse` | `AfterTool` |
| event payload | camelCase `toolCall: {name, args}`, `conversationId`, `workspacePaths`, `stepIdx`; **no** event name, session id or cwd; argument keys PascalCase | `tool_name`, `tool_input`, `session_id`, `cwd` |
| verdict | one stdout JSON object at exit 0, `decision` **required** | exit 2 + stderr, or exit 0 + stdout JSON |
| non-zero exit | "logged as a hook execution error and ignored (failing open)" | exit 2 denies; exit 1 allows |
| timeout | seconds, default 30; behaviour on expiry undocumented | milliseconds, default 60000; fails open |

The agent-atlas descriptor (`talk-to/antigravity`, 2026-07-28) records `fails_open: false`, from a third-party report (manaflow-ai/cmux#5358) that a killed hook denied. Google's build-plugins page says a failing hook is ignored. The adapter assumes the documented, dangerous direction: it treats a failure as fail-open and closes that gap itself (below). The live run should settle which is true and correct the atlas.

## How the adapter maps it

**One registration shape, no new reader.** hestia's group in `hooks.json` is named `hooks`. The installed file is then `{"hooks": {"PreToolUse": [...], "PostToolUse": [...]}}`, which is exactly the nested `hooks.<Event>[].hooks[].command` layout of every other JSON harness. `deploy/register-members.py`, the common gate's timeout reader (`harness_bound`) and the agent inventory read it unchanged. The operator's other groups in the same file are never touched.

**Every verdict on stdout.** `emit` writes one JSON object, `{"decision": "allow"|"deny", "reason": ...}`, as the only bytes on fd 1, and returns 0. `allow` hands the call on to the next hook or antigravity's own policy (it does not auto-approve).

**The emergency path is closed by the registration.** The certified template refuses with exit 2 and stderr text when the gate itself cannot run (no projection, no engine, an unreadable event, a crash). That blocks on every other harness; on antigravity it would fail open. The template's spine stays byte-identical. Instead, the registered gate line ends:

```
... python3 <dest>/pre_tool_use.py || printf '%s' '{"decision":"deny","reason":"hestia: deny [gate.unavailable] - ..."}'
```

Any non-zero exit, including a missing interpreter, prints a deny instead. The gate writes nothing to stdout on those paths, so the deny is the only object there. `tests/gate_contract_test.py` part C runs that exact line through `sh` with the gate unable to start.

**Translation (`to_event`).**

| antigravity | lineage |
|---|---|
| `run_command` `CommandLine` (+ `Cwd`) | `Shell` `command` = `cd <Cwd> && <CommandLine>` |
| `view_file` `AbsolutePath` | `Read` `file_path` |
| `write_to_file` `TargetFile`, `CodeContent` | `Write` `file_path`, `content` |
| `replace_file_content` / `multi_replace_file_content` `TargetFile` | `Edit` `file_path` (`TargetContent`/`ReplacementContent` → `old_string`/`new_string`) |
| `list_dir` `DirectoryPath` | `Read` `path` |
| `find_by_name` `SearchDirectory`, `Pattern` | `Glob` `path`, `pattern` |
| `grep_search` `SearchPath`, `Query` | `Grep` `path`, `pattern` |
| `read_url_content` `Url` | `WebFetch` `url` |
| `search_web` `query` | `WebSearch` `query` |
| `call_mcp_tool` `ServerName`, `ToolName`, `Arguments` | `mcp__<ServerName>__<ToolName>` with unwrapped `Arguments` (strict identifier validation; no `__` or whitespace) |
| `list_resources` `ServerName` | `mcp__<ServerName>__resource__list` (disjoint from `call_mcp_tool` 3-segment names) |
| `read_resource` `ServerName`, `Uri` | `mcp__<ServerName>__resource__read` (`uri`/`url`; canonical local `file://` URIs lifted to `file_path`, nonlocal/encoded-separator/non-canonical `file:` forms refused) |
| anything else | its own name, unchanged |

`run_command` takes a `Cwd` the model chooses per call. Passed as the event's cwd alone, a relative path in the command line was judged from nowhere: `cat notes.md` with `Cwd` set to an out-of-scope repo was **allowed** in the first run of the contract test. The shim now renders the call as the `cd <Cwd> && <line>` it executes, so the law reads the directory as reach. An explicit per-call `Cwd`, else the CLI event's `cwd`, else exactly one `workspacePaths` root supplies the directory; `conversationId` supplies the session id. With no per-call or event directory and zero or several roots, a relative file target or `run_command` carries an unresolved-directory fact to the common gate. The gate refuses with `gate.event_context_unresolved`, explains how to supply the missing context, and records a normal decision. The ordinary stdout JSON channel carries that refusal at exit 0; it is not reported as a gate stall or replaced by the registration's unavailable-gate backstop (#1756). Absolute file targets still need no directory. A failed witness remains an uncommitted decision record, not a claim that witnessing succeeded.

**The witness.** `hooks/witness.py` is the shared witness shim, byte-identical to gemini's except its identity lines. The shared core (`hestia_witness_core._harness_view`) reads antigravity's shape. The gate's authorized action and the outcome are keyed on (conversation, tool name, canonical args), computed identically from the raw Pre and Post events. An outcome whose `error` is non-empty is a failure. The witness line ends `; printf '%s' '{}'`, antigravity's documented PostToolUse reply.

## Install

`deploy/install-members.sh` installs `hooks/pre_tool_use.py` and `hooks/witness.py` to `~/.gemini/hestia-plugins/antigravity/hooks`, and `deploy/register-members.py` registers them in `~/.gemini/config/hooks.json`, only when `~/.gemini/config` exists. The seat also needs its vault projection, like every member (`tools/seed_seat_config.py --add-missing --apply`). Then run `/hooks` inside `agy` to see the group loaded.

## Owed

1. **The live run (#1746 ask 4).** In a scratch workspace with `.agents/hooks.json`, record one denied tool call and one witnessed allow on cbp. Capture the raw stdin of one PreToolUse and one PostToolUse event, check every field name above against it, and record what `agy` does on a timeout.
2. **MCP tool naming:** lazy-loaded MCP tools in `agy` CLI dispatch through `call_mcp_tool {ServerName, ToolName, Arguments}`, `list_resources {ServerName}`, and `read_resource {ServerName, Uri}` (measured 2026-12-06); `to_event` validates identifiers strictly (forbidding `__`, whitespace, and leading/trailing punctuation) and translates these injectively to `mcp__<ServerName>__<ToolName>`, `mcp__<ServerName>__resource__list`, and `mcp__<ServerName>__resource__read` so the shared law's `mcp__` rules inspect them without policy-identity collisions. Eager/direct plugin-namespaced MCP tool spelling (`<plugin>_<server>`) remains undocumented until observed live.
3. **Plugin-bundle install** (`~/.gemini/config/plugins/hestia/` with its own `hooks.json`) would avoid sharing the operator's global file. It is not used yet because the plugin `hooks.json` format is documented only by example.
