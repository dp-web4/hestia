#!/usr/bin/env python3
"""Fail-closed contract + wire-shape tests for the shared society-safety mechanism.

The load-bearing assertions are FAIL-CLOSED: on every failure or unrecognized-wire shape
(no endpoint, init failure, connect/begin rejection, MISSING SESSION, poll timeout, unknown
status, missing/unknown decision, empty payload, network + unexpected exception, exhausted
deadline, bad budget env) query_society_safety must return allow=False. One allow-on-error
here silently un-governs a fail-open member.

check() RAISES on failure so pytest sees each case (GPT #CI-b); the __main__ runner collects.
Run: python3 -m pytest <thisdir> -q   or   python3 hestia_gate_mechanism_test.py
"""
import http.client
import os
import sys
import tempfile
import time
import urllib.error
from contextlib import contextmanager


@contextmanager
def _isolated_telemetry_home():
    old = os.environ.get("HESTIA_HOME")
    with tempfile.TemporaryDirectory(prefix="mechanism-telemetry-test-") as home:
        os.environ["HESTIA_HOME"] = home
        try:
            yield
        finally:
            if old is None:
                os.environ.pop("HESTIA_HOME", None)
            else:
                os.environ["HESTIA_HOME"] = old


# Pytest calls these xunit hooks without making the bare-Python suite depend on
# pytest. The __main__ runner below has its own context for the same isolation.
_telemetry_context = None


def setup_function():
    global _telemetry_context
    _telemetry_context = _isolated_telemetry_home()
    _telemetry_context.__enter__()


def teardown_function():
    global _telemetry_context
    try:
        if _telemetry_context is not None:
            _telemetry_context.__exit__(None, None, None)
    finally:
        _telemetry_context = None

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hestia_gate_mechanism as m  # noqa: E402

# Capture the REAL client class before any test monkeypatches m._McpHttp (the fake-injection in
# _drive() clobbers the module global; the deadline test needs the genuine _request).
_REAL_MCP = m._McpHttp


def check(name, cond, detail=""):
    if not cond:
        raise AssertionError(f"{name} — {detail}")


class FakeClient:
    """Scripted MCP client. Each stage returns a structuredContent dict, or raises."""
    def __init__(self, connect=None, begin=None, policy=None, init_ok=True, raise_on=None):
        self.connect = {"sessionId": "s1"} if connect is None else connect
        self.begin = {"actionId": "a1"} if begin is None else begin
        self.policy = {"status": "decided", "decision": "allow"} if policy is None else policy
        self.init_ok = init_ok
        self.raise_on = raise_on

    def initialize(self):
        if self.raise_on == "initialize":
            raise urllib.error.URLError("boom")
        return {"result": {}} if self.init_ok else {}

    def initialized(self):
        pass

    def call_tool(self, name, args):
        if self.raise_on == name:
            raise urllib.error.URLError("boom")
        payload = {"hestia_connect": self.connect,
                   "hestia_begin_action": self.begin,
                   "hestia_query_policy": self.policy}
        payload.update(getattr(self, "extra", {}))
        return {"result": {"structuredContent": payload[name]}}


def _drive(fake, endpoint="http://fake/mcp"):
    m._discover_endpoint = (lambda: endpoint)
    m._McpHttp = lambda ep, deadline: fake
    return m.query_society_safety({"tool_name": "Bash", "tool_input": {"command": "echo hi"}},
                                  plugin_id="kimi-code", host_agent="kimi-code")


# ---- interpretation: only explicit allow/warn/deny authorize or block ----
def test_allow_proceeds():
    v = _drive(FakeClient(policy={"status": "decided", "decision": "allow"}))
    check("allow_proceeds", v.allow and v.decided, str(v))


def test_deny_enforced_blocks():
    v = _drive(FakeClient(policy={"status": "decided", "decision": "deny", "enforced": True,
                                  "reason": "nope", "guidance": "hestia: deny — nope"}))
    check("deny_enforced_blocks", (not v.allow) and v.decided, str(v))
    check("deny_message", "deny" in v.message.lower(), repr(v.message))


def test_warn_allows():
    v = _drive(FakeClient(policy={"status": "decided", "decision": "warn", "reason": "careful"}))
    check("warn_allows", v.allow and v.decided, str(v))


def test_audit_deny_allows():
    v = _drive(FakeClient(policy={"status": "decided", "decision": "deny", "enforced": False}))
    check("audit_deny_allows", v.allow and v.decided, str(v))


# ---- FAIL-CLOSED: transport / session / budget ----
def test_no_endpoint_failcloses():
    m._discover_endpoint = lambda: None
    m._McpHttp = lambda ep, dl: FakeClient()
    v = m.query_society_safety({"tool_name": "Bash", "tool_input": {}},
                               plugin_id="kimi-code", host_agent="kimi-code")
    check("no_endpoint", (not v.allow) and (not v.decided) and v.cause == "refused", str(v))


def test_init_failure_failcloses():
    v = _drive(FakeClient(init_ok=False))
    check("init_failure", (not v.allow) and (not v.decided), str(v))


def test_connect_rejected_failcloses():
    v = _drive(FakeClient(connect={"_hestia_error": "denied"}))
    check("connect_rejected", (not v.allow) and (not v.decided), str(v))


def test_missing_session_failcloses():
    v = _drive(FakeClient(connect={}))  # no sessionId (GPT #2)
    check("missing_session", (not v.allow) and (not v.decided), str(v))


