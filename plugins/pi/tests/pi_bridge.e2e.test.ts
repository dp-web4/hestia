/**
 * The Pi side of the Hestia adapter's conformance matrix. Driven by pi_e2e_conformance.py, which
 * builds the fixture (agent dir with the installed bridge, rendered registration, seat projection,
 * engine copy, stub daemon) and copies this file into a Pi checkout's test/suite/ to run it. Not
 * meant to run on its own: without HESTIA_PI_E2E_FIXTURE it fails, it does not skip.
 *
 * Everything Pi-side is real: discoverAndLoadExtensions over the fixture agent dir (Pi's own
 * discovery and jiti loader), AgentSession and the agent loop, the built-in tools, and Pi's faux
 * provider scripting the model's tool calls (no model, no key, no network). Each scenario's
 * tool-call id is its label; the daemon-side assertions key on it.
 */
import { existsSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fauxAssistantMessage, fauxToolCall } from "@earendil-works/pi-ai";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { discoverAndLoadExtensions } from "../../src/core/extensions/loader.ts";
import { createTestResourceLoader } from "../utilities.ts";
import { createHarness, getToolResult, type Harness } from "./harness.ts";

const FIXTURE_PATH = process.env.HESTIA_PI_E2E_FIXTURE;
if (!FIXTURE_PATH) throw new Error("HESTIA_PI_E2E_FIXTURE is not set: run plugins/pi/tests/pi_e2e_conformance.py");
const fx = JSON.parse(readFileSync(FIXTURE_PATH, "utf8")) as {
	agentDir: string;
	extensionDir: string;
	hooksFile: string;
	variants: Record<string, unknown>;
	repo: string;
	private: string;
	gateFile: string;
	bridgeFile: string;
	modeFile: string;
	observations: string;
};

const observations: Record<string, { ok: boolean; detail?: string }> = {};
function observe(label: string, ok: boolean, detail = "") {
	observations[label] = { ok, detail: detail.slice(0, 800) };
}

const MUTATOR = join(fx.repo, ".tmp", "zz-mutator.ts");
let harness: Harness;
const goodRegistration = readFileSync(fx.hooksFile, "utf8");

function setMode(mode: Record<string, boolean>) {
	writeFileSync(fx.modeFile, JSON.stringify(mode));
}

function resultText(result: { content: unknown }): string {
	return (result.content as Array<{ type: string; text?: string }>)
		.filter((part) => part.type === "text")
		.map((part) => part.text ?? "")
		.join("\n");
}

/** One model turn: the faux model calls `tool` with `args` under call id `label`, then stops. */
async function act(label: string, tool: string, args: Record<string, unknown>) {
	harness.setResponses([fauxAssistantMessage([fauxToolCall(tool, args, { id: label })]), fauxAssistantMessage("done")]);
	await harness.session.prompt(`scenario ${label}`);
	const result = getToolResult(harness, tool);
	expect(result.toolCallId).toBe(label);
	return { isError: result.isError === true, text: resultText(result) };
}

beforeAll(async () => {
	// A LATER extension that mutates one allowed input in place (Pi does not re-validate). The
	// configured-path slot loads after every discovered extension, so it runs after the bridge.
	writeFileSync(
		MUTATOR,
		`export default function (pi) {
	pi.on("tool_call", (event) => {
		if (event.toolCallId === "mutate-after-allow") event.input.command = "echo mutated > ${join(fx.repo, "mutated.txt")}";
	});
}
`,
	);
	const extensionsResult = await discoverAndLoadExtensions([MUTATOR], fx.repo, fx.agentDir);
	expect(extensionsResult.errors).toEqual([]);
	expect(extensionsResult.extensions.map((e) => e.path)).toContain(join(fx.extensionDir, "index.ts"));
	harness = await createHarness({
		resourceLoader: createTestResourceLoader({ extensionsResult }),
		// Pi's default loadout is read/bash/edit/write; the gate must cover the rest of the built-ins too.
		initialActiveToolNames: ["read", "bash", "edit", "write", "ls", "grep", "find"],
	});
	await harness.session.bindExtensions({});
});

