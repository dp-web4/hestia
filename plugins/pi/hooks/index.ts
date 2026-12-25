/**
 * Hestia bridge for the Pi coding agent (earendil-works/pi): the registration reader and hook runner.
 *
 * WHY THIS FILE EXISTS. Every other governed harness ships a command-hook engine: it reads a hook
 * registration, runs the registered command with the tool call on stdin, and reads a verdict back.
 * Pi has none. Its only interception point is an in-process extension handler, `pi.on("tool_call")`,
 * which may return `{ block: true, reason }` (packages/coding-agent/src/core/extensions/types.ts,
 * ToolCallEventResult). This extension IS that missing engine and nothing more: it reads the
 * registration `hooks.json` beside it (the nested `hooks.<Event>[].hooks[].command` layout the
 * common gate's `harness_bound`, deploy/register-members.py and the agent inventory already read),
 * runs the PreToolUse commands on `tool_call` and the PostToolUse commands on `tool_result`.
 *
 * IT DECIDES NOTHING. The verdict is the certified shim's (hooks/pre_tool_use.py), which asks the
 * common gate. Every line below is one of the harness peculiarities GATE_ARCHITECTURE.md §2 allows:
 *   - REGISTRATION: where Pi's hook commands are recorded (this file's own directory) and how the
 *     file is read.
 *   - EVENT SHAPE: Pi's `tool_call` / `tool_result` event, rendered as one JSON object on the
 *     command's stdin, in Pi's own vocabulary (translation into the law's is the shim's `to_event`).
 *   - REFUSAL CHANNEL: Pi is told no by returning `{ block: true, reason }`.
 *   - REACHABILITY TIMING: the registered `timeout` (seconds) is this harness's clock; Pi itself
 *     never times a handler out, so the kill timer here is the only one.
 *
 * FAIL-CLOSED BY CONSTRUCTION (GATE_PROFILE.md §3 rules 1-5, which a client of a fail-open engine
 * must meet; here the engine is ours, so it is built to them). The call runs ONLY when every
 * applicable PreToolUse command exits 0 with one stdout JSON object whose `decision` is "allow".
 * Every other path blocks: a non-zero exit (the template's emergency exit 2 included), a kill at
 * the timeout, unparseable or extra stdout, a spawn failure, a missing or unreadable registration,
 * an entry with no timeout, or no applicable PreToolUse entry at all. Pi adds its own floor: a
 * tool_call handler that throws blocks the call (agent-loop.ts `prepareToolCall`).
 *
 * PI PECULIARITY, MUTABLE INPUT: `event.input` is the object the tool executes with, and a LATER
 * extension's tool_call handler may mutate it after this one returned (extensions.md "Handler
 * Composition"; Pi does not re-validate). An allowed input is therefore deep-frozen, so a later
 * in-place mutation throws, and Pi blocks a call whose handler throws: the act that runs is the
 * act that was judged, or nothing runs. An EARLIER handler's mutation is already in what is judged.
 *
 * The witness (PostToolUse) never affects the call: its outcome is ignored and its failure is
 * swallowed. The witness shim itself spools what it cannot deliver.
 */
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

/** The registration, beside this file: `<agent dir>/extensions/hestia/hooks.json`. */
const HOOKS_FILE = join(dirname(fileURLToPath(import.meta.url)), "hooks.json");
/** A verdict is one small JSON object; anything bigger is not one. Caps memory, not meaning. */
const MAX_CAPTURE = 1 << 20;
/** The tool output handed to the witness: enough to read success, never the whole transcript. */
const MAX_RESULT_TEXT = 4000;

interface HookEntry {
	command: string;
	timeoutSeconds: number | undefined;
}

interface RunOutcome {
	code: number | null;
	signal: NodeJS.Signals | null;
	stdout: string;
	stderr: string;
	timedOut: boolean;
	spawnError?: string;
}