def test_begin_missing_action_failcloses():
    v = _drive(FakeClient(begin={}))
    check("begin_missing_action", (not v.allow) and (not v.decided), str(v))


def test_poll_timeout_failcloses():
    v = _drive(FakeClient(policy={"status": "evaluating", "nextPollMs": 0}))
    check("poll_timeout", (not v.allow) and (not v.decided) and v.cause == "timeout", str(v))


def test_network_exception_failcloses():
    v = _drive(FakeClient(raise_on="hestia_connect"))
    check("network_exc", (not v.allow) and (not v.decided), str(v))


def test_init_exception_failcloses():
    v = _drive(FakeClient(raise_on="initialize"))
    check("init_exc", (not v.allow) and (not v.decided), str(v))


# ---- FAIL-CLOSED: wire shape (GPT #1 — the ones that used to fail OPEN) ----
def test_empty_policy_payload_failcloses():
    v = _drive(FakeClient(policy={}))  # no status, no decision
    check("empty_payload", (not v.allow) and (not v.decided), str(v))


def test_unknown_status_failcloses():
    v = _drive(FakeClient(policy={"status": "quantum", "decision": "allow"}))
    check("unknown_status", (not v.allow) and (not v.decided), str(v))


def test_missing_decision_failcloses():
    v = _drive(FakeClient(policy={"status": "decided"}))  # decided but no decision field
    check("missing_decision", (not v.allow) and (not v.decided), str(v))


def test_unknown_decision_value_failcloses():
    v = _drive(FakeClient(policy={"status": "decided", "decision": "maybe"}))
    check("unknown_decision", (not v.allow) and (not v.decided), str(v))


# ---- standing scope (Sprint F R1): daemon-certified snapshot admits ----
def test_standing_grant_becomes_admitting_scope_with_certification():
    """A durable standing grant served by the daemon must land in the snapshot as an
    ADMITTING in_scope entry (repo-root -> repo name), carry the daemon-issued
    certification pair (generation + expires_at), and flow through the core's
    resolve_agent_policy vault branch onto an AgentPolicy that path_in_scope honours.
    The expired arm is the tighten half: a snapshot past its own horizon grants NOTHING."""
    import tempfile
    import hestia_gate_core as core
    ws = tempfile.mkdtemp(prefix="sswt-ws-")
    old_ws = os.environ.get("HESTIA_WORKSPACE")
    os.environ["HESTIA_WORKSPACE"] = ws
    try:
        horizon = int(time.time()) + 3600
        fake = FakeClient()
        fake.extra = {
            "hestia_operating_law": {
                "identity": {"plugin_id": "kimi-code", "role": "role:constellation:member"},
                "law_hash": "h-std"},
            "hestia_scope_status": {
                "plugin_id": "kimi-code", "requests": [], "live_grants": [],
                "standing_grants": [
                    {"path": ws + "/web4", "granted_by": "operator", "recursive": True,
                     "reason": "standing repo grant, whole tree", "expires_at": None},
                    {"path": ws + "/web4/deep/file.txt", "granted_by": "operator",
                     "reason": "file grant stays a path grant", "expires_at": None},
                    {"path": ws + "/exactrepo", "granted_by": "operator",
                     "reason": "an EXACT grant on a workspace-direct repo root", "expires_at": None},
                ],
                "generation": 4,
                "snapshot_expires_at": horizon},
        }
        m._discover_endpoint = lambda: "http://fake/mcp"
        m._McpHttp = lambda ep, dl: fake
        snap = m.fetch_policy_snapshot("kimi-code", use_cache=False)
        check("standing_snap_present", isinstance(snap, dict), repr(snap))
        check("standing_recursive_repo_root_maps_to_name", "web4" in snap["in_scope"], str(snap))
        check("standing_deep_path_stays_path",
              ("path:" + ws + "/web4/deep/file.txt") in snap["in_scope"], str(snap))
        # GPT review of #1002, blocker 1: the mapper used to turn EVERY workspace-direct root
        # into the bare repo name — whole-repo by construction — so an EXACT grant on
        # /ws/exactrepo admitted /ws/exactrepo/child at the gate while the daemon's
        # covers_path() said it reached /ws/exactrepo alone. The exact form must survive the
        # mapper as a `path:` entry, and it must NOT be spelled recursive.
        check("standing_exact_repo_root_stays_a_path_entry",
              ("path:" + ws + "/exactrepo") in snap["in_scope"]
              and "exactrepo" not in snap["in_scope"]
              and ("path:" + ws + "/exactrepo/**") not in snap["in_scope"], str(snap))
        check("standing_list_carried", len(snap["standing_grants"]) == 3, str(snap))
        check("standing_generation", snap["generation"] == 4, str(snap))
        check("standing_expires_at", snap["expires_at"] == horizon, str(snap))

        prof = core.HarnessProfile(member_id="kimi-code",
                                   identity_path="/nonexistent/identity.json")
        pol = core.resolve_agent_policy(prof, vault_reader=lambda mid: snap)
        check("standing_source_vault", pol.source == "vault", str(pol))
        check("standing_scope_admits_name", "web4" in pol.scope, str(pol))
        check("standing_cert_generation", pol.generation == 4, str(pol))
        check("standing_cert_expires_at", pol.expires_at == horizon, str(pol))
        # THE FALSIFIER, through the production composition (daemon rows -> snapshot ->
        # _scope_entry_for_grant -> resolve_agent_policy -> the gate's containment), not a
        # hand-authored entry: an exact root denies its child, a recursive root admits it.
        # Asserted on `_within_path_grant`, the containment path_in_scope uses for `path:`
        # entries, rather than on path_in_scope itself: this workspace is a tempdir, and
        # path_in_scope admits anything under the temp root BEFORE consulting grants — a
        # confound that made the first version of this check pass for the wrong reason.
        check("exact_repo_root_grant_admits_itself",
              core._within_path_grant(ws + "/exactrepo", pol.scope, ws), str(pol.scope))
        check("exact_repo_root_grant_DENIES_its_child_through_the_real_mapping",
              not core._within_path_grant(ws + "/exactrepo/child.rs", pol.scope, ws),
              str(pol.scope))
        check("recursive_repo_root_grant_ADMITS_its_child_through_the_real_mapping",
              core.path_in_scope(ws + "/web4/anything.rs", pol.scope, ws, prof, None)
              and "web4" in pol.scope, str(pol.scope))
        check("standing_path_in_scope_admits",
              core.path_in_scope(ws + "/web4/anything.rs", pol.scope, ws, prof, None),
              f"scope={pol.scope} ws={ws}")

        expired = dict(snap)
        expired["expires_at"] = 1
        pol2 = core.resolve_agent_policy(prof, vault_reader=lambda mid: expired)
        check("standing_expired_grants_nothing",
              pol2.scope == () and pol2.source == "vault-expired" and pol2.stale,
              str(pol2))
    finally:
        if old_ws is None:
            os.environ.pop("HESTIA_WORKSPACE", None)
        else:
            os.environ["HESTIA_WORKSPACE"] = old_ws


