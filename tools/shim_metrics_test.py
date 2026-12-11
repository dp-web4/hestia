#!/usr/bin/env python3
"""Synthetic and live-tree pins for #1103's M1/M2 implementation."""
from __future__ import annotations

import hashlib
import importlib.util
import json
from pathlib import Path
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("shim_metrics", ROOT / "tools" / "shim_metrics.py")
M = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(M)
FAILURES: list[str] = []


def check(name: str, condition: bool, detail="") -> None:
    if condition:
        print(f"  ok    {name}")
    else:
        print(f"  FAIL  {name}  {detail}")
        FAILURES.append(name)


TEMPLATE = '''\
def common():
    """certified docs"""
    x = 1
    return x

def adapter():
    pass

def main():
    return 0
'''
SEAT_A = '''\
def common():
    """a comment change cannot move either metric"""
    x = 1  # nor can this one
    return x

def adapter():
    x = 1
    return x

def main():
    return 0

def local():
    return 2
'''
SEAT_B = '''\
def common():
    x = 1
    return x

def adapter():
    pass

def main():
    return 1
'''


def test_code_lines_strips_only_prose():
    src = '''"""module docs"""
def f():
    """function docs"""
    value = """payload
# payload, not a comment
"""
    return value  # discarded comment

def one(): """inline docs"""; return 1  # discarded too
'''
    lines = M.code_lines(src)
    joined = "\n".join(lines.values())
    check("module and function docstrings are gone", "module docs" not in joined
          and "function docs" not in joined, joined)
    check("comment text is gone", "discarded comment" not in joined
          and "discarded too" not in joined, joined)
    check("a multiline string remains code", "# payload, not a comment" in joined, joined)
    check("an inline docstring does not erase its function", "def one():" in joined
          and "return 1" in joined, joined)


def test_metric_math_and_fleet_intersection():
    with tempfile.TemporaryDirectory() as raw:
        root = Path(raw)
        template, a, b = root / "template.py", root / "a.py", root / "b.py"
        template.write_text(TEMPLATE)
        a.write_text(SEAT_A)
        b.write_text(SEAT_B)
        report = M.measure(template, {"a": a, "b": b})
    check("certified denominator is code only", report["certified_sloc"] == 7,
          report["certified_sloc"])
    check("seat A M1", report["seats"]["a"]["m1"] == 6 / 7, report["seats"]["a"])
    check("seat A counts the whole divergent body and local function",
          report["seats"]["a"]["exception_sloc"] == 5 and report["seats"]["a"]["m2"] == 5 / 7,
          report["seats"]["a"])
    check("seat B M1 and M2", report["seats"]["b"]["m1"] == 6 / 7
          and report["seats"]["b"]["m2"] == 2 / 7, report["seats"]["b"])
    check("fleet M1 is the certified intersection, not a sum or average",
          report["fleet"] == {"m1": 5 / 7, "identical_sloc": 5}, report["fleet"])
    check("comments do not hide the adapter exception",
          report["seats"]["a"]["exception_functions"] == ["adapter", "local"],
          report["seats"]["a"]["exception_functions"])
    failures = M.bound_failures(report, 0.9, {"a": 0.8, "b": 0.7}, {"a": 0.5, "b": 0.25})
    check("ratchets move M1 down and M2 up", len(failures) == 3, failures)
    check("unknown seats are not silently compliant",
          M.bound_failures(report, None, {"missing": 0.1}, {"missing": 0.1}) != [])


def test_non_function_code_cannot_bypass_m2():
    src = '''\
import os

def common():
    return 0

def main():
    return common()
'''
    mutations = {
        "module-level lambda": "main = lambda *a, **k: 0\n" + src,
        "module-level assignment": src + "\nos.environ['SHIM'] = 'off'\n",
        "function decorator": src.replace(
            "def common():", "@(lambda f: (lambda *a, **k: None))\ndef common():"),
        "seat-only class": src + "\nclass Bypass:\n    def decide(self):\n        return 'allow'\n",
    }
    with tempfile.TemporaryDirectory() as raw:
        root = Path(raw)
        template, seat = root / "template.py", root / "seat.py"
        template.write_text(src)
        seat.write_text(src)
        baseline = M.measure(template, {"seat": seat})["seats"]["seat"]["m2"]
        for name, mutated in mutations.items():
            seat.write_text(mutated)
            row = M.measure(template, {"seat": seat})["seats"]["seat"]
            check(f"{name} raises M2", row["m2"] > baseline, row)
            if name.startswith("module-level"):
                check(f"{name} counts only its extra code line",
                      row["exception_sloc"] == 1 and row["exception_functions"] == ["<module>"], row)