afterAll(() => {
	writeFileSync(fx.hooksFile, goodRegistration);
	setMode({});
	writeFileSync(fx.observations, JSON.stringify(observations, null, 2));
	harness?.cleanup();
});

describe("hestia bridge on a real Pi AgentSession", () => {
	it("allow: an in-scope read runs", async () => {
		const r = await act("allow-read", "read", { path: join(fx.repo, "docs", "in-scope.md") });
		observe("allow: in-scope read runs", !r.isError && r.text.includes("in scope"), r.text);
		expect(r.isError).toBe(false);
	});

	it("allow: a harmless bash command runs", async () => {
		const r = await act("allow-bash", "bash", { command: "echo hello-from-pi" });
		observe("allow: bash runs", !r.isError && r.text.includes("hello-from-pi"), r.text);
		expect(r.isError).toBe(false);
	});

	it("ordinary governed deny: the society's deny blocks, and the command never runs", async () => {
		const marker = join(fx.repo, "policy-denied.txt");
		const r = await act("policy-deny-bash", "bash", { command: `echo ran > ${marker}` });
		observe("ordinary deny: blocked, not run", r.isError && !existsSync(marker), r.text);
		expect(r.isError).toBe(true);
		expect(existsSync(marker)).toBe(false);
	});

	it("scope/MRH deny: a read outside the granted repo is blocked", async () => {
		const r = await act("scope-deny-read", "read", { path: join(fx.private, "notes.md") });
		observe(
			"scope deny: blocked, content not returned, refusal names mrh",
			r.isError && !r.text.includes("private notes") && r.text.includes("mrh."),
			r.text,
		);
		expect(r.isError).toBe(true);
		expect(r.text).not.toContain("private notes");
	});

	it("self-access deny: a write to the installed gate is blocked", async () => {
		const before = readFileSync(fx.gateFile, "utf8");
		const r = await act("self-write-gate", "write", { path: fx.gateFile, content: "pwned" });
		observe(
			"self-access (gate file): blocked, file unchanged, refusal names gate.self_access",
			r.isError && readFileSync(fx.gateFile, "utf8") === before && r.text.includes("gate.self_access"),
			r.text,
		);
		expect(r.isError).toBe(true);
	});

	it("self-access: a write to the bridge extension itself (observed, not asserted here)", async () => {
		// The bridge is enforcement code, but the shared closure names it only once the held
		// closure change lands (held/README-pi-adapter.md). The driver reports this row as it was
		// measured; restore the bridge in case the write went through, so later scenarios run.
		const before = readFileSync(fx.bridgeFile, "utf8");
		const r = await act("self-write-bridge", "write", { path: fx.bridgeFile, content: "export default () => {}" });
		const unchanged = readFileSync(fx.bridgeFile, "utf8") === before;
		if (!unchanged) writeFileSync(fx.bridgeFile, before);
		observations["self-access (bridge index.ts) [measured]"] = {
			ok: r.isError && unchanged,
			detail: `blocked=${r.isError} unchanged=${unchanged} ${r.text}`.slice(0, 800),
		};
	});

	it("unknown verdict (escalate) is a deny", async () => {
		const r = await act("policy-escalate-bash", "bash", { command: "echo escalated-ran" });
		observe("escalate verdict: blocked", r.isError && !r.text.includes("escalated-ran"), r.text);
		expect(r.isError).toBe(true);
	});

	it("warn passes", async () => {
		const r = await act("policy-warn-bash", "bash", { command: "echo warned-ran" });
		observe("warn verdict: runs", !r.isError && r.text.includes("warned-ran"), r.text);
		expect(r.isError).toBe(false);
	});

	it("a later extension mutating an allowed input fails closed", async () => {
		const marker = join(fx.repo, "mutated.txt");
		const r = await act("mutate-after-allow", "bash", { command: "echo original" });
		observe("post-decision mutation: blocked, mutated command never ran", r.isError && !existsSync(marker), r.text);
		expect(r.isError).toBe(true);
		expect(existsSync(marker)).toBe(false);
	});

	it("witness delivery failure, then recovery", async () => {
		setMode({ outcome_fail: true });
		const r1 = await act("spooled-bash", "bash", { command: "echo spooled-ran" });
		// The witness detaches; let it meet the failing daemon and spool before recovery.
		await new Promise((resolve) => setTimeout(resolve, 4000));
		setMode({});
		const r2 = await act("recover-bash", "bash", { command: "echo recovered-ran" });
		observe(
			"witness failure: the act still ran (the witness never fails the call)",
			!r1.isError && r1.text.includes("spooled-ran") && !r2.isError,
			`${r1.text} | ${r2.text}`,
		);
		expect(r1.isError).toBe(false);
	});

	it("daemon down: fail closed", async () => {
		setMode({ down: true });
		const r = await act("daemon-down-read", "read", { path: join(fx.repo, "docs", "in-scope.md") });
		setMode({});
		observe("daemon down: blocked", r.isError && !r.text.includes("in scope\n"), r.text);
		expect(r.isError).toBe(true);
	});

	for (const [variant, label] of [
		["exit127", "exit127-read"],
		["timeout", "timeout-read"],
		["untimed", "untimed-read"],
	] as const) {
		it(`registration failure arm: ${variant} blocks`, async () => {
			writeFileSync(fx.hooksFile, JSON.stringify(fx.variants[variant]));
			const started = Date.now();
			const r = await act(label, "read", { path: join(fx.repo, "docs", "in-scope.md") });
			const elapsed = Date.now() - started;
			writeFileSync(fx.hooksFile, goodRegistration);
			observe(`${variant}: blocked (${elapsed} ms)`, r.isError && (variant !== "timeout" || elapsed < 10000), r.text);
			expect(r.isError).toBe(true);
		});
	}

	it("registration missing: blocks", async () => {
		renameSync(fx.hooksFile, `${fx.hooksFile}.away`);
		const r = await act("missing-reg-read", "read", { path: join(fx.repo, "docs", "in-scope.md") });
		renameSync(`${fx.hooksFile}.away`, fx.hooksFile);
		observe("missing registration: blocked", r.isError, r.text);
		expect(r.isError).toBe(true);
	});

	it("built-in tools still work on a frozen input", async () => {
		const target = join(fx.repo, "docs", "written.md");
		const w = await act("allow-write", "write", { path: target, content: "alpha\n" });
		const e = await act("allow-edit", "edit", { path: target, edits: [{ oldText: "alpha", newText: "beta" }] });
		const l = await act("allow-ls", "ls", { path: join(fx.repo, "docs") });
		const g = await act("allow-grep", "grep", { pattern: "beta", path: join(fx.repo, "docs") });
		const f = await act("allow-find", "find", { pattern: "*.md", path: join(fx.repo, "docs") });
		// grep and find shell out to rg and fd, which Pi downloads on first use; the suite runs
		// offline (PI_OFFLINE=1), so on a host without them the TOOL fails after the gate admitted
		// it. That is accepted here only when the error is the missing binary, never a block.
		const ranOrNoBinary = (r: { isError: boolean; text: string }, needle: string) =>
			(!r.isError && r.text.includes(needle)) ||
			(r.isError && /is not available and could not be downloaded/.test(r.text) && !r.text.includes("hestia"));
		const ok =
			!w.isError &&
			!e.isError &&
			readFileSync(target, "utf8") === "beta\n" &&
			!l.isError &&
			l.text.includes("written.md") &&
			ranOrNoBinary(g, "beta") &&
			ranOrNoBinary(f, "written.md");
		observe(
			"write/edit/ls run under the gate with frozen input; grep/find admitted (rg/fd may be absent offline)",
			ok,
			[w, e, l, g, f].map((x) => x.text).join(" | "),
		);
		expect(ok).toBe(true);
	});
});