def test_society_floor_is_uniform_and_admitting_for_two_members():
    """The same daemon floor reaches two different members byte-for-byte, including a
    member with no personal grant, and both gates use the shared path mapping to admit it."""
    import hestia_gate_core as core
    ws = _fake_workspace()
    old = os.environ.get("HESTIA_WORKSPACE")
    os.environ["HESTIA_WORKSPACE"] = ws
    try:
        floor_path = ws + "/web4"
        digest = "a" * 64
        fake = _std_stub(ws, standing=[{"path": ws + "/hestia"}], generation=9)
        fake.extra["hestia_scope_status"]["society_floor"] = [
            {"path": floor_path, "added_by": "operator", "reason": "common surface"}
        ]
        fake.extra["hestia_scope_status"]["society_floor_digest"] = digest
        m._discover_endpoint = lambda: "http://fake/mcp"
        m._McpHttp = lambda ep, dl: fake
        kimi = m.fetch_policy_snapshot("kimi-code", use_cache=False)
        codex = m.fetch_policy_snapshot("codex", use_cache=False)

        check("floor_identical", kimi["society_floor"] == codex["society_floor"],
              f"kimi={kimi} codex={codex}")
        check("floor_digest_identical",
              kimi["society_floor_digest"] == codex["society_floor_digest"] == digest,
              f"kimi={kimi} codex={codex}")
        # The floor is EXACT at the gate, as it always was at the daemon (`floor_allows`
        # compares `f.path == path`). Mapping the floor root to a whole-repo name was the
        # same daemon/gate seam #1002 closes for grants; a FloorEntry has no `recursive`
        # flag yet, so a floor that should be a tree is a follow-up, not a silent default.
        check("floor_maps_for_both",
              ("path:" + floor_path) in kimi["in_scope"] and ("path:" + floor_path) in codex["in_scope"]
              and "web4" not in kimi["in_scope"],
              f"kimi={kimi} codex={codex}")
        # Codex has no personal grant in the daemon response; the floor alone still admits.
        codex["standing_grants"] = []
        codex["scope_grants"] = []
        profile = core.HarnessProfile(member_id="codex",
                                      identity_path="/nonexistent/identity.json")
        policy = core.resolve_agent_policy(profile, vault_reader=lambda mid: codex)
        check("floor_alone_admits_the_floor_path",
              core._within_path_grant(floor_path, policy.scope, ws), str(policy.scope))
        # EXACT: the floor reaches the floor path, not what is under it — at the gate as at
        # the daemon. Asserted on the containment function rather than path_in_scope, whose
        # temp-root rule admits this tempdir workspace before grants are consulted.
        check("floor_alone_does_not_admit_a_child_of_the_floor_path",
              not core._within_path_grant(floor_path + "/src/lib.rs", policy.scope, ws),
              str(policy.scope))
    finally:
        if old is None:
            os.environ.pop("HESTIA_WORKSPACE", None)
        else:
            os.environ["HESTIA_WORKSPACE"] = old


def _std_stub(ws, live=None, standing=None, generation=1, horizon=None):
    """A daemon answering the R1 surface, for the mapping/horizon arms."""
    fake = FakeClient()
    fake.extra = {
        "hestia_operating_law": {
            "identity": {"plugin_id": "kimi-code", "role": "role:constellation:member"},
            "law_hash": "h-std"},
        "hestia_scope_status": {
            "plugin_id": "kimi-code", "requests": [],
            "live_grants": live or [],
            "standing_grants": standing or [],
            "generation": generation,
            "snapshot_expires_at": horizon or (int(time.time()) + 3600)},
    }
    return fake


def _fetch_with(fake):
    m._discover_endpoint = lambda: "http://fake/mcp"
    m._McpHttp = lambda ep, dl: fake
    return m.fetch_policy_snapshot("kimi-code", use_cache=False)