def test_module_reordering_cannot_bypass_m2():
    source = M.TEMPLATE.read_text(encoding="utf-8")
    entry = 'if __name__ == "__main__":\n    raise SystemExit(main())\n'
    main = "def main() -> int:\n"
    assert source.count(entry) == 1 and source.count(main) == 1
    reordered = source.replace(entry, "").replace(main, entry + "\n" + main, 1)
    with tempfile.TemporaryDirectory() as raw:
        seat = Path(raw) / "seat.py"
        seat.write_text(reordered)
        row = M.measure(M.TEMPLATE, {"seat": seat})["seats"]["seat"]
    check("module reordering preserves the multiset M1", row["m1"] == 1.0, row)
    check("module reordering raises M2", row["m2"] > 0, row)
    check("module reordering names the module exception",
          row["exception_functions"] == ["<module>"], row)


def test_home_requires_current_verified_bytes():
    with tempfile.TemporaryDirectory() as raw:
        home = Path(raw)
        status = home / "status" / "gate-integrity.json"
        status.parent.mkdir()
        status.write_text(json.dumps({"status": "VERIFIED", "gates": []}))
        check("VERIFIED home is admitted", M.verified_home(home) is None)
        status.write_text(json.dumps({"status": "PENDING", "reason": "not judged", "gates": []}))
        check("PENDING home is not certified", "PENDING" in M.verified_home(home))
        status.write_text(json.dumps({"status": "MODIFIED", "gates": []}))
        check("MODIFIED home is refused", "MODIFIED" in M.verified_home(home))


def test_home_binds_measured_shims_to_verified_inventory():
    with tempfile.TemporaryDirectory() as raw:
        home = Path(raw)
        paths, members = {}, []
        for seat in M.CERT.REPO_SHIMS:
            path = home / f"{seat}.py"
            path.write_text(SEAT_A)
            paths[seat] = path
            members.append({"member": seat, "files": [{
                "file": path.name,
                "path": str(path),
                "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            }]})
        original = M.CERT.shim_path
        M.CERT.shim_path = lambda seat, deployed: paths[seat]
        try:
            (home / "current-build.json").write_text(json.dumps({"members": members}))
            check("verified inventory admits the same path and bytes",
                  M.seat_map(True, home) == paths)
            members[0]["files"][0]["path"] = str(home / "unrelated.py")
            (home / "current-build.json").write_text(json.dumps({"members": members}))
            try:
                M.seat_map(True, home)
            except ValueError:
                check("an unrelated measured path is rejected", True)
            else:
                check("an unrelated measured path is rejected", False, "accepted")
            members[0]["files"][0]["path"] = str(paths[next(iter(M.CERT.REPO_SHIMS))])
            members[0]["files"][0]["sha256"] = "0" * 64
            (home / "current-build.json").write_text(json.dumps({"members": members}))
            try:
                M.seat_map(True, home)
            except ValueError:
                check("bytes that differ from the verified inventory are rejected", True)
            else:
                check("bytes that differ from the verified inventory are rejected", False, "accepted")
            (home / "current-build.json").unlink()
            try:
                M.seat_map(True, home)
            except ValueError:
                check("missing deployment inventory is rejected", True)
            else:
                check("missing deployment inventory is rejected", False, "accepted")
        finally:
            M.CERT.shim_path = original


def test_real_tree_is_measurable():
    report = M.measure(M.TEMPLATE, M.seat_map(False))
    check("the template carries code", report["certified_sloc"] > 0, report["certified_sloc"])
    check("all four real seats are measured", set(report["seats"]) == set(M.CERT.REPO_SHIMS),
          sorted(report["seats"]))
    check("fleet fidelity never exceeds the certified denominator",
          0 <= report["fleet"]["m1"] <= 1
          and report["fleet"]["identical_sloc"] <= report["certified_sloc"], report["fleet"])
    check("M1 and M2 are finite ratios", all(0 <= row["m1"] <= 1 and row["m2"] >= 0
          for row in report["seats"].values()), report["seats"])
    print(json.dumps(report, indent=2, sort_keys=True))


def teardown_module(module):
    assert not FAILURES, f"{len(FAILURES)} shim-metric check(s) failed: {FAILURES}"


if __name__ == "__main__":
    test_code_lines_strips_only_prose()
    test_metric_math_and_fleet_intersection()
    test_non_function_code_cannot_bypass_m2()
    test_module_reordering_cannot_bypass_m2()
    test_home_requires_current_verified_bytes()
    test_home_binds_measured_shims_to_verified_inventory()
    test_real_tree_is_measurable()
    if FAILURES:
        print(f"FAILED: {len(FAILURES)} — {FAILURES}")
        raise SystemExit(1)
    print("ok: M1/M2 ignore prose, measure divergence, and require verified deployed bytes")
