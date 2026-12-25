# Shim ledger: why each function is in a shim and not in the common gate

Ruling (dp, GATE_ARCHITECTURE section 2): a line may live in a shim only if it is demonstrably unique to the peculiarities of that harness. The burden of proof is on the shim. This ledger is that proof, one row per top-level function or class in each seat's gate module, read by `tools/shim_ledger_check.py` in CI.

A row's class is one of the five things section 2 lets a shim own, the wiring that reaches the gate, or admitted debt:

| class | meaning |
|---|---|
| event-shape | how this harness spells its event; translation only, assigns no meaning |
| refusal-channel | how this harness is told no: exit code, stdout payload, the fail-open default of its hook engine |
| registration | where this harness records its hooks and how that file is read |
| identity | the plugin id and role this seat acts under, passed to the gate |
| launch | platform launch and restart verbs |
| wiring | the installed-only loader, endpoint discovery, and thin one-call delegation to the engine |
| LAW-DEBT | no section-2 justification: either law that still decides in the shim, or shared mechanism that is not harness-unique. Names the issue that owns its move. |

`src` is a hash of the function's source. Change the function and its row is stale until the justification is re-read and re-affirmed in the same change; `tools/shim_ledger_check.py --refresh` rewrites the hash, never the words. The check judges nothing about a justification. A reviewer does. dp, 2026-09-02: every heuristic can be gamed by a competent reasoner; governing reasoners needs reason in the loop.

**One-gate stage C (2026-10-04): every seat is the certified template.** Each seat's gate module is `plugins/_template/shim_template.py` — five byte-identical bootstrap/main functions, three per-seat adapters, and two dicts of data (`PROFILE`: who this seat is; `HARNESS`: where its harness records the hook and what its timeout means). Every law-bearing step — closure, egress, snapshot, `core.evaluate`, society safety, the record, C11, the launch-role bound, the rollout — is `hestia_single_gate.decide()`. The LAW-DEBT rows the pre-template shims carried (#844, #741, #370) are discharged, not moved: their code is deleted and the common gate is the one implementation. `plugins/_shared/shim_structure_test.py` checks that the function set is exactly the template's, the five common functions are byte-identical to it, and PROFILE/HARNESS are data; this ledger carries the reasons.

Module-level data sits outside the function grain. For every seat it is: the certification scalars (equal to the template's), `MEMBER_ID`, `_START` (the monotonic instant the harness spawned the process, the anchor of the deadline), `PROFILE` and `HARNESS` (literals and one-argument reads of the projected environment, nothing else), and `_ROLE_PERMITTED`/`_PROJECTION_ERROR` (the projection loader's recorded outcome, judged by the gate). No seat carries a timeout constant, a rollout knob, a marker table or a fallback.

## claude-code

`plugins/claude-code/hooks/pre_tool_use.py`