def _fake_workspace():
    """A discoverable workspace root: >=2 of the core's marker dirs."""
    import tempfile
    ws = tempfile.mkdtemp(prefix="sswt-disc-")
    os.makedirs(os.path.join(ws, "hestia"), exist_ok=True)
    os.makedirs(os.path.join(ws, "web4"), exist_ok=True)
    return ws


# ---- one grant->entry mapping for BOTH channels (GPT #431 blocker 4) ----
def test_live_grant_repo_root_maps_via_shared_resolver():
    """LIVE grants ride the same repo-root->name mapping as standing grants (the #430
    seam, closed via one resolver): a live grant for a repo root under the workspace
    must admit as the bare repo name."""
    ws = _fake_workspace()
    old = os.environ.get("HESTIA_WORKSPACE")
    os.environ["HESTIA_WORKSPACE"] = ws
    try:
        snap = _fetch_with(_std_stub(ws, live=[{"path": ws + "/web4", "recursive": True,
                                                "expires_at": int(time.time()) + 600}]))
        check("live_root_maps", "web4" in snap["in_scope"], str(snap))
    finally:
        if old is None:
            os.environ.pop("HESTIA_WORKSPACE", None)
        else:
            os.environ["HESTIA_WORKSPACE"] = old


def test_workspace_mapping_discovers_root_without_env():
    """Env absent: the core's marker-based cwd climb finds the workspace, and a standing
    repo-root grant still admits — the portability arm the machine-specific fallback
    failed."""
    ws = _fake_workspace()
    old_env = os.environ.pop("HESTIA_WORKSPACE", None)
    old_cwd = os.getcwd()
    os.chdir(ws)
    try:
        snap = _fetch_with(_std_stub(ws, standing=[{"path": ws + "/web4", "recursive": True,
                                                    "granted_by": "operator",
                                                    "reason": "r", "expires_at": None}]))
        check("discovered_root_maps", "web4" in snap["in_scope"], str(snap))
    finally:
        os.chdir(old_cwd)
        if old_env is not None:
            os.environ["HESTIA_WORKSPACE"] = old_env


def test_workspace_mapping_invalid_env_falls_back_to_discovery():
    """An env var naming a NONEXISTENT dir must not poison the mapping: the core's
    detect_workspace ignores it (isdir check) and discovery still admits the grant."""
    ws = _fake_workspace()
    old_env = os.environ.get("HESTIA_WORKSPACE")
    os.environ["HESTIA_WORKSPACE"] = ws + "-does-not-exist"
    old_cwd = os.getcwd()
    os.chdir(ws)
    try:
        snap = _fetch_with(_std_stub(ws, standing=[{"path": ws + "/web4", "recursive": True,
                                                    "granted_by": "operator",
                                                    "reason": "r", "expires_at": None}]))
        check("invalid_env_discovered", "web4" in snap["in_scope"], str(snap))
    finally:
        os.chdir(old_cwd)
        if old_env is None:
            os.environ.pop("HESTIA_WORKSPACE", None)
        else:
            os.environ["HESTIA_WORKSPACE"] = old_env


# ---- bounded horizon, consumer side (GPT #431 blocker 3) ----
def test_cached_snapshot_refused_after_bounded_horizon():
    """The daemon bounds snapshot_expires_at by the earliest covered grant expiry; this
    pins the CONSUMER half: a cached snapshot whose bounded horizon has passed grants
    NOTHING at resolve time, even though the flat 8h ceiling is nowhere near."""
    import hestia_gate_core as core
    ws = _fake_workspace()
    old = os.environ.get("HESTIA_WORKSPACE")
    os.environ["HESTIA_WORKSPACE"] = ws
    try:
        soon = int(time.time()) + 60
        snap = _fetch_with(_std_stub(
            ws,
            standing=[{"path": ws + "/web4", "granted_by": "operator", "recursive": True,
                       "reason": "short grant", "expires_at": soon}],
            generation=7, horizon=soon))
        check("horizon_carried", snap["expires_at"] == soon, str(snap))
        prof = core.HarnessProfile(member_id="kimi-code",
                                   identity_path="/nonexistent/identity.json")
        pol = core.resolve_agent_policy(prof, vault_reader=lambda mid: snap)
        check("admits_before_horizon", "web4" in pol.scope, str(pol))
        real_now = core.now_secs
        try:
            core.now_secs = lambda: soon + 1
            pol2 = core.resolve_agent_policy(prof, vault_reader=lambda mid: snap)
            check("cached_past_horizon_refused",
                  pol2.scope == () and pol2.source == "vault-expired" and pol2.stale,
                  str(pol2))
        finally:
            core.now_secs = real_now
    finally:
        if old is None:
            os.environ.pop("HESTIA_WORKSPACE", None)
        else:
            os.environ["HESTIA_WORKSPACE"] = old


# ---- FAIL-CLOSED: deadline exhaustion + bad env (GPT #4) ----
def test_exhausted_deadline_refuses_request():
    c = _REAL_MCP("http://x", deadline=time.monotonic() - 1.0)  # already past
    raised = False
    try:
        c._request({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}})
    except TimeoutError:
        raised = True
    check("exhausted_deadline_raises", raised, "expected TimeoutError before any request")


