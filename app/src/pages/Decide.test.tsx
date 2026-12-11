import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { PendingEscalation, PendingRemedyRequest, PendingScopeRequest } from "../lib/types";

const getDashboard = vi.fn();
const operatorStatus = vi.fn();
const decideGateEscalation = vi.fn();
const ruleScopeRequest = vi.fn();

vi.mock("../lib/tauri", () => ({
  getDashboard: () => getDashboard(),
  operatorStatus: () => operatorStatus(),
  decideGateEscalation: (id: string, approve: boolean, reason: string | null) =>
    decideGateEscalation(id, approve, reason),
  ruleScopeRequest: (id: string, granted: boolean, reason: string | null, opts: unknown) =>
    ruleScopeRequest(id, granted, reason, opts),
}));

const { Decide } = await import("./Decide");

function escalation(over: Partial<PendingEscalation> = {}): PendingEscalation {
  return {
    id: "0a285e01",
    claimed_by: "claude-code",
    role: "seat",
    tool_name: "Bash",
    marker: "deploy/install-members.sh",
    stated_reason: "refresh the member gates",
    stated_detail: "the installed copy is three commits behind",
    opened_at: 1_700_000_000,
    expires_at: 1_700_004_200,
    secs_remaining: 4200,
    bar: "single_approver",
    factors: [],
    operator_alone_suffices: true,
    still_needs: null,
    request_id: null,
    ...over,
  };
}

function scopeRequest(over: Partial<PendingScopeRequest> = {}): PendingScopeRequest {
  return {
    request_id: "req-7",
    claimed_by: "hub-being",
    role: "role:constellation:member",
    path: "/home/dp/ai-workspace/_build/hub_raising_session.sh",
    reason: "I want to read how my own raising session is launched, to understand why it has been blocked since July.",
    requested_at: 1_700_000_000,
    expires_at: 1_700_086_400,
    secs_remaining: 86_400,
    ...over,
  };
}

function gateScopeRequest(over: Partial<PendingScopeRequest> = {}): PendingScopeRequest {
  return scopeRequest({
    request_id: "scope-gate-1",
    claimed_by: "kimi-code",
    path: "/home/dp/.local/state/hestia-mesh/logs/watch.log",
    reason: "opened by the gate on a refused Bash (mrh.command); act: tail -n 50 …",
    origin: "gate_deny",
    rule: "mrh.command",
    tool: "Bash",
    act: "tail -n 50 /home/dp/.local/state/hestia-mesh/logs/watch.log",
    reissues: 2,
    subtree: false,
    once_available: true,
    ...over,
  });
}

function remedy(over: Partial<PendingRemedyRequest> = {}): PendingRemedyRequest {
  return {
    key: "cargo/scratch",
    resource_id: "cargo",
    floor_id: "scratch",
    measures: "free disk at /mnt/c (permille)",
    min: 50,
    max: null,
    reading: 41,
    remedy: "free disk on C:",
    mode: "observe",
    opened_at: 1_700_000_000,
    last_seen_at: 1_700_000_600,
    acts_met: 3,
    last_member: "claude-code",
    opened_entry: null,
    ...over,
  };
}

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