| function | class | src | justification |
|---|---|---|---|
| `_load_projection` | wiring | cca6c6ca | Exports the vault-rendered projection `$HESTIA_HOME/seats/<member>.env` into the environment before the gate is located; byte-identical to the template. It decides nothing about a tool call: it drops a launcher-supplied rollout (the projection alone may set it, C5), keeps `HESTIA_ROLE_PERMITTED` aside unjudged for the gate's launch-role verdict (#1084), and records any miswire for `main` to refuse. It cannot live in shared authority because it is what makes shared authority findable. |
| `_authority_dir` | wiring | 92b53007 | The installed engine directory: the projection's explicit HESTIA_SHARED_DIR, else $HESTIA_HOME/shared, never a checkout (#742, C1). Byte-identical to the template. |
| `_load_gate` | wiring | 2226ad10 | The installed-only loader for the common gate: canonical sys.path precedence, every `hestia_*` module cached from outside the selected authority evicted before the gate loads (#747: a cached module beats sys.path, so the gate's sibling imports would bind it), the loaded file verified to be the required one, initialisation failure converted to ImportError, and the gate API version checked (C1). Byte-identical to the template; the one law-adjacent text that cannot be loaded from shared authority because it reaches it. |
| `_emergency_block` | refusal-channel | 29e2591c | The refusal when the common gate itself is unavailable (no projection, no engine, an unreadable event, a broken shim): exit 2 with text on stderr, which blocks on all four harnesses, plus a local availability row because the recorder is the thing that is gone (C7b). Byte-identical to the template. |
| `to_event` | event-shape | f723c94c | Claude Code speaks the lineage vocabulary the law is written in, so translation is the identity: tool name, input object, cwd, session id and tool_use_id, with the raw event riding along for the correlation key. A non-PreToolUse event is not a tool event; a non-object tool_input is refused, never guessed. |
| `emit` | refusal-channel | a56e1cc2 | Claude Code's blocking protocol: exit 2 blocks with the gate's rendered text on stderr; exit 0 allows, a warn or an approved-write notice shown on stderr. The words are the gate's one renderer (`render`, C6); only the channel is this harness's. |
| `read_harness_event` | event-shape | 92202719 | One JSON object on stdin, as Claude Code delivers it. An empty or non-object event is no event, which the template refuses (no verdict, no act). |
| `main` | wiring | 111a36c5 | The template's spine, byte-identical: refuse an unconfigured seat, read the event, load the gate, translate, ask `harness_bound` for the deadline the harness's REAL registration allows, `decide`, render. It sequences no governance and chooses no posture. |

## codex

`plugins/codex/hooks/pre_tool_use.py`

| function | class | src | justification |
|---|---|---|---|
| `_load_projection` | wiring | cca6c6ca | Byte-identical to the template (see the claude-code row): exports the seat's projection, drops a launcher rollout, keeps the launch-role bound aside for the gate, records a miswire for `main`. Before stage C codex read no projection at all and guessed `~/.hestia` (#944). |
| `_authority_dir` | wiring | 92b53007 | Byte-identical to the template: the projection's HESTIA_SHARED_DIR or $HESTIA_HOME/shared, never a checkout (#742, C1). |
| `_load_gate` | wiring | 2226ad10 | Byte-identical to the template: the installed-only loader for the common gate with stale-sibling eviction (#747) and file and API-version verification (C1). |
| `_emergency_block` | refusal-channel | 29e2591c | Byte-identical to the template: exit 2 with stderr text when the gate is unavailable, which Codex treats as a block (its engine fails OPEN on every other failure), plus a local availability row (C7b). |
| `to_event` | event-shape | f723c94c | Codex is Claude-Code lineage and its tool names are ones the gate already understands (`bash` with a string or argv list, `apply_patch` with its targets in the diff body, `mcp__*`), so translation is the identity; the raw event rides along for the correlation key. A non-PreToolUse event is not a tool event. |
| `emit` | refusal-channel | a56e1cc2 | Codex's blocking protocol: exit 2 with the rendered text on stderr blocks; exit 0 allows, a warn or notice on stderr. The words are the gate's renderer (C6). |
| `read_harness_event` | event-shape | 92202719 | One JSON object on stdin. An empty event is refused (the pre-template gate read empty stdin as `{}` and allowed it as "not our event"). |
| `main` | wiring | 111a36c5 | Byte-identical to the template: the translate, bound, decide, render spine; no governance of its own. |

## kimi

`plugins/kimi/hooks/pre_tool_use.py`

| function | class | src | justification |
|---|---|---|---|
| `_load_projection` | wiring | cca6c6ca | Byte-identical to the template (see the claude-code row). Before stage C kimi had no installed-only loader at all and no projection (C1's named failure). |
| `_authority_dir` | wiring | 92b53007 | Byte-identical to the template: the projection's HESTIA_SHARED_DIR or $HESTIA_HOME/shared; the working-tree fallback kimi carried (#801) is gone. |
| `_load_gate` | wiring | 2226ad10 | Byte-identical to the template: the installed-only loader for the common gate with stale-sibling eviction (#747) and file and API-version verification (C1). |
| `_emergency_block` | refusal-channel | 29e2591c | Byte-identical to the template: exit 2 with stderr text when the gate is unavailable; Kimi's engine fails OPEN on every other exit, timeout or crash, so this is the only safe refusal. |
| `to_event` | event-shape | f723c94c | Kimi is Claude-Code lineage: its `path`-keyed inputs are in the law's reach table and its `tool_call_id` is read from the raw event by the gate's correlation key, so translation is the identity. A non-PreToolUse event is not a tool event. |
| `emit` | refusal-channel | a56e1cc2 | Kimi's blocking protocol: exit 2 with the rendered text on stderr blocks; exit 0 allows, a warn or notice on stderr. The words are the gate's renderer (C6). |
| `read_harness_event` | event-shape | 92202719 | One JSON object on stdin. An empty event is refused (the pre-template gate allowed it). |
| `main` | wiring | 111a36c5 | Byte-identical to the template: the translate, bound, decide, render spine; no governance of its own. |

## gemini

`plugins/gemini/hooks/before_tool.py`

| function | class | src | justification |
|---|---|---|---|
| `_load_projection` | wiring | cca6c6ca | Byte-identical to the template (see the claude-code row). Before stage C gemini read no projection and spawned claude-code's gate as its governor, which asked the daemon AS claude-code (stage B finding 1). |
| `_authority_dir` | wiring | 92b53007 | Byte-identical to the template: the projection's HESTIA_SHARED_DIR or $HESTIA_HOME/shared; the repo-relative `../../lib` insert is gone. |
| `_load_gate` | wiring | 2226ad10 | Byte-identical to the template: the installed-only loader for the common gate with stale-sibling eviction (#747) and file and API-version verification (C1). |
| `_emergency_block` | refusal-channel | 29e2591c | Byte-identical to the template: exit 2 with stderr text, which gemini-cli's runner denies on any emitted text (its fail-open surfaces are only a timeout or a spawn error), plus a local availability row (C7b). |
| `to_event` | event-shape | a709fe74 | Gemini's own vocabulary becomes the lineage vocabulary the law is written in (run_shell_command, read_file, replace, absolute_path, mcp_<server>_<tool> via mcp_context); `include` globs and URLs inside a web_fetch prompt or an HTTP MCP server's url are lifted to the keys the law reads, and the MCP transport context rides as `_hestia_mcp_context` for the gate's egress and command scope. Pure translation: the tables were the old gate's LINEAGE_TOOL/LINEAGE_ARG. |
| `emit` | refusal-channel | ad7b1d76 | Gemini's TWO DENY CHANNELS, chosen by cause: a decided policy deny is exit 0 with a stdout JSON decision written in a full-write loop (a held boundary raises no operator "hook failed" banner); a deny the gate could not decide (an anomaly) is exit 2 with stderr text, where corrupted output still denies. The words are the gate's renderer (C6). |
| `read_harness_event` | event-shape | 1c5f5e1c | Rebinds sys.stdout to stderr first (fd 1 is gemini's verdict channel, and a stray byte there could shadow a deny into an allow), then reads one JSON object from stdin. |
| `main` | wiring | 111a36c5 | Byte-identical to the template: the translate, bound, decide, render spine; no governance of its own. |

## antigravity

`plugins/antigravity/hooks/pre_tool_use.py`

| function | class | src | justification |
|---|---|---|---|
| `_load_projection` | wiring | cca6c6ca | Byte-identical to the template (see the claude-code row): exports the seat's projection, drops a launcher rollout, keeps the launch-role bound aside for the gate, records a miswire for `main`. |
| `_authority_dir` | wiring | 92b53007 | Byte-identical to the template: the projection's HESTIA_SHARED_DIR or $HESTIA_HOME/shared, never a checkout (#742, C1). |
| `_load_gate` | wiring | 2226ad10 | Byte-identical to the template: the installed-only loader for the common gate with stale-sibling eviction (#747) and file and API-version verification (C1). |
| `_emergency_block` | refusal-channel | 29e2591c | Byte-identical to the template: exit 2 with stderr text plus a local availability row (C7b). On antigravity a non-zero exit is logged and IGNORED (documented: "failing open"), so this refusal does not block by itself; the registration carries the block, the gate line ending `\|\| printf <deny JSON>` (plugins/antigravity/hooks/hooks.json), which turns every non-zero exit of this process, a missing interpreter included, into a stdout deny. Kept byte-identical rather than forked: the channel difference belongs to the registration, which is this harness's, not to the template's spine. |
| `to_event` | event-shape | 3c01275c | Antigravity's vocabulary (camelCase `toolCall: {name, args}` with PascalCase argument keys) becomes the lineage vocabulary the law is written in. Two sets of names: the CLI's, MEASURED from its own PreToolUse stdin (2026-12-01: read_file, write_file and edit_file keyed `Path`; 2026-12-06: lazy MCP wrappers `call_mcp_tool {ServerName, ToolName, Arguments}`, `list_resources {ServerName}`, `read_resource {ServerName, Uri}`), and the IDE's, documented: run_command/CommandLine, view_file/AbsolutePath, write_to_file and replace_file_content/TargetFile, list_dir, find_by_name, grep_search, read_url_content/Url, search_web. The lazy MCP wrappers validate identifiers strictly (no `__`, whitespace, or leading/trailing punctuation) and translate injectively into lineage `mcp__<ServerName>__<ToolName>` (3 segments) and the disjoint resource namespace `mcp__<ServerName>__resource__(list|read)` (4 segments) with unwrapped `Arguments` so `ServerName`/`ToolName` do not trip the unknown PascalCase `name`-suffix guard, cannot collide across endpoints or reserved wrapper operations, and reach the shared law's `mcp__` rules; for `read_resource`, canonical local `file://` URIs (empty/`localhost` authority, no params/query/fragment, no encoded separators or NUL) are lifted to `file_path`, while ambiguous/nonlocal/non-canonical `file:` URIs and malformed wrapper fields are refused. The shim shipped with the documented names only, so every CLI file act reached the law with no path and was allowed unjudged; a PascalCase key in neither table is therefore refused, never passed through, when its name reads as a path or as the other end of a move (`Destination`, `NewName`, `To`) or its value is an absolute or home path (the #1770 review: `move_file {Path, Destination: <gate>}` translated with the gate file unread); `Target` is translated as an edit's old text under an edit only. Not every untranslated key: agy's non-file tools (browser_click {Selector}) carry keys the shim has no reason to know. The directory is run_command's per-call `Cwd`, else the event's `cwd` (the CLI states it there), else the workspace root when there is exactly ONE; a shell line is rendered as the `cd <dir> && <line>` it executes, so that directory is judged as reach. Nothing is guessed (#1754, Nova and HUB: a guessed first root judged a relative write from a directory nobody chose): with zero or several roots and no per-call or event directory, a relative file path or shell line reports `cwd_unresolved` as a translation fact (#1756). The common gate owns the `gate.event_context_unresolved` refusal, remedy and decision record; the adapter chooses no rule or verdict. Which shell words are relative is the engine's to parse, so the directory is required, never guessed. `conversationId` is the session id. An event with no toolCall object is refused, never guessed. Translation only: two tables, injective MCP wrapper unwrapping, a spelling, and refusing what cannot be translated. |
| `emit` | refusal-channel | 787b48ea | Antigravity's protocol: EVERY verdict, allow included, is exit 0 with one stdout JSON object carrying the required `decision` (`allow` hands on to the next hook or the default policy, `deny` hard-blocks), written as the only bytes on fd 1 in a full-write loop; the rendered text rides as `reason` and on stderr. There is no second channel to choose: a non-zero exit carries no verdict on this harness. The words are the gate's renderer (C6). |
| `read_harness_event` | event-shape | 1c5f5e1c | Rebinds sys.stdout to stderr first (fd 1 is antigravity's only verdict channel, and a stray byte there would corrupt the decision object), then reads one JSON object from stdin. Identical to gemini's. |
| `main` | wiring | 111a36c5 | Byte-identical to the template: the translate, bound, decide, render spine; no governance of its own. |

## pi

`plugins/pi/hooks/pre_tool_use.py`

Pi has no command-hook engine; `plugins/pi/hooks/index.ts` (a Pi extension, not a Python module, so outside this ledger's grain and the meter's) reads the registration and runs this file on Pi's `tool_call`. It lets a call run only on exit 0 with one stdout `{"decision": "allow"}`; everything else blocks. Its own lines are justified in its header, each against a GATE_ARCHITECTURE section 2 peculiarity (registration, event shape, refusal channel, reachability timing).

| function | class | src | justification |
|---|---|---|---|
| `_load_projection` | wiring | cca6c6ca | Byte-identical to the template (see the claude-code row): exports the seat's projection, drops a launcher rollout, keeps the launch-role bound aside for the gate, records a miswire for `main`. |
| `_authority_dir` | wiring | 92b53007 | Byte-identical to the template: the projection's HESTIA_SHARED_DIR or $HESTIA_HOME/shared, never a checkout (#742, C1). |
| `_load_gate` | wiring | 2226ad10 | Byte-identical to the template: the installed-only loader for the common gate with stale-sibling eviction (#747) and file and API-version verification (C1). |
| `_emergency_block` | refusal-channel | 29e2591c | Byte-identical to the template: exit 2 with stderr text plus a local availability row (C7b). The Pi bridge blocks on any non-zero exit, so this blocks on Pi with no registration backstop. |
| `to_event` | event-shape | 0b5f3e76 | Pi's vocabulary (core/tools/*.ts at a187d38: bash, read, write, edit, ls, find, grep) becomes the lineage vocabulary the law is written in: read/write/edit `path` is `file_path`; edit's `edits[{oldText,newText}]` is respelled `old_string`/`new_string` (and lifted to the top level for a single edit); an omitted ls/find/grep `path` is written out as Pi's own default, the session cwd; find's `pattern`, which Pi walks from `path`, is joined to it; a `file://` path is the local path Pi's normalizePath makes of it (a URL Node could not place locally is refused, never guessed). The event's cwd is Pi's ctx.cwd; an event with none that needs one is reported to the gate as unresolved (#1756). MCP and extension tools keep their names. Pure translation: one table and Pi's own path spelling. |
| `emit` | refusal-channel | 2e8d59ae | The bridge's protocol: EVERY verdict, allow included, is exit 0 with one stdout JSON object carrying `decision`, written as the only bytes on fd 1 in a full-write loop; the rendered text rides as `reason` and on stderr. The bridge treats anything else on fd 1 as a block. The words are the gate's renderer (C6). |
| `read_harness_event` | event-shape | 1c5f5e1c | Rebinds sys.stdout to stderr first (fd 1 is the verdict channel the bridge parses, and a stray byte there would corrupt the decision object), then reads one JSON object from stdin. Identical to antigravity's and gemini's. |
| `main` | wiring | 111a36c5 | Byte-identical to the template: the translate, bound, decide, render spine; no governance of its own. |