def test_bad_budget_env_defaults_not_raises():
    os.environ["X_TEST_BUDGET"] = "notanumber"
    check("bad_env_defaults", m._num_env("X_TEST_BUDGET", 800, int) == 800, "non-numeric")
    os.environ["X_TEST_BUDGET"] = "-5"
    check("neg_env_defaults", m._num_env("X_TEST_BUDGET", 800, int) == 800, "negative")
    os.environ["X_TEST_BUDGET"] = "1500"
    check("good_env_used", m._num_env("X_TEST_BUDGET", 800, int) == 1500, "valid")
    del os.environ["X_TEST_BUDGET"]


# Explicit list — NOT a globals() comprehension — so every test name is a static reference
# (tools/ci_selfexec_test.py rejects test functions whose execution cannot be established
# statically; a dynamic sweep leaves each name un-referenced and reads as inert).

# ── snapshot-fetch telemetry names the cause AND the stage (2026-09-11) ─────────────────────
# Until this slice every failed snapshot fetch was recorded with cause "unknown", because the
# helper passed a free-text reason where the three-valued cause goes and the writer
# normalised it away. Three timeout bursts on nomad were attributable only by reading the
# exception name out of the detail string, and to no handshake stage at all.

class _CapturedTelemetry:
    def __init__(self):
        self.records = []

    def __call__(self, member, tool, cause, detail="", home=None):
        self.records.append({"member": member, "tool": tool, "cause": cause, "detail": detail})
        return True


def _with_captured_telemetry(fn):
    import hestia_gate_core as core
    real = core.record_gate_unavailable
    cap = _CapturedTelemetry()
    core.record_gate_unavailable = cap
    try:
        fn()
    finally:
        core.record_gate_unavailable = real
    return cap.records


def test_no_verdict_unknown_says_what_clears_without_inventing_a_component():
    class Truncated(FakeClient):
        def initialize(self):
            raise http.client.IncompleteRead(b"")

    seen = []

    def run():
        seen.append(_drive(Truncated()))

    _with_captured_telemetry(run)
    v = seen[0]
    check("unknown_no_verdict_still_fails_closed",
          not v.allow and not v.decided and v.cause == "unknown", str(v))
    check("unknown_no_verdict_keeps_the_actual_exception",
          "IncompleteRead" in v.message, v.message)
    check("no_verdict_invents_no_policy_daemon", "policy daemon" not in v.message, v.message)
    check("no_verdict_names_the_real_decision_path",
          "local Hestia decision path" in v.message, v.message)
    check("unknown_no_verdict_says_it_may_be_transient",
          "usually clears by itself" in v.message, v.message)
    check("unknown_no_verdict_keeps_the_cheap_next_step",
          "Retry later or do something else" in v.message, v.message)
    check("unknown_no_verdict_names_the_clearing_signal",
          "later usable verdict (including a policy deny) means the condition has cleared"
          in v.message, v.message)
    check("unknown_no_verdict_says_what_to_report",
          "if you alert a peer, include the cause and detail" in v.message, v.message)


#: A being's beat record keeps about 200 characters of "<rule>: <reason>"; the longest rule name
#: here leaves about 180 for the reason.
VISIBLE = 180


def test_every_unavailable_message_says_early_that_it_is_not_yours_to_fix():
    """#1826: told only that the daemon did not answer, a being set out to start it. Every message
    for an unanswered gate says, before a short record cuts it off, that it is not the member's
    to fix, and then gives a way forward that ends with a peer."""
    import hestia_gate_core as core

    def run():
        for cause in ("timeout", "refused", "unknown"):
            msg = m._no_verdict("kimi-code", "Bash", cause, "detail").message
            check(f"{cause}_says_not_yours_to_fix_early",
                  "Not yours to fix or restart" in msg[:VISIBLE], msg)
            check(f"{cause}_ends_with_a_peer", "if it persists, alert a peer if you can" in msg, msg)
            check(f"{cause}_still_names_its_cause", f"cause={cause}" in msg, msg)

    _with_captured_telemetry(run)
    check("steer_never_calls_it_down", "down" not in m.UNAVAILABLE_STEER, m.UNAVAILABLE_STEER)
    for rule in ("society.unreachable", "gate.degraded", "gate.evidence_uncommitted"):
        text = core.REMEDIES[rule].text
        check(f"{rule}_remedy_waits_for_no_daemon",
              "daemon" not in text and "stays down" not in text, text)


def test_every_undecided_society_answer_carries_the_steer():
    """#1826, codex's finding on the first draft: a crash in the mechanism made its own message and
    skipped the steer. Each way the society check can fail to answer, driven through `_society`."""
    from types import SimpleNamespace as NS
    import hestia_single_gate as sg

    def crash(*a, **k):
        raise RuntimeError("boom")

    answers = {
        "crash": crash,
        "late": lambda *a, **k: sg._LATE,
        "empty": lambda *a, **k: m.SafetyVerdict(allow=False, decided=False, message=""),
        "foreign": lambda *a, **k: m.SafetyVerdict(allow=False, decided=False, message="other text"),
    }
    real = sg._bounded
    try:
        for name, answer in answers.items():
            sg._bounded = answer
            inv = NS(event=NS(tool="Bash", tool_input={}, session_id="s"),
                     profile=NS(member_id="kimi-code", host_agent=None),
                     key="k", phase_deadline=0.0, rollout="enforce", warnings=[])
            d = sg._society(inv)
            check(f"{name}_is_still_refused",
                  d.decision == "deny" and d.rule == "society.unreachable" and not d.verdict_available, d)
            check(f"{name}_says_not_yours_to_fix_early",
                  "Not yours to fix or restart" in d.reason[:VISIBLE], d.reason)
            check(f"{name}_ends_with_a_peer", "alert a peer if you can" in d.reason, d.reason)
    finally:
        sg._bounded = real


