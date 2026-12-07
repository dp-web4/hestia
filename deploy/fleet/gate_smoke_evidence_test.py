#!/usr/bin/env python3
"""gate_smoke.py step 3 accepts either release's refusal, and only a self-consistent one.

v0.4.0-rc.1 failed its own install smoke: the gate asks nobody since 2026-11-05, so the mrh
refusal no longer files a scope request, and step 3 still demanded a scope_requested record.
This pins `outside_refusal_evidence`, the pure half of that step. No daemon, no install.
"""
import importlib.util
import pathlib
import sys

HERE = pathlib.Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("gate_smoke", HERE / "gate_smoke.py")
smoke = importlib.util.module_from_spec(spec)
spec.loader.exec_module(smoke)

FAILS = []


def check(name, ok, detail=""):
    print(("PASS " if ok else "FAIL ") + name + ("" if ok else f" -- {detail}"))
    if not ok:
        FAILS.append(name)


HEAD = "hestia: deny [mrh.path] — 'Read' targets '/x/ws-outside/f' outside your granted scope. "
ASKED = HEAD + "Scope request scope-b7824e951bf2 is open for '/x/ws-outside/f' — a NOT-SAME peer decides it."
NOT_ASKED = HEAD + ("Nothing was sent to the operator or to any peer. If the work does need it, "
                    "escalate it as a deliberate act.")


def test_both_releases_pass_when_the_chain_agrees():
    ok, why = smoke.outside_refusal_evidence(ASKED, True, True)
    check("a named scope request with its scope_requested record passes", ok, why)
    ok, why = smoke.outside_refusal_evidence(NOT_ASKED, True, False)
    check("nothing-was-sent with no scope_requested record passes", ok, why)
    ok, why = smoke.outside_refusal_evidence("x" * 400 + NOT_ASKED, True, False)
    check("the sentence is found past the 300 characters the printed line keeps", ok, why)


def test_a_gate_that_disagrees_with_its_chain_fails():
    ok, why = smoke.outside_refusal_evidence(ASKED, True, False)
    check("a named scope request with no record fails", not ok, why)
    ok, why = smoke.outside_refusal_evidence(NOT_ASKED, True, True)
    check("nothing-was-sent with a scope_requested record fails", not ok, why)
    ok, why = smoke.outside_refusal_evidence(ASKED + " " + NOT_ASKED, True, True)
    check("a refusal that says both fails", not ok, why)


def test_the_deny_record_and_a_stated_outcome_are_both_required():
    ok, why = smoke.outside_refusal_evidence(NOT_ASKED, False, False)
    check("no policy_decision deny fails whatever the gate said", not ok, why)
    ok, why = smoke.outside_refusal_evidence(HEAD, True, False)
    check("a refusal that says neither fails", not ok, why)
    ok, why = smoke.outside_refusal_evidence("", True, True)
    check("empty output fails even with a scope_requested record", not ok, why)


def teardown_module(module=None):
    assert not FAILS, FAILS


TESTS = [
    test_both_releases_pass_when_the_chain_agrees,
    test_a_gate_that_disagrees_with_its_chain_fails,
    test_the_deny_record_and_a_stated_outcome_are_both_required,
]

if __name__ == "__main__":
    for t in TESTS:
        t()
    print(f"{'FAILED: ' + str(len(FAILS)) if FAILS else 'ok'}")
    sys.exit(1 if FAILS else 0)