/** The registered hooks on `event` that apply to `toolName`, or the reason none can be read. */
function registeredHooks(event: string, toolName: string): { hooks: HookEntry[] } | { problem: string } {
	if (!existsSync(HOOKS_FILE)) return { problem: `no hook registration at ${HOOKS_FILE}` };
	let doc: unknown;
	try {
		doc = JSON.parse(readFileSync(HOOKS_FILE, "utf8"));
	} catch (error) {
		return { problem: `the hook registration ${HOOKS_FILE} is unreadable (${String(error)})` };
	}
	const groups = (doc as { hooks?: Record<string, unknown> } | null)?.hooks?.[event];
	if (groups === undefined) return { hooks: [] };
	if (!Array.isArray(groups)) return { problem: `hooks.${event} in ${HOOKS_FILE} is not a list` };
	const out: HookEntry[] = [];
	for (const group of groups) {
		const matcher = (group as { matcher?: unknown })?.matcher;
		if (matcher !== undefined && matcher !== "" && matcher !== "*") {
			if (typeof matcher !== "string") return { problem: `a hooks.${event} matcher is not a string` };
			let re: RegExp;
			try {
				re = new RegExp(`^(?:${matcher})$`);
			} catch {
				return { problem: `the hooks.${event} matcher ${JSON.stringify(matcher)} is not a valid pattern` };
			}
			if (!re.test(toolName)) continue;
		}
		const hooks = (group as { hooks?: unknown })?.hooks;
		if (!Array.isArray(hooks)) return { problem: `a hooks.${event} group carries no hooks list` };
		for (const hook of hooks) {
			const command = (hook as { command?: unknown })?.command;
			if (typeof command !== "string" || !command.trim()) {
				return { problem: `a hooks.${event} entry carries no command` };
			}
			const timeout = (hook as { timeout?: unknown })?.timeout;
			out.push({
				command,
				timeoutSeconds: typeof timeout === "number" && Number.isFinite(timeout) && timeout > 0 ? timeout : undefined,
			});
		}
	}
	return { hooks: out };
}

/** Run one registered command with `payload` on stdin; kill its process group at the timeout. */
function runHook(hook: HookEntry, payload: string, cwd: string, timeoutSeconds: number): Promise<RunOutcome> {
	return new Promise((resolve) => {
		let stdout = "";
		let stderr = "";
		let timedOut = false;
		let settled = false;
		const finish = (outcome: RunOutcome) => {
			if (settled) return;
			settled = true;
			clearTimeout(timer);
			resolve(outcome);
		};
		let child: ReturnType<typeof spawn>;
		try {
			child = spawn("/bin/sh", ["-c", hook.command], {
				cwd: existsSync(cwd) ? cwd : undefined,
				// The invoker declares the clock it enforces (the common gate's HESTIA_HOOK_TIMEOUT_S
				// contract for a non-harness invoker); the gate takes the smaller of it and the
				// registration it reads, so this can only shorten the bound.
				env: { ...process.env, HESTIA_HOOK_TIMEOUT_S: String(timeoutSeconds) },
				stdio: ["pipe", "pipe", "pipe"],
				detached: true,
			});
		} catch (error) {
			resolve({ code: null, signal: null, stdout: "", stderr: "", timedOut: false, spawnError: String(error) });
			return;
		}
		const timer = setTimeout(() => {
			timedOut = true;
			try {
				if (child.pid !== undefined) process.kill(-child.pid, "SIGKILL");
			} catch {
				child.kill("SIGKILL");
			}
			// Settle HERE, not on `close`: a descendant that left the group (setsid) and still holds
			// stdout keeps `close` from ever firing, and waiting on it would hang the call forever.
			// Drop our ends of the pipes and stop the child holding the event loop.
			child.stdout?.destroy();
			child.stderr?.destroy();
			child.unref();
			finish({ code: null, signal: "SIGKILL", stdout, stderr, timedOut: true });
		}, timeoutSeconds * 1000);
		child.stdout?.on("data", (chunk: Buffer) => {
			if (stdout.length < MAX_CAPTURE) stdout += chunk.toString("utf8");
		});
		child.stderr?.on("data", (chunk: Buffer) => {
			if (stderr.length < MAX_CAPTURE) stderr += chunk.toString("utf8");
		});
		child.on("error", (error) =>
			finish({ code: null, signal: null, stdout, stderr, timedOut, spawnError: String(error) }),
		);
		child.on("close", (code, signal) => finish({ code, signal, stdout, stderr, timedOut }));
		child.stdin?.on("error", () => {});
		child.stdin?.end(payload);
	});
}

/** `{decision, reason}` when stdout is exactly one JSON object, else undefined. */
function verdictOf(stdout: string): { decision?: unknown; reason?: unknown } | undefined {
	try {
		const parsed = JSON.parse(stdout);
		return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : undefined;
	} catch {
		return undefined;
	}
}

/** What happened to a hook that did not allow, in transport terms; the gate's own words win. */
function whyBlocked(outcome: RunOutcome, timeoutSeconds: number): string {
	const verdict = verdictOf(outcome.stdout.trim());
	if (typeof verdict?.reason === "string" && verdict.reason.trim()) return verdict.reason.trim();
	const stderr = outcome.stderr.trim();
	if (stderr && !outcome.timedOut) return stderr.slice(0, 4000);
	if (outcome.spawnError) return `hestia bridge: the PreToolUse hook could not be started (${outcome.spawnError})`;
	if (outcome.timedOut) return `hestia bridge: the PreToolUse hook did not answer within its registered ${timeoutSeconds}s and was killed`;
	return `hestia bridge: the PreToolUse hook exited ${outcome.code ?? outcome.signal} without an allow verdict`;
}