def test_snapshot_timeout_is_recorded_as_timeout_at_its_stage():
    class Starved(FakeClient):
        def call_tool(self, name, args):
            if name == "hestia_operating_law":
                raise TimeoutError("timed out")
            return super().call_tool(name, args)

    fake = Starved()
    fake.extra = {"hestia_operating_law": {}, "hestia_scope_status": {}}
    m._discover_endpoint = lambda: "http://fake/mcp"
    m._McpHttp = lambda ep, dl: fake

    def run():
        check("snapshot_is_none_on_timeout",
              m.fetch_policy_snapshot("kimi-code", use_cache=False) is None)

    recs = _with_captured_telemetry(run)
    check("timeout_recorded", len(recs) >= 1, repr(recs))
    last = recs[-1]
    check("timeout_tool_is_policy_snapshot", last["tool"] == "policy-snapshot", repr(last))
    check("timeout_cause_is_timeout_not_unknown", last["cause"] == "timeout", repr(last))
    check("timeout_detail_names_the_stage", last["detail"].startswith("operating_law:"), repr(last))
    check("timeout_detail_keeps_the_exception", "TimeoutError" in last["detail"], repr(last))


def test_snapshot_refused_is_recorded_as_refused_at_initialize():
    class Absent(FakeClient):
        def initialize(self):
            raise urllib.error.URLError(ConnectionRefusedError(111, "Connection refused"))

    fake = Absent()
    m._discover_endpoint = lambda: "http://fake/mcp"
    m._McpHttp = lambda ep, dl: fake

    def run():
        check("snapshot_is_none_on_refused",
              m.fetch_policy_snapshot("kimi-code", use_cache=False) is None)

    recs = _with_captured_telemetry(run)
    check("refused_recorded", len(recs) >= 1, repr(recs))
    last = recs[-1]
    check("refused_cause_is_refused", last["cause"] == "refused", repr(last))
    check("refused_detail_names_initialize", last["detail"].startswith("initialize:"), repr(last))


def test_verdict_and_snapshot_share_one_cause_classifier():
    """One law for 'why could the daemon not be consulted': the verdict path and the snapshot
    path must not drift into two answers for the same exception."""
    check("bare_timeout", m._unavailable_cause(TimeoutError()) == "timeout")
    check("wrapped_timeout", m._unavailable_cause(urllib.error.URLError(TimeoutError())) == "timeout")
    check("wrapped_refused",
          m._unavailable_cause(urllib.error.URLError(ConnectionRefusedError())) == "refused")
    check("bare_refused", m._unavailable_cause(ConnectionRefusedError()) == "refused")
    check("other_is_unknown", m._unavailable_cause(ValueError("x")) == "unknown")
    check("plain_urlerror_is_unknown", m._unavailable_cause(urllib.error.URLError("boom")) == "unknown")


def test_the_review_door_is_the_callers_assertion_not_the_librarys():
    """#1050, and the refutation that shaped it (kimi-code, findings/review-13031.md).

    `gate_capabilities` is a self-report the daemon's invitation pool now ACTS on: a member
    that declares its doors without `escalation-review:v1` is not woken to decide an
    escalation it cannot decide. The first cut declared that capability unconditionally,
    right here, on the reasoning that every seat reaching this module holds the corroborate
    tool. That reasoning is false for the fleet's gateway member: SAGE's
    `being_gate_client.py` imports THIS module as the being's society-safety client and
    fetches with `member_id="cbp-being"`, whose effector registry has no corroborate and no
    arbitrate. The unconditional declaration would have made cbp-being — the exact member
    #1050 exists to stop inviting — read as `review_basis: "declared"`, and would have
    overwritten its one accurate declaration.

    A SHARED LIBRARY CANNOT KNOW ITS CALLER'S EFFECTOR SET, so the default is silence. The
    cost of each direction is asymmetric and that is why the default sits where it does: a
    door-holder that stays silent reads `undeclared` and is invited anyway (one wasted
    notice), while a non-holder that declares is invited with a FALSE recorded basis, which
    is the defect itself."""
    calls = []

    class Recorder(FakeClient):
        def call_tool(self, name, args):
            calls.append((name, args))
            return super().call_tool(name, args)

    def connect_args_for(**kw):
        calls.clear()
        fake = Recorder()
        # No grants, so the workspace root never enters the assertion: this test reads the
        # CONNECT arguments, which is one seam earlier than every mapping test below.
        fake.extra = _std_stub("/nonexistent-workspace").extra
        m._discover_endpoint = lambda: "http://fake/mcp"
        m._McpHttp = lambda ep, dl: fake
        snap = m.fetch_policy_snapshot("cbp-being", use_cache=False, **kw)
        check("recorder_snapshot_present", isinstance(snap, dict), repr(snap))
        args = [a for (n, a) in calls if n == "hestia_connect"]
        check("connect_called_once", len(args) == 1, repr(calls))
        return args[0]

    # THE DEFAULT — what the being's gateway gets, because it passes no flag.
    default = connect_args_for()
    check("default_declares_the_floor",
          default["gate_capabilities"] == ["society-floor:v1"], str(default))
    check("default_withholds_the_review_door",
          m.REVIEW_CAPABILITY not in default["gate_capabilities"], str(default))

    # THE OPT-IN — what the three CLI hooks pass, each of which has actually used the door.
    # FULL-chain census 2026-09-17 (all 259,522 entries, not a window): kimi-code 149,
    # codex 141, claude-code 121, and `claudecode` 1 — a fourth spelling, older than the
    # first 40,000 entries, which a windowed walk reported as a member that had NEVER
    # corroborated. The window was the error, not the chain; `has_corroborated` matches the
    # id exactly, so the alias keeps its own history and neither name inherits the other's.
    declared = connect_args_for(declares_review_door=True)
    check("optin_declares_both",
          declared["gate_capabilities"] == ["society-floor:v1", m.REVIEW_CAPABILITY],
          str(declared))


