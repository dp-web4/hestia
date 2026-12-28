#!/usr/bin/env python3
"""hestia #1791: a web tool's query and prompt are swept by their non-prose words.

Landed by the held patch as tools/gate_egress_prose_test.py. Kept here under a non-`_test` name so CI does not
run it against main's unpatched gate, where the ALLOW rows fail by design.

Each row is (tool, tool_input, expected) where expected is "deny" (Gate 1a must still refuse) or "allow"
(Gate 1a must not refuse). The decision is judged at BOTH Gate 1a sites' input: the shim's `egress_surfaces`
(what `_egress_precheck` sweeps) and the core's `egress_blobs(normalized_event(...))` (what `evaluate`'s
Gate 1a and its degraded mode sweep), each with the core's own `forbidden_hit` over `FORBIDDEN_DEFAULT`.
No forbidden token is spelled in this file: each is read from FORBIDDEN_DEFAULT.

Run: python3 tools/gate_egress_prose_test.py
Held measurement (before the patch is applied): python3 held/build-1791/gate_egress_prose_rows.py <build out dir>
loads the patched module from <out>/single_gate_rev.py in place of the tree's.
"""
import importlib.util
import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
if ROOT.name == "held":                  # run from held/build-1791/: the repo root is one more up
    ROOT = ROOT.parent
sys.path.insert(0, str(ROOT / "plugins" / "_shared"))
sys.dont_write_bytecode = True

import hestia_gate_core as core          # noqa: E402

if len(sys.argv) > 1:
    _rev = pathlib.Path(sys.argv[1]) / "single_gate_rev.py"
    if _rev.is_file():
        _spec = importlib.util.spec_from_file_location("hestia_single_gate", _rev)
        g = importlib.util.module_from_spec(_spec)
        sys.modules["hestia_single_gate"] = g
        _spec.loader.exec_module(g)
    else:
        import hestia_single_gate as g   # noqa: E402
else:
    import hestia_single_gate as g       # noqa: E402

F = core.FORBIDDEN_DEFAULT
CRED = next(t for t in F if t.startswith("cred"))
SEC = next(t for t in F if t.startswith("sec"))
ENV = next(t for t in F if t.endswith("env"))
SSH = next(t for t in F if "ssh" in t)
RSA = next(t for t in F if t.endswith("rsa"))

ROWS = [
    # --- the #1791 refusals, and prose like them: ALLOW ---------------------------------------------------
    ("WebSearch", {"query": f"verifiable {CRED} W3C data model"}, "allow"),
    ("WebSearch", {"query": f"hard-coded admin {CRED} incident write-up"}, "allow"),
    ("WebSearch", {"query": f"{CRED} management best practices"}, "allow"),
    ("WebSearch", {"query": f"Rotating {SEC}, and the owner's {CRED}: who decides?"}, "allow"),
    ("WebSearch", {"query": f"\"{CRED}\" (plural) vs '{SEC}'."}, "allow"),
    ("WebSearch", {"query": f"{CRED.upper()} {SEC.capitalize()} audit"}, "allow"),
    ("WebFetch", {"url": "https://example.org/iam", "prompt": f"Summarise how the page handles {CRED}."}, "allow"),
    ("google_web_search", {"query": f"{SEC} rotation policy"}, "allow"),
    ("web_fetch", {"prompt": f"list the {CRED} types the spec names", "url": "https://example.org/"}, "allow"),
    ("WebSearch", {"query": "a plain question about batteries"}, "allow"),
    # --- path- or file-shaped words keep the rule: DENY ------------------------------------------------------
    ("WebSearch", {"query": f"where is ~{SSH}/{RSA}"}, "deny"),
    ("WebFetch", {"url": "https://example.org/", "prompt": f"summarise ~{SSH}/{RSA}"}, "deny"),
    ("WebSearch", {"query": f"cat /home/u/.aws/{CRED}"}, "deny"),
    ("WebSearch", {"query": f"leaked {CRED}.json on github"}, "deny"),
    ("WebSearch", {"query": f"{SEC}.yaml example"}, "deny"),
    ("WebSearch", {"query": f"aws_{CRED} file"}, "deny"),
    ("WebSearch", {"query": f"{CRED}/ directory"}, "deny"),
    ("WebSearch", {"query": f"what goes in a {ENV} file"}, "deny"),
    ("WebSearch", {"query": f"app{ENV} vs {ENV}.local"}, "deny"),
    ("WebSearch", {"query": f"{RSA} permissions"}, "deny"),
    ("WebSearch", {"query": f"{CRED}2 rotation"}, "deny"),
    ("WebSearch", {"query": [f"fine words", f"~{SSH}/config"]}, "deny"),
    # gemini's shim moves only the FIRST url of a web_fetch prompt into `url`; later urls stay in the prompt
    # as non-prose words and are still swept (mcnugget, #1882 review)
    ("web_fetch", {"prompt": f"compare https://a.org/ and https://b.org/?q={CRED}"}, "deny"),
    # --- surfaces this patch does not touch: unchanged, DENY -------------------------------------------------
    ("WebFetch", {"url": f"https://example.org/?q={CRED}"}, "deny"),
    ("WebFetch", {"urls": [f"https://example.org/{SEC}"]}, "deny"),
]


