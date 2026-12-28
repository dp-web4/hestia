#!/usr/bin/env python3
"""Build the held patch for hestia #1791 over the worktree's HEAD, in memory, writing no governed path.

#1791: Gate 1a refused web searches whose query merely contained a forbidden token as an English word
("verifiable <word>", "<word> management"): 7 refusals in one research session on cbp, 12-02, and the same on
nomad, 12-22. A search query or a fetch prompt is natural language handed to a remote service. It opens no
local file, so a token there is a risk only where it is part of a path or a file name. A dictionary word is not.

The change, in `hestia_single_gate.egress_surfaces` only:
  1. A web tool's `prompt` and `query` are reduced to their non-prose words before Gate 1a sweeps them.
     A prose word is ASCII letters with inner hyphens or apostrophes only, after edge punctuation is trimmed
     (a leading dot is NOT trimmed: `.x` stays a dot-file name). Every other word is kept verbatim, so
     `~/a/b`, `name.json`, `a_b`, `.name`, `x/` and anything non-ASCII are swept exactly as before.
  2. `url` / `urls` are untouched (a url is a path), and so is declared egress (#1201) and every
     non-web surface. Content-shape detection (key formats) is a separate follow-up, not in this patch.
Both Gate 1a sites see the change: the shim's `_egress_precheck` and the core's sweep, because
`normalized_event` hands the core the same `egress_surfaces` list.

The hooks-gt copy and the manifests are emitted by HEAD's own tools/hooks_gt.emit_patch with the single-gate
read served from the patched copy. The patch is named by its sha256 and verified: applied in memory to HEAD's
blobs it must reproduce the patched module, the new test and hooks_gt.build()'s tree exactly.

argv: <hestia worktree at the base> <out dir>
Writes: <out>/single_gate_rev.py (neutral name) and <out>/<sha256>.patch.
No forbidden token is spelled in this source.
"""
import difflib
import hashlib
import pathlib
import re
import subprocess
import sys

WT, OUT = (pathlib.Path(a).resolve() for a in sys.argv[1:3])
HERE = pathlib.Path(__file__).resolve().parent
sys.dont_write_bytecode = True
GATE = "plugins/_shared/hestia_single_gate.py"
TEST = "tools/gate_egress_prose_test.py"


def blob(path):
    return subprocess.check_output(["git", "show", "HEAD:" + path], cwd=WT).decode()


def once(text, old, new):
    assert text.count(old) == 1, ("anchor not exactly once", old[:80], text.count(old))
    return text.replace(old, new)


def patch_gate(src):
    src = once(src, '''_WEB_TOOLS = ("webfetch", "websearch", "web_fetch", "google_web_search")
''', '''_WEB_TOOLS = ("webfetch", "websearch", "web_fetch", "google_web_search")

#: A word of PROSE, judged after the edge punctuation is trimmed: ASCII only (tested before lowering), letters, joined only by inner
#: hyphens or apostrophes (hestia #1791). `rotating`, `hard-coded`, `owner's` are prose; `a.json`, `a_b`,
#: `~/x`, `x/`, `.name` (a leading dot is never trimmed), digits and non-ASCII are not, and are swept.
_PROSE_WORD = re.compile(r"[a-z]+(?:['-][a-z]+)*")
#: Punctuation a sentence puts around a word. Leading: quotes and brackets only, so a dot-file stays one.
_PROSE_LEAD = "\\"'`\\u201c\\u201d\\u2018\\u2019([{<"
_PROSE_TAIL = "\\"'`\\u201c\\u201d\\u2018\\u2019)]}>,;:!?."


def prose_path_words(text: str) -> str:
    """The words of natural-language egress Gate 1a must still sweep: every word that is not prose.

    hestia #1791. A web tool's search query or fetch prompt is handed to a remote service and opens no
    local file, so a forbidden token there is a risk only as part of a path or a file name. As an English
    word ("verifiable <token>", "<token> management") it carries no secret, and refusing it left the
    member one route, rephrasing, which the law scores as a recast. Each non-prose word is kept VERBATIM
    (edge punctuation included) and the kept words are joined by single spaces, so the env-file token's
    file-name boundaries read exactly as in the original text."""
    low = text.lower()
    if any(t.lower() in low for t in _operator_extra_tokens()):
        # An operator's extra token (a codename, a client, a private repo) is plain words by design:
        # for it the word IS the egress. Any text holding one is swept whole, exactly as before
        # (nomad + cbp, #1882 review). Only the built-in path tokens are judged by word shape.
        return text
    kept = []
    for word in text.split():
        bare = word.lstrip(_PROSE_LEAD).rstrip(_PROSE_TAIL).replace("\u2019", "'")
        # ASCII is tested BEFORE lowering: U+212A (Kelvin sign) lowers to `k` (mcnugget, #1882 review).
        # A curly apostrophe is read as a straight one first, so `owner\u2019s` is prose like `owner's`.
        if bare and bare.isascii() and _PROSE_WORD.fullmatch(bare.lower()):
            continue
        kept.append(word)
    return " ".join(kept)


def _operator_extra_tokens() -> tuple:
    """The operator's HESTIA_FORBIDDEN_EXTRA tokens: the core's default list minus its built-ins."""
    return core._default_forbidden()[len(core.FORBIDDEN_DEFAULT):]
''')
    src = once(src, '''    if isinstance(event.tool, str) and event.tool.lower() in _WEB_TOOLS:
        for key in ("url", "urls", "prompt", "query"):
            out.extend(_leaves(ti.get(key)))
''', '''    if isinstance(event.tool, str) and event.tool.lower() in _WEB_TOOLS:
        for key in ("url", "urls"):
            out.extend(_leaves(ti.get(key)))
        # A search query and a fetch prompt are natural language: swept by their non-prose words (#1791).
        for key in ("prompt", "query"):
            out.extend(prose_path_words(s) for s in _leaves(ti.get(key)))
''')
    return src