def test_the_review_capability_spelling_matches_the_daemons():
    """One string, two languages, and the filter is an EXACT `contains` on it.

    A rename on either side is a silent regression, not a build error: the daemon would stop
    recognising the seats' declaration and read every seat as `undeclared`, which invites
    everyone — the pre-#1050 behaviour, restored without a single failing test. So pin the
    two spellings against each other. Skips (rather than fails) when the Rust source is not
    beside this checkout, so a plugins-only install still runs the suite."""
    rs = os.path.join(os.path.dirname(os.path.abspath(__file__)),
                      "..", "..", "core", "src", "server", "handler.rs")
    if not os.path.exists(rs):
        print("SKIP the_review_capability_spelling_matches_the_daemons (no core/ beside plugins/)")
        return
    import re
    with open(rs, encoding="utf-8", errors="replace") as fh:
        found = re.findall(r'REVIEW_CAPABILITY:\s*&str\s*=\s*"([^"]+)"', fh.read())
    check("daemon_declares_one_review_capability", len(found) == 1, repr(found))
    check("spellings_match", found[0] == m.REVIEW_CAPABILITY,
          f"daemon={found[0]!r} mechanism={m.REVIEW_CAPABILITY!r}")


def test_the_review_door_comment_names_the_seats_own_identity():
    """The sentence that declares the door must name the id the seat actually acts under.

    kimi-code's second-seat review of the comment-truth fix (notice 13150, 2026-09-18) found
    the codex shim's declaration sentence naming `codex-cli` while that same file's
    HESTIA_PLUGIN_ID asserts `codex`. `codex-cli` is a real witnessed alias (the operator's
    2026-07-26 `identity_alias`), but it carries ZERO `gate_escalation_corroborated` rows on
    the full chain against codex's 142 — so a reader who checks this comment against the
    chain the way the census does counts the named id, finds nothing, and holds a false
    refutation of the very claim the comment exists to support.

    Two things make it worth a test rather than a re-read. The drift re-entered inside the
    one file that already names the hazard — its HESTIA_PLUGIN_ID exists because "codex
    spent days reporting as both `codex` and `codex-cli`" — and it re-entered through a
    commit whose whole subject was comment truth: that correction rewrote five lines of this
    comment and left the identifier on the first one. Prose cannot fail a build; this can.

    Measured over all three shims when this was written: 2 correct, 1 wrong. A singleton,
    not a class, which is why this is a six-line predicate and not a repo-wide lint.
    """
    import json as _json
    import re
    here = os.path.dirname(os.path.abspath(__file__))
    shims = _json.loads(os.environ.get("HESTIA_CONTRACT_SHIMS") or "{}")   # staging seam
    declaring = 0
    for seat in ("claude-code", "codex", "kimi", "gemini"):
        hook = "before_tool.py" if seat == "gemini" else "pre_tool_use.py"
        path = shims.get(seat) or os.path.join(here, "..", seat, "hooks", hook)
        if not os.path.exists(path):
            continue
        with open(path, encoding="utf-8", errors="replace") as fh:
            shim = fh.read()
        # Since one-gate stage C the declaration is a PROFILE entry the common gate passes on
        # (`"declares_review_door": True`); before it, a call-site keyword. Both read the same.
        if not re.search(r'declares_review_door(?:"\s*:\s*|\s*=\s*)True', shim):
            continue          # this seat does not claim the door; it has nothing to name
        declaring += 1
        # The seat's asserted identity: its PLUGIN_ID / MEMBER_ID assignment's last literal
        # (pre-C) or its PROFILE `member_id` (stage C) — what every witness call passes.
        own = []
        for line in shim.splitlines():
            head = re.match(r'^(?:HESTIA_)?(?:PLUGIN|MEMBER)_ID\s*=\s*(.+)$', line)
            if head:
                lits = re.findall(r'"([^"]+)"', head.group(1))
                if lits:
                    own.append(lits[-1])
            prof = re.match(r'^\s*"member_id"\s*:\s*"([^"]+)"', line)
            if prof:
                own.append(prof.group(1))
        check(f"{seat}_asserts_exactly_one_identity", len(set(own)) == 1, repr(own))
        named = re.findall(r"This seat HOLDS the review door:\s*([A-Za-z0-9_-]+)\s+reaches",
                           shim)
        check(f"{seat}_declaration_sentence_is_findable", len(named) == 1,
              f"expected one 'This seat HOLDS the review door: <id> reaches', got {named!r}")
        check(f"{seat}_comment_names_its_own_id", named[0] == own[0],
              f"comment says {named[0]!r}; this shim acts as {own[0]!r}")
    # Never render "every declaration is honest" out of "found no shim to read" — the
    # agent-inventory rule, and the same fail direction the certification suite uses.
    check("at_least_one_shim_declares_the_door", declaring > 0,
          "no shim beside this test declares the review door — a check that cannot look "
          "certifies nothing")