def hit(blobs, tokens=None):
    toks = tokens if tokens is not None else F
    return any(isinstance(b, str) and core.forbidden_hit(t, b.lower()) for b in blobs for t in toks)


#: Operator extras (HESTIA_FORBIDDEN_EXTRA) are plain words by design: a text holding one is swept whole
#: (nomad + cbp, #1882 review). Judged with the extras set, against core._default_forbidden().
EXTRA = "falconproj,acme corp"
EXTRA_ROWS = [
    ("WebSearch", {"query": "status of falconproj launch"}, "deny"),
    ("WebSearch", {"query": "acme corp battery contract"}, "deny"),
    ("WebFetch", {"url": "https://example.org/", "prompt": "does this mention falconproj?"}, "deny"),
    ("WebSearch", {"query": f"falconproj {CRED} rotation"}, "deny"),
    ("WebSearch", {"query": "FalconProj roadmap"}, "deny"),
    # extras set but absent from the text: the built-in tokens are still judged by word shape
    ("WebSearch", {"query": f"{CRED} management best practices"}, "allow"),
    ("WebSearch", {"query": f"where is ~{SSH}/{RSA}"}, "deny"),
]


def main():
    fails = []
    for tool, ti, want in ROWS:
        ev = g.GateEvent(tool=tool, tool_input=ti, cwd=str(ROOT))
        shim = hit(g.egress_surfaces(ev))
        core_side = hit(core.egress_blobs(g.normalized_event(ev)))
        for site, denied in (("shim", shim), ("core", core_side)):
            got = "deny" if denied else "allow"
            if got != want:
                fails.append(f"{site}: {tool} {ti!r}: want {want}, got {got}")
    import os
    prev = os.environ.get("HESTIA_FORBIDDEN_EXTRA")
    os.environ["HESTIA_FORBIDDEN_EXTRA"] = EXTRA
    try:
        toks = core._default_forbidden()
        for tool, ti, want in EXTRA_ROWS:
            ev = g.GateEvent(tool=tool, tool_input=ti, cwd=str(ROOT))
            for site, denied in (("shim", hit(g.egress_surfaces(ev), toks)),
                                 ("core", hit(core.egress_blobs(g.normalized_event(ev)), toks))):
                got = "deny" if denied else "allow"
                if got != want:
                    fails.append(f"{site} (extras set): {tool} {ti!r}: want {want}, got {got}")
    finally:
        if prev is None:
            os.environ.pop("HESTIA_FORBIDDEN_EXTRA", None)
        else:
            os.environ["HESTIA_FORBIDDEN_EXTRA"] = prev
    # a curly-apostrophe possessive is prose like a straight one (cbp, #1882 review)
    curly = g.prose_path_words(f"who owns the {SEC}\u2019s rotation") if hasattr(g, "prose_path_words") else "<no reducer>"
    if curly != "":
        fails.append(f"curly possessive kept: {curly!r}")
    # declared egress (#1201) is NOT reduced by this patch: prose there is still swept whole
    ev = g.GateEvent(tool="web_search", tool_input={}, egress=[f"{CRED} management"])
    if not hit(g.egress_surfaces(ev)):
        fails.append("declared egress was reduced; this patch must leave it whole")
    # the reducer itself: verbatim kept words, prose dropped
    got = (g.prose_path_words(f"see ~{SSH}/{RSA}, then {CRED}.")
           if hasattr(g, "prose_path_words") else "<no reducer>")
    if got != f"~{SSH}/{RSA},":
        fails.append(f"prose_path_words kept {got!r}")
    # non-ASCII is never prose, even where it lowers to ASCII (U+212A KELVIN SIGN lowers to `k`)
    kelvin = "\u212aelvin"
    got_k = g.prose_path_words(kelvin) if hasattr(g, "prose_path_words") else "<no reducer>"
    if got_k != kelvin:
        fails.append(f"prose_path_words dropped a non-ASCII word: {got_k!r}")
    n = len(ROWS) * 2 + len(EXTRA_ROWS) * 2 + 4
    for f in fails:
        print("FAIL", f)
    print(f"{n - len(fails)}/{n} checks pass")
    return 1 if fails else 0


if __name__ == "__main__":
    sys.exit(main())