describe("Decide", () => {
  it("offers NO decide control when no operator is signed in", async () => {
    // Not "disabled": absent. A greyed button still says the act is yours to
    // perform; without the key nothing here can be signed at all.
    getDashboard.mockResolvedValue({ pending_escalations: [escalation()] });
    operatorStatus.mockResolvedValue({ signed_in: false, lct_id: null });

    render(<Decide />);
    await screen.findByText(/refresh the member gates/);

    expect(screen.queryByRole("button", { name: /approve/i })).toBeNull();
    expect(screen.queryByRole("button", { name: /deny/i })).toBeNull();
    expect(screen.queryByRole("textbox")).toBeNull();
  });

  it("offers approve and deny once an operator is signed in", async () => {
    getDashboard.mockResolvedValue({ pending_escalations: [escalation()] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:web4:mb32:abc" });

    render(<Decide />);
    expect(await screen.findByRole("button", { name: /approve/i })).toBeTruthy();
    expect(screen.getByRole("button", { name: /deny/i })).toBeTruthy();
  });

  it("says an approval is necessary-not-sufficient when the bar needs more", async () => {
    // Approving a sovereign_plus_peer escalation and watching nothing happen is
    // the strongest possible teacher that the button is decorative. It is not,
    // and the operator must be able to tell the two cases apart before clicking.
    getDashboard.mockResolvedValue({
      pending_escalations: [
        escalation({ bar: "sovereign_plus_peer", operator_alone_suffices: false, still_needs: ["peer"] }),
      ],
    });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });

    render(<Decide />);
    expect(await screen.findByText(/NECESSARY, NOT SUFFICIENT/)).toBeTruthy();
    expect(screen.getByText(/still needs peer/)).toBeTruthy();
  });

  it("reports a failed look as a failure, never as an empty queue", async () => {
    // "Nothing is waiting on you" and "I could not ask" are different facts, and
    // rendering the second as the first is the inversion this surface prevents.
    getDashboard.mockRejectedValue(new Error("daemon unreachable"));
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });

    render(<Decide />);
    await waitFor(() => expect(screen.getByText(/could not read the queue/)).toBeTruthy());
    expect(screen.queryByText(/Nothing is waiting on you/)).toBeNull();
  });

  it("treats a decision another view already made as an outcome, not an error", async () => {
    // One engine, several views: the daemon's dashboard and the CLI act on the
    // same queue. Losing that race means the question was already answered —
    // rendering it in the error banner would teach the operator that the app
    // failed when in fact the engine worked.
    getDashboard.mockResolvedValue({ pending_escalations: [escalation()] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    decideGateEscalation.mockResolvedValue({
      outcome: "already_decided",
      detail: "Already approved or denied. Decisions are single-shot.",
    });

    render(<Decide />);
    (await screen.findByRole("button", { name: /deny/i })).click();

    await waitFor(() => expect(screen.getByText(/already decided elsewhere/i)).toBeTruthy());
    expect(screen.queryByText(/error-banner/)).toBeNull();
    expect(document.querySelector(".error-banner")).toBeNull();
  });

  it("re-reads the queue from the engine after any decision", async () => {
    // The local view must not become the authority on what is still pending.
    getDashboard.mockResolvedValue({ pending_escalations: [escalation()] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    decideGateEscalation.mockResolvedValue({ outcome: "decided", result: {} });

    render(<Decide />);
    (await screen.findByRole("button", { name: /deny/i })).click();

    await waitFor(() => expect(getDashboard.mock.calls.length).toBeGreaterThan(1));
  });

  it("says out loud that other views act on the same queue", async () => {
    getDashboard.mockResolvedValue({ pending_escalations: [] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });

    render(<Decide />);
    expect(await screen.findByText(/One engine, several views/)).toBeTruthy();
  });

  it("shows session attribution without claiming the harness was independently observed", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [escalation({ asker_basis: "session" })],
    });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });

    render(<Decide />);
    expect(
      await screen.findByText(/session-attributed; harness identity not independently observed/),
    ).toBeTruthy();
    expect(screen.queryByText(/claimed, not proved/)).toBeNull();
  });

  it("marks an asserted escalation as unverified", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [escalation({ asker_basis: "asserted" })],
    });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });

    render(<Decide />);
    expect(
      await screen.findByText(/UNVERIFIED: caller-asserted; no live session attribution/),
    ).toBeTruthy();
    expect(screen.queryByText(/claimed, not proved/)).toBeNull();
  });
});