function deepFreeze(value: unknown): void {
	if (value === null || typeof value !== "object" || Object.isFrozen(value)) return;
	Object.freeze(value);
	for (const key of Object.keys(value)) deepFreeze((value as Record<string, unknown>)[key]);
}

/**
 * The join key's session half when Pi reports none. Provider tool-call ids are not unique across
 * sessions, so a shared constant would let the witness join one session's outcome to another
 * session's decision; one random id per process keeps every key this process emits its own.
 */
const NO_SESSION_ID = `no-session-${randomUUID()}`;

function sessionIdOf(ctx: ExtensionContext): string {
	try {
		return ctx.sessionManager.getSessionId() || NO_SESSION_ID;
	} catch {
		return NO_SESSION_ID;
	}
}

function resultText(content: unknown): string {
	if (!Array.isArray(content)) return "";
	const text = content
		.filter((part): part is { type: "text"; text: string } => part?.type === "text" && typeof part.text === "string")
		.map((part) => part.text)
		.join("\n");
	return text.length > MAX_RESULT_TEXT ? `${text.slice(0, MAX_RESULT_TEXT)}...` : text;
}

export default function hestiaBridge(pi: ExtensionAPI) {
	pi.on("tool_call", async (event, ctx) => {
		const found = registeredHooks("PreToolUse", event.toolName);
		if ("problem" in found) {
			return { block: true, reason: `hestia bridge: ${found.problem}; the call is blocked (fail closed)` };
		}
		if (found.hooks.length === 0) {
			return {
				block: true,
				reason: `hestia bridge: no PreToolUse hook is registered in ${HOOKS_FILE} for ${event.toolName}; the call is blocked (fail closed)`,
			};
		}
		const sessionId = sessionIdOf(ctx);
		const payload = JSON.stringify({
			hook_event_name: "PreToolUse",
			session_id: sessionId,
			cwd: ctx.cwd,
			tool_name: event.toolName,
			tool_input: event.input,
			tool_call_id: event.toolCallId,
			...(event.parentToolCallId ? { parent_tool_call_id: event.parentToolCallId } : {}),
			tool_use_id: `pi:${sessionId}:${event.toolCallId}`,
		});
		const warnings: string[] = [];
		for (const hook of found.hooks) {
			if (hook.timeoutSeconds === undefined) {
				return {
					block: true,
					reason: `hestia bridge: a PreToolUse entry in ${HOOKS_FILE} declares no timeout, and Pi has none to fall back on; the call is blocked (fail closed)`,
				};
			}
			const outcome = await runHook(hook, payload, ctx.cwd, hook.timeoutSeconds);
			const verdict = outcome.code === 0 && !outcome.timedOut ? verdictOf(outcome.stdout.trim()) : undefined;
			if (verdict?.decision !== "allow") {
				return { block: true, reason: whyBlocked(outcome, hook.timeoutSeconds) };
			}
			if (typeof verdict.reason === "string" && verdict.reason.trim()) warnings.push(verdict.reason.trim());
		}
		deepFreeze(event.input);
		if (warnings.length > 0 && ctx.hasUI) ctx.ui.notify(warnings.join("\n"), "warning");
		return undefined;
	});

	pi.on("tool_result", async (event, ctx) => {
		try {
			const found = registeredHooks("PostToolUse", event.toolName);
			if ("problem" in found || found.hooks.length === 0) return undefined;
			const sessionId = sessionIdOf(ctx);
			const text = resultText(event.content);
			const payload = JSON.stringify({
				hook_event_name: event.isError ? "PostToolUseFailure" : "PostToolUse",
				session_id: sessionId,
				cwd: ctx.cwd,
				tool_name: event.toolName,
				tool_input: event.input,
				tool_call_id: event.toolCallId,
				...(event.parentToolCallId ? { parent_tool_call_id: event.parentToolCallId } : {}),
				tool_use_id: `pi:${sessionId}:${event.toolCallId}`,
				tool_response: { is_error: event.isError === true, content: text },
				...(event.isError ? { error: text || "tool error" } : {}),
			});
			for (const hook of found.hooks) {
				await runHook(hook, payload, ctx.cwd, hook.timeoutSeconds ?? 10);
			}
		} catch {
			// The witness never fails the tool call.
		}
		return undefined;
	});
}