def test_attempted_for_record_carries_past_the_display_bound():
    """#648: the scope-request record must carry the act past the 220 display cut — a
    NOT-SAME peer ruling from the record alone was refusing requests whose stored act
    truncated inside the command (5 refusals, 2026-10-13)."""
    cmd = "git apply " + "held/" + "a" * 300 + ".patch"
    out = m.attempted_for_record("Bash", {"command": cmd}, command=cmd)
    check("record act carries the whole 307-char command",
          cmd in out and "…" not in out, repr(out[-60:]))


def test_attempted_for_record_cut_is_visible_and_rare():
    """A cut at the record bound is allowed — but it must SAY so, at SCOPE_ACT_MAX, with the
    same marker the daemon writes. The pre-fix shape cut silently at 400 on the daemon and
    at 220 on the gate."""
    cmd = "x" * 5000
    out = m.attempted_for_record("Bash", {"command": cmd}, command=cmd)
    check("cut at SCOPE_ACT_MAX with the marker",
          out.endswith(m.SCOPE_ACT_MARK) and len(out) == len("Bash: ") + m.SCOPE_ACT_MAX
          + len(m.SCOPE_ACT_MARK), repr(out[-40:]))
    cmd = "y" * 3000
    out = m.attempted_for_record("Bash", {"command": cmd}, command=cmd)
    check("under the bound: no cut, no marker",
          out == f"Bash: {cmd}", repr(out[-40:]))


def test_attempted_summary_display_bound_unchanged():
    """The 220 display cut is the member-mid-task reader's bound (#185) — the record-depth
    variant must not have widened IT."""
    cmd = "z" * 300
    out = m.attempted_summary("Bash", {"command": cmd}, command=cmd)
    check("display summary still cuts at 220 with ' …'",
          out == f"Bash: {'z' * 220} …", repr(out[-30:]))


def test_attempted_for_record_keeps_the_redaction_rules():
    """Record depth widens the bound, never the exposure: whole-withhold on credential-shaped
    text, value-masking otherwise — identical rules to the display summary."""
    cmd = "curl -H authorization: Bearer eye rolled off " + "q" * 300
    # The shape list matches lowercase; the point here is the shape, not a real token.
    out = m.attempted_for_record("Bash", {"command": cmd}, command=cmd)
    check("credential-shaped command is withheld whole at record depth too",
          "REDACTED" in out and "qqqq" not in out, repr(out[:120]))
    # A bare `--token VALUE` is not credential-SHAPED (the shapes carry `token=`, `_token`),
    # so the command survives with only the value masked — masking, not withholding.
    cmd = "vault login --token hunter2 and then " + "b" * 300
    out = m.attempted_for_record("Bash", {"command": cmd}, command=cmd)
    check("key value masked, the rest of the long command survives",
          "hunter2" not in out and "--token ***" in out and "bbb" in out, repr(out[:120]))


ALL = [
    test_every_unavailable_message_says_early_that_it_is_not_yours_to_fix,
    test_every_undecided_society_answer_carries_the_steer,
    test_allow_proceeds,
    test_deny_enforced_blocks,
    test_warn_allows,
    test_audit_deny_allows,
    test_no_endpoint_failcloses,
    test_init_failure_failcloses,
    test_connect_rejected_failcloses,
    test_missing_session_failcloses,
    test_begin_missing_action_failcloses,
    test_poll_timeout_failcloses,
    test_network_exception_failcloses,
    test_init_exception_failcloses,
    test_empty_policy_payload_failcloses,
    test_unknown_status_failcloses,
    test_missing_decision_failcloses,
    test_unknown_decision_value_failcloses,
    test_standing_grant_becomes_admitting_scope_with_certification,
    test_society_floor_is_uniform_and_admitting_for_two_members,
    test_live_grant_repo_root_maps_via_shared_resolver,
    test_workspace_mapping_discovers_root_without_env,
    test_workspace_mapping_invalid_env_falls_back_to_discovery,
    test_cached_snapshot_refused_after_bounded_horizon,
    test_exhausted_deadline_refuses_request,
    test_bad_budget_env_defaults_not_raises,
    test_no_verdict_unknown_says_what_clears_without_inventing_a_component,
    test_snapshot_timeout_is_recorded_as_timeout_at_its_stage,
    test_snapshot_refused_is_recorded_as_refused_at_initialize,
    test_verdict_and_snapshot_share_one_cause_classifier,
    test_the_review_door_is_the_callers_assertion_not_the_librarys,
    test_the_review_capability_spelling_matches_the_daemons,
    test_the_review_door_comment_names_the_seats_own_identity,
    test_attempted_for_record_carries_past_the_display_bound,
    test_attempted_for_record_cut_is_visible_and_rare,
    test_attempted_summary_display_bound_unchanged,
    test_attempted_for_record_keeps_the_redaction_rules,
]

if __name__ == "__main__":
    print("shared society-safety mechanism — fail-closed + wire-shape contract")
    failed = []
    with _isolated_telemetry_home():
        for t in ALL:
            try:
                t()
                print("PASS", t.__name__)
            except AssertionError as e:
                failed.append(t.__name__)
                print("FAIL", t.__name__, "::", e)
    print()
    if failed:
        print(f"FAILURES: {failed}")
        sys.exit(1)
    print(f"OK — {len(ALL)} tests, fail-closed on every failure + wire-boundary shape")