describe("Decide — scope requests (Sprint 2)", () => {
  it("shows the asker's reason whole, the one path, and missing attribution as unverified", async () => {
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [scopeRequest()] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });

    render(<Decide />);
    expect(await screen.findByText(/blocked since July/)).toBeTruthy();
    expect(screen.getAllByText(/hub_raising_session\.sh/).length).toBeGreaterThan(0);
    expect(screen.getByText(/UNVERIFIED: no asker attribution recorded/)).toBeTruthy();
  });

  it("shows a member-filed scope request's session attribution, not a missing-attribution alarm", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [],
      pending_scope_requests: [scopeRequest({ origin: "member_request", asker_basis: "session" })],
    });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });

    render(<Decide />);
    expect(
      await screen.findByText(/session-attributed; harness identity not independently observed/),
    ).toBeTruthy();
    expect(screen.queryByText(/UNVERIFIED/)).toBeNull();
  });

  it("marks an asserted member-filed scope request as unverified", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [],
      pending_scope_requests: [scopeRequest({ origin: "member_request", asker_basis: "asserted" })],
    });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });

    render(<Decide />);
    expect(
      await screen.findByText(/UNVERIFIED: caller-asserted; no live session attribution/),
    ).toBeTruthy();
  });

  it("shows a gate scope request's asserted basis", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [],
      pending_scope_requests: [gateScopeRequest({ asker_basis: "asserted" })],
    });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });

    render(<Decide />);
    expect(
      await screen.findByText(/UNVERIFIED: caller-asserted; no live session attribution/),
    ).toBeTruthy();
  });

  it("offers NO grant or refuse control when signed out", async () => {
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [scopeRequest()] });
    operatorStatus.mockResolvedValue({ signed_in: false, lct_id: null });

    render(<Decide />);
    await screen.findByText(/blocked since July/);
    expect(screen.queryByRole("button", { name: /grant/i })).toBeNull();
    expect(screen.queryByRole("button", { name: /refuse/i })).toBeNull();
  });

  it("sends a refusal with no reason — refusing must never carry more friction than granting", async () => {
    // The daemon's own rule. A UI that demanded words to refuse would invert it.
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [scopeRequest()] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    ruleScopeRequest.mockResolvedValue({ outcome: "decided", result: {} });

    render(<Decide />);
    (await screen.findByRole("button", { name: /refuse/i })).click();
    await waitFor(() => expect(ruleScopeRequest).toHaveBeenCalled());
    const [id, granted, reason] = ruleScopeRequest.mock.calls[0];
    expect([id, granted, reason]).toEqual(["req-7", false, null]);
  });

  it("never sends a standing refusal, even with standing chosen", async () => {
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [scopeRequest()] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    ruleScopeRequest.mockResolvedValue({ outcome: "decided", result: {} });

    render(<Decide />);
    const dur = (await screen.findByRole("combobox", { name: /duration/i })) as HTMLSelectElement;
    fireEvent.change(dur, { target: { value: "standing" } });
    screen.getByRole("button", { name: /refuse/i }).click();
    await waitFor(() => expect(ruleScopeRequest).toHaveBeenCalled());
    expect(ruleScopeRequest.mock.calls[0][3]).toMatchObject({ standing: false });
    expect(ruleScopeRequest.mock.calls[0][3]).not.toHaveProperty("grantPath");
  });

  // spec decide-scope-request obligations (2026-10-05): a scope refusal is an escalation
  it("shows a gate-opened request's refused act as the act, never as the member's reason", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [],
      pending_scope_requests: [gateScopeRequest()],
    });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });

    render(<Decide />);
    expect(await screen.findByText(/refused act/)).toBeTruthy();
    expect(document.querySelector("[data-scope-act]")?.textContent).toContain("tail -n 50");
    expect(screen.getByText(/the member stated no reason/)).toBeTruthy();
    expect(screen.getByText(/re-issued 2×/)).toBeTruthy();
    expect(screen.queryByText(/their reason/)).toBeNull();
  });

  it("offers 'this act once' only for a gate-opened request, and sends it bare", async () => {
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [scopeRequest()] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    render(<Decide />);
    const dur = (await screen.findByRole("combobox", { name: /duration/i })) as HTMLSelectElement;
    expect([...dur.options].map((o) => o.value)).toEqual(["session", "standing"]);
    cleanup();

    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [gateScopeRequest()] });
    ruleScopeRequest.mockResolvedValue({ outcome: "decided", result: {} });
    render(<Decide />);
    const dur2 = (await screen.findByRole("combobox", { name: /duration/i })) as HTMLSelectElement;
    expect([...dur2.options].map((o) => o.value)).toEqual(["once", "session", "standing"]);
    fireEvent.change(dur2, { target: { value: "once" } });
    expect((screen.getByRole("combobox", { name: /reach/i }) as HTMLSelectElement).disabled).toBe(true);
    screen.getByRole("button", { name: /grant/i }).click();
    await waitFor(() => expect(ruleScopeRequest).toHaveBeenCalled());
    expect(ruleScopeRequest.mock.calls[0][3]).toEqual({ once: true, askedPath: gateScopeRequest().path });
  });

  it("renders exactly 'Approve once' and 'Refuse' for an act the gate could not enumerate (#1287)", async () => {
    // dp hit a plain grant on scope-1981a1b1f6e5 and learnt the rule from the decide error.
    // The card now offers exactly what the daemon says the endpoint accepts.
    const path = "hestia:unpriceable:unenumerated#0123456789abcdef";
    const req = gateScopeRequest({ request_id: "scope-unenum-1", path, once_only: true,
                                   enumerable: false, allowed_decisions: ["once", "refuse"],
                                   act: 'for f in a b; do cat "$f"; done' });
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [req] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    ruleScopeRequest.mockResolvedValue({ outcome: "decided", result: {} });
    render(<Decide />);
    const approve = await screen.findByRole("button", { name: "Approve once" });
    const buttons = screen.getAllByRole("button").map((b) => b.textContent);
    expect(buttons).toEqual(["Approve once", "Refuse"]);
    // no duration and no reach: there is nothing to choose
    expect(screen.queryByRole("combobox", { name: /duration/i })).toBeNull();
    expect(screen.queryByRole("combobox", { name: /reach/i })).toBeNull();
    // the one line saying why, and the sentinel is not presented as a filesystem path
    expect(
      screen.getByText("what this act reaches is decided by an expansion, so only this exact act can be approved"),
    ).toBeTruthy();
    expect(screen.getByText(/no path: the gate cannot enumerate/)).toBeTruthy();
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "one run" } });
    approve.click();
    await waitFor(() => expect(ruleScopeRequest).toHaveBeenCalled());
    expect(ruleScopeRequest.mock.calls[0][1]).toBe(true);
    expect(ruleScopeRequest.mock.calls[0][3]).toEqual({ once: true, askedPath: path });
  });

  it("follows allowed_decisions over the older flags (#1287)", async () => {
    // allowed_decisions is the decide endpoint's own set; a stale once_only must not widen it.
    const req = gateScopeRequest({ request_id: "scope-ad-1", once_only: false,
                                   allowed_decisions: ["once", "refuse"] });
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [req] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    render(<Decide />);
    await screen.findByRole("button", { name: "Approve once" });
    expect(screen.queryByRole("button", { name: /^grant$/i })).toBeNull();
    expect(screen.queryByRole("combobox", { name: /duration/i })).toBeNull();
  });

  it("keeps duration, reach, Grant and Refuse for a request that names a path (#1287)", async () => {
    const req = gateScopeRequest({ enumerable: true,
                                   allowed_decisions: ["once", "session", "standing", "refuse"] });
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [req] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    render(<Decide />);
    const dur = (await screen.findByRole("combobox", { name: /duration/i })) as HTMLSelectElement;
    expect([...dur.options].map((o) => o.value)).toEqual(["once", "session", "standing"]);
    expect(screen.getByRole("combobox", { name: /reach/i })).toBeTruthy();
    expect(screen.getAllByRole("button").map((b) => b.textContent)).toEqual(["Grant", "Refuse"]);
    expect(screen.queryByText(/decided by an expansion/)).toBeNull();
  });

  it("grants standing at a directory above the asked path, recursively", async () => {
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [gateScopeRequest()] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    ruleScopeRequest.mockResolvedValue({ outcome: "decided", result: {} });
    render(<Decide />);
    fireEvent.change(await screen.findByRole("combobox", { name: /duration/i }), {
      target: { value: "standing" },
    });
    const reach = screen.getByRole("combobox", { name: /reach/i }) as HTMLSelectElement;
    const idx = [...reach.options].findIndex((o) => o.textContent?.startsWith("/home/dp/.local/state/hestia-mesh/**"));
    expect(idx).toBeGreaterThan(0);
    expect([...reach.options].some((o) => o.textContent === "/**" || o.textContent?.startsWith("/** "))).toBe(false);
    fireEvent.change(reach, { target: { value: String(idx) } });
    screen.getByRole("button", { name: /grant/i }).click();
    await waitFor(() => expect(ruleScopeRequest).toHaveBeenCalled());
    expect(ruleScopeRequest.mock.calls[0][3]).toEqual({
      standing: true,
      recursive: true,
      grantPath: "/home/dp/.local/state/hestia-mesh",
      askedPath: gateScopeRequest().path,
    });
  });

  // dp, 2026-10-05: "scope escalations should go to peers not to me".
  it("shows a peer-routed request as awaiting a NOT-SAME peer, with OVERRIDE controls", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [],
      pending_scope_requests: [gateScopeRequest({ invited_peers: ["kimi-code", "claude-code"] })],
    });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    render(<Decide />);
    const route = await waitFor(() => {
      const el = document.querySelector("[data-scope-route]");
      if (!el) throw new Error("no route");
      return el;
    });
    expect(route.textContent).toContain("NOT-SAME peer");
    expect(route.textContent).toContain("kimi-code, claude-code");
    expect(screen.getByRole("button", { name: /override: grant/i })).toBeTruthy();
    expect(screen.getByRole("button", { name: /override: refuse/i })).toBeTruthy();
  });

  it("shows a request no peer can clear as the operator's own", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [],
      pending_scope_requests: [gateScopeRequest({ invited_peers: [], asker_basis: "asserted" })],
    });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    render(<Decide />);
    await screen.findByText(/no NOT-SAME peer can clear this/);
    expect(screen.queryByRole("button", { name: /override/i })).toBeNull();
  });

  it("offers no exact grant for a glob reach", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [],
      pending_scope_requests: [gateScopeRequest({ path: "/var/log/app", subtree: true })],
    });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    render(<Decide />);
    const reach = (await screen.findByRole("combobox", { name: /reach/i })) as HTMLSelectElement;
    expect([...reach.options].some((o) => o.textContent?.startsWith("exactly"))).toBe(false);
    expect(screen.getByText(/only a recursive grant covers it/)).toBeTruthy();
  });

  it("is exact unless the operator chooses recursion", async () => {
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [scopeRequest()] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    ruleScopeRequest.mockResolvedValue({ outcome: "decided", result: {} });

    render(<Decide />);
    (await screen.findByRole("button", { name: /grant/i })).click();
    await waitFor(() => expect(ruleScopeRequest).toHaveBeenCalled());
    expect(ruleScopeRequest.mock.calls[0][3]).toMatchObject({ recursive: false });
  });

  it("keeps a recursive member ask exact unless the operator widens it", async () => {
    const req = scopeRequest({ recursive: true });
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [req] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    ruleScopeRequest.mockResolvedValue({ outcome: "decided", result: {} });

    render(<Decide />);
    const reach = (await screen.findByRole("combobox", { name: /reach/i })) as HTMLSelectElement;
    expect(reach.value).toBe("0");
    expect([...reach.options][0].textContent).toMatch(/^exactly/);
    expect(screen.getByText("member asks for this path and below")).toBeTruthy();
    screen.getByRole("button", { name: /grant/i }).click();
    await waitFor(() => expect(ruleScopeRequest).toHaveBeenCalled());
    expect(ruleScopeRequest.mock.calls[0][3]).toEqual({
      standing: false,
      recursive: false,
      grantPath: null,
      askedPath: req.path,
    });
  });

  it("shows, selects, and grants a member's requested recursive reach", async () => {
    const req = scopeRequest({ recursive: true });
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [req] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    ruleScopeRequest.mockResolvedValue({ outcome: "decided", result: {} });

    render(<Decide />);
    const reach = (await screen.findByRole("combobox", { name: /reach/i })) as HTMLSelectElement;
    expect(reach.value).toBe("0");
    fireEvent.change(reach, { target: { value: "1" } });
    screen.getByRole("button", { name: /grant/i }).click();
    await waitFor(() => expect(ruleScopeRequest).toHaveBeenCalled());
    expect(ruleScopeRequest.mock.calls[0][3]).toEqual({
      standing: false,
      recursive: true,
      grantPath: null,
      askedPath: req.path,
    });
  });

  it("reports a ruling another view already made as an outcome", async () => {
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [scopeRequest()] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    ruleScopeRequest.mockResolvedValue({ outcome: "already_decided", detail: "already decided" });

    render(<Decide />);
    (await screen.findByRole("button", { name: /refuse/i })).click();
    await waitFor(() => expect(screen.getByText(/already ruled elsewhere/)).toBeTruthy());
    expect(document.querySelector(".error-banner")).toBeNull();
  });

  it("does not say nothing is waiting while a scope request is", async () => {
    // Escalations empty is not the whole queue.
    getDashboard.mockResolvedValue({ pending_escalations: [], pending_scope_requests: [scopeRequest()] });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });

    render(<Decide />);
    await screen.findByText(/blocked since July/);
    expect(screen.queryByText(/Nothing is waiting on you/)).toBeNull();
  });

  it("shows a floor remedy with its reading and bound (#1548)", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [],
      pending_scope_requests: [],
      pending_remedy_requests: [remedy()],
    });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    render(<Decide />);
    await screen.findByText(/free disk on C:/);
    expect(screen.getByText(/below 50/)).toBeTruthy();
    expect(screen.getByText(/closes by itself when a later reading recovers/)).toBeTruthy();
    expect(screen.queryByText(/Nothing is waiting on you/)).toBeNull();
  });

  it("shows a health entry without a floor comparison or a reading's promise (#1551)", async () => {
    // The payload `resource_remedy::rehydrate` stands in when remedy history cannot be read.
    getDashboard.mockResolvedValue({
      pending_escalations: [],
      pending_scope_requests: [],
      pending_remedy_requests: [
        remedy({
          key: "rehydrate/remedy-requests",
          resource_id: "hestia",
          floor_id: "remedy-rehydration",
          measures: "open remedy requests rebuilt from the chain at startup",
          min: null,
          max: null,
          reading: null,
          remedy: "the daemon could not read its remedy history (db locked)",
          mode: "health",
          acts_met: 0,
          last_member: "hestia",
        }),
      ],
    });
    operatorStatus.mockResolvedValue({ signed_in: true, lct_id: "lct:x" });
    render(<Decide />);
    await screen.findByText(/could not read its remedy history/);
    expect(screen.getByText(/Hestia health \(hestia\/remedy-rehydration\)/)).toBeTruthy();
    expect(screen.queryByText(/above 0/)).toBeNull();
    expect(screen.queryByText(/below/)).toBeNull();
    expect(screen.queryByText(/later reading recovers/)).toBeNull();
  });

  // spec decide-escalation obligations: the measured write effect, copy and patch (#648)
  it("shows a patch act's bound sha, its targets and the patch text", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [
        escalation({
          write_effect: {
            kind: "patch",
            patch_path: "/s/p/1149-receipt-ecb23b29.patch",
            patch_readable: true,
            payload_sha256: "ecb23b29c8211eb5b3b8003c",
            file_count: 2,
            added_lines: 3,
            removed_lines: 1,
            files: [
              { path: "plugins/_shared/hestia_witness_core.py", added: 2, removed: 1, created: false, deleted: false },
              { path: "plugins/_shared/receipt_test.py", added: 1, removed: 0, created: true, deleted: false },
            ],
            diff: ["--- a/x", "+++ b/x"],
            diff_truncated: true,
          },
        }),
      ],
    });
    operatorStatus.mockResolvedValue({ signed_in: false, lct_id: null });
    const { container } = render(<Decide />);
    await screen.findByText(/approval binds sha ecb23b29c821/);
    expect(screen.getByText(/across 2 file\(s\)/)).toBeTruthy();
    expect(screen.getByText(/receipt_test\.py \+1 −0 \(new\)/)).toBeTruthy();
    // a cut patch says so, so the reader never concludes they saw the whole change
    expect(screen.getByText(/TRUNCATED/)).toBeTruthy();
    expect(container.querySelector('[data-effect="patch"]')).not.toBeNull();
  });

  it("says when a patch's bytes are NOT bound, and when a patch cannot be read", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [
        escalation({
          id: "a",
          write_effect: {
            kind: "patch", patch_readable: true, payload_sha256: null,
            payload_unbound_reason: "patch larger than the measurement cap; the approval does not bind its bytes",
            file_count: 0, files: [], diff: [],
          },
        }),
        escalation({
          id: "b",
          write_effect: { kind: "patch", patch_readable: false, patch_path: "/s/gone.patch", note: "the act names a patch file the daemon cannot read" },
        }),
      ],
    });
    operatorStatus.mockResolvedValue({ signed_in: false, lct_id: null });
    render(<Decide />);
    await screen.findByText(/does not bind its bytes/);
    expect(screen.getByText(/cannot read \(\/s\/gone\.patch\)/)).toBeTruthy();
  });

  // GPT hold on #1064: a patch summary that omits part of the patch must SAY so, and a patch
  // over the cap must not be summarised at all.
  it("shows mode, rename and binary effects, and marks an incomplete summary", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [
        escalation({
          write_effect: {
            kind: "patch", patch_path: "/s/p/mixed.patch", patch_readable: true, patch_read: true,
            payload_sha256: "0123456789abcdef", file_count: 3, added_lines: 1, removed_lines: 1,
            files: [
              { path: "gate.py", added: 0, removed: 0, created: false, deleted: false, old_mode: "100644", new_mode: "100755" },
              { path: "new_name.txt", added: 0, removed: 0, created: false, deleted: false, renamed_from: "old_name.txt" },
              { path: "blob.bin", added: 0, removed: 0, created: false, deleted: false, binary: true },
            ],
            diff: ["diff --git a/gate.py b/gate.py"], diff_truncated: false,
            summary_complete: false,
            incomplete: ["blob.bin: binary content is changed; it is neither counted nor shown here"],
          },
        }),
      ],
    });
    operatorStatus.mockResolvedValue({ signed_in: false, lct_id: null });
    render(<Decide />);
    await screen.findByText(/INCOMPLETE summary/);
    expect(screen.getByText(/blob\.bin: binary content is changed/)).toBeTruthy();
    expect(screen.getByText(/gate\.py \+0 −0 \(mode 100644 → 100755\)/)).toBeTruthy();
    expect(screen.getByText(/new_name\.txt \+0 −0 \(renamed from old_name\.txt\)/)).toBeTruthy();
    expect(screen.getByText(/blob\.bin \+0 −0 \(BINARY — not counted\)/)).toBeTruthy();
  });

  it("does not summarise a patch it did not read", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [
        escalation({
          write_effect: {
            kind: "patch", patch_path: "/s/p/huge.patch", patch_readable: true, patch_read: false,
            patch_bytes: 8388609, payload_sha256: null,
            payload_unbound_reason: "patch larger than the measurement cap; the approval does not bind its bytes",
            files: null, file_count: null, added_lines: null, removed_lines: null, diff: [],
            summary_complete: false,
            incomplete: ["the patch is 8388609 bytes, above the 8388608-byte measurement cap; it was NOT read"],
          },
        }),
      ],
    });
    operatorStatus.mockResolvedValue({ signed_in: false, lct_id: null });
    const { container } = render(<Decide />);
    await screen.findByText(/NOT READ/);
    expect(screen.queryByText(/across 0 file/)).toBeNull();
    expect(container.querySelector('[data-effect="patch-unread"]')).not.toBeNull();
  });

  it("shows a copy act against the ENFORCING copy, and names a no-op as one", async () => {
    getDashboard.mockResolvedValue({
      pending_escalations: [
        escalation({
          id: "c1",
          write_effect: {
            source: "/tmp/x", source_readable: true, source_lines: 10, payload_sha256: "aa11bb22cc33dd",
            compared_against: { path: "/h/deploy/x", what: "enforcing" }, identical_to_enforcing: false,
            added_lines: 4, removed_lines: 2, diff: ["+a"], diff_truncated: false,
          },
        }),
        escalation({
          id: "c2",
          write_effect: {
            source: "/tmp/y", source_readable: true, source_lines: 7, payload_sha256: "ee44ff55",
            compared_against: { path: "/h/deploy/y", what: "enforcing" }, identical_to_enforcing: true,
            added_lines: 0, removed_lines: 0, diff: [],
          },
        }),
      ],
    });
    operatorStatus.mockResolvedValue({ signed_in: false, lct_id: null });
    render(<Decide />);
    await screen.findByText(/\+4 −2 vs the copy now ENFORCING — sha aa11bb22cc33/);
    expect(screen.getByText(/no change vs the enforcing copy — 7 lines/)).toBeTruthy();
  });

  it("shows no effect at all when the daemon measured none", async () => {
    getDashboard.mockResolvedValue({ pending_escalations: [escalation({ write_effect: null })] });
    operatorStatus.mockResolvedValue({ signed_in: false, lct_id: null });
    const { container } = render(<Decide />);
    await screen.findByText(/refresh the member gates/);
    expect(container.querySelector(".write-effect")).toBeNull();
  });
});