def diff(path, old, new):
    a = old.splitlines(True) if old is not None else []
    b = new.splitlines(True)
    hdr = f"diff --git a/{path} b/{path}\n" + ("new file mode 100755\n" if old is None else "")
    return hdr + "".join(difflib.unified_diff(a, b, "/dev/null" if old is None else f"a/{path}", f"b/{path}"))


def hunks(section):
    out, cur = [], None
    for line in section.splitlines(keepends=True)[1:]:
        if line.startswith("@@ "):
            m = re.match(r"@@ -(\d+)(?:,(\d+))?", line)
            cur = {"start": int(m.group(1)) - 1, "old": [], "new": []}
            out.append(cur)
        elif cur is not None and line[:1] in " +-" and not line.startswith(("--- ", "+++ ")):
            if line[0] in " -":
                cur["old"].append(line[1:])
            if line[0] in " +":
                cur["new"].append(line[1:])
    return out


def strict_apply(old_text, section):
    lines = old_text.splitlines(keepends=True) if old_text is not None else []
    out, pos = [], 0
    for h in hunks(section):
        start = max(h["start"] if h["old"] else h["start"] + 1, 0) if old_text is not None else 0
        out.extend(lines[pos:start])
        assert lines[start:start + len(h["old"])] == h["old"], ("strict", start)
        out.extend(h["new"])
        pos = start + len(h["old"])
    out.extend(lines[pos:])
    return "".join(out)


def sections(text):
    return {sec.splitlines()[0].split(" b/", 1)[1]: sec for sec in text.split("diff --git ")[1:]}


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    gate_new = patch_gate(blob(GATE))
    test_new = (HERE / "gate_egress_prose_rows.py").read_text(encoding="utf-8")
    (OUT / "single_gate_rev.py").write_text(gate_new, encoding="utf-8")

    sys.path.insert(0, str(WT / "tools"))
    import hooks_gt
    assert hooks_gt.check(WT) == [], hooks_gt.check(WT)
    gate_abs = WT / GATE
    real_read = pathlib.Path.read_bytes

    def served(self):
        return gate_new.encode() if self.resolve() == gate_abs else real_read(self)

    pathlib.Path.read_bytes = served
    try:
        gt_out = OUT / "gt.part"
        n = hooks_gt.emit_patch(WT, gt_out)
        tree = hooks_gt.build(WT)
    finally:
        pathlib.Path.read_bytes = real_read
    print(f"hooks_gt emitted {n} files")

    body = diff(GATE, blob(GATE), gate_new) + gt_out.read_text(encoding="utf-8") + diff(TEST, None, test_new)
    gt_out.unlink()
    sha = hashlib.sha256(body.encode()).hexdigest()
    for old in OUT.glob("*.patch"):
        old.rename(OUT / (old.name + ".prev"))
    (OUT / f"{sha}.patch").write_text(body, encoding="utf-8")

    for path, sec in sections(body).items():
        old = None if path == TEST else blob(path)
        got = strict_apply(old, sec)
        want = gate_new if path == GATE else test_new if path == TEST else tree[path].decode()
        assert got == want, f"verify: {path}"
        print(f"  ok  {path}")
    assert hooks_gt.strip_header(tree["hooks-gt/_shared/hestia_single_gate.py"]) == gate_new.encode()
    head = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=WT).decode().strip()
    print(f"base {head}\npatch {OUT / (sha + '.patch')}\nsha256 {sha}")


main()
