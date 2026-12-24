#!/usr/bin/env python3
"""Reconcile every installed member's hestia hooks in that member's OWN harness config.

dp, 2026-09-27 (#1133): "the auto install process is supposed to take care of all this. isn't
there a script? editing files by hand is unacceptable friction for product we're trying to
release generally." There was no script. `deploy/install-members.sh` copies a hook file only
where the harness ALREADY registers it (it derives the target from the registration, never
from `expects.json`'s dest — #315), and the daemon's `install_claude_code` (core/src/
orchestrators.rs) merges exactly one hook for one member. Every other registration was a hand
edit, which is how codex ran 14 days with `witness.py` registered nowhere.

dp, 2026-10-06 (#1237, #1242): "i need the install from git to update properly and automatically
... looking towards release, these frictions are unacceptable to ordinary users." Until then this
script was ADD-ONLY: it never rewrote a command, so a template change (one-gate stage C's
HESTIA_HOME on the gate line) reached no host that was already registered, and the deploy
preflight refused every cycle on CBP, Legion and HUB. THE RULING: THE DEPLOYER OWNS HESTIA'S
REGISTRATION LINES. A line hestia installed is rewritten to the rendered template on every deploy;
a line it did not install is never touched; per-seat customisation goes through the vault's seat
projection, never through a hand edit to a hook line.

HESTIA_HOOKS_ROOT (#1763, slice 3): GATE ENTRY FILES OUT OF THE MEMBER'S REACH. A member's declared
`install.dest` is in its own home, where the account that runs the agent can replace the file. When
the deploying environment sets HESTIA_HOOKS_ROOT (in the system layout, /opt/hestia/hooks, owned by
root), every templated hook renders under `<root>/<member>/` instead. A line already registered at
the declared dest is STILL HESTIA'S and is rewritten to the new target, so a move never leaves two
gates registered. Unset, nothing changes. This script does not put the files there (the root-run
install does), and it never registers a target that is not on disk: a line at the declared dest
STAYS, working, until the file under the root exists. It refuses a root that the account owning
the harness config can modify, and it never creates a directory under the root. It does NOT stop
the account editing its own registration FILE and removing the hook: that needs a settings path
the harness reads and the account cannot write, so this alone does not make a gate unremovable.

For each `plugins/<member>/expects.json` that declares `install.registration` and ships a
`hooks/hooks.json` template:

  1. Is the harness on this host?  Its config DIRECTORY exists (`~/.codex`, `~/.claude`, ...).
     Absent -> skip, said aloud. Never mint a registration for a harness that is not here (#1130).
  2. Render the template. `@HESTIA_PLUGIN_ROOT@/<member>/hooks/<file>` -> `<install.dest>/<file>`
     (the declared dest, which install-members.sh then finds REGISTERED and installs to).
     `@HESTIA_HOME@` -> the deploying environment's HESTIA_HOME, resolved to an ABSOLUTE path;
     unset REFUSES the member — the bootstrap locator has no default, by design (#944), and a
     gate line without it is the #1237 outage. `HESTIA_WORKSPACE=@HESTIA_WORKSPACE@` renders from
     the environment when set and is dropped when not (every hook has a default). Any other
     placeholder left unrendered REFUSES the member.
     `HESTIA_ROLE="${HESTIA_ROLE:-@HESTIA_DEFAULT_ROLE@}"` renders the member's declared
     `install.default_role` as a PASS-THROUGH default (launch context, never config: the vault
     projection cannot carry it, and a launcher that sets HESTIA_ROLE still wins); no declaration
     drops the token. `@HESTIA_PLUGIN_SOURCE@` renders to the plugin directory being deployed.
  3. OWNERSHIP. A registered hook is HESTIA'S when its target (the first absolute-path token of
     its command, the installer's rule) is exactly `<install.dest>/<basename>` for a basename the
     template registers on that event. Nothing else is owned: a hook whose target lies anywhere
     else — even one with the same basename — is FOREIGN and is never rewritten.
  4. RECONCILE, per templated hook (event, basename):
       - missing        -> added (JSON: a new group appended to `hooks.<Event>`; TOML: a new
                           `[[hooks.<Event>]]` + `[[hooks.<Event>.hooks]]` block, or a flat
                           `[[hooks]]` table, under a marker comment). Only once its target file
                           is on disk (else PENDING; install-members.sh plans, installs, then
                           registers, so nothing ever points at a missing file).
       - owned, differs -> rewritten IN PLACE to the rendered value: command, timeout, type,
                           statusMessage (nested/JSON) and the matcher. A matcher lives on a
                           group; when the group also holds hooks that are not this one, the hook
                           is moved to its own group instead, so no foreign hook's matcher moves.
       - owned, equal   -> nothing. A second run is a byte-identical no-op.
       - owned, twice   -> reduced to one owned entry (the one already on the template's matcher,
                           else the first); the others are removed.
       - foreign only   -> left exactly as it is, and reported: FOREIGN when its matcher covers
                           the template's, NARROW when it does not (exit 8), SHORT when its
                           timeout is below the template's (exit 10), INERT when it carries an
                           env override no gate reads since stage C.
     Each rewrite is reported old -> new.
  5. Validate before anything stands. JSON is written structurally and must reload. TOML is
     text-edited line by line (comments, alignment and every byte the reconcile does not own are
     kept), and the edit is PROVED before it is written: the edited text is re-parsed (tomllib on
     3.11+, else this script's strict line grammar) and must equal the reconcile applied to the
     parsed original — every foreign hook and every non-hooks key unchanged. A config this script
     cannot verify is REFUSED (exit 7), never guessed at. A file that fails to parse after the
     write is restored to what this run read (exit 6): a broken hook table disables every hook,
     gate included, which is worse than the gap.
  6. `install.registration.ensure` (optional): lines a harness needs for hooks to fire at all —
     codex's `[features] codex_hooks = true`. Added only when the key is absent.

THE TIMEOUT IS THE GATE'S BOUND (one-gate stage C): every seat's gate reads the timeout its harness
registered and decides inside it. The reconcile sets an owned hook's timeout to the template's
value in both directions; `--raise-timeouts` is kept as an accepted no-op alias.

    DRY_RUN=1        print what would change (each rewrite old -> new), write nothing
    --plan           machine-readable rows for install-members.sh: member<TAB>basename<TAB>target
                     for every templated hook whose file must be installed before it registers
    --plugins DIR    read plugin dirs from DIR; default: this checkout's plugins/
    --home DIR       treat DIR as the home directory; default: ~
    --member NAME    only this member (the plugin directory name)
    --raise-timeouts accepted, does nothing more (the reconcile covers it)

The renderer is shared: `deploy/from-main/gate-preflight.py` loads this file and probes each
candidate gate under `reconciled_commands()` — the registration this install WILL write — not the
one currently on disk (which the install is about to rewrite).

`--remove --member MEMBER [--owned-target ABSOLUTE_PATH ...]` is the inverse act. It drops only
the named, exactly matching targets, or, when none are named, every line this member owns that is
registered now (its rendered targets and any legacy target a HESTIA_HOOKS_ROOT move left), using
the same structural edit and TOML proof. A named target set that is stale refuses before any write. Register and
remove writers share one advisory lock per config; before committing, the writer re-reads the source
bytes under that lock and refuses rather than overwrite an intervening edit. That guarantee covers
cooperating writers only: an external editor can still write after the re-read, so an uncertain
registrar outcome must be reconciled from a fresh inventory and config bytes. A real write gets a
unique `.hestia-unregister.*` backup of the exact bytes this run read, never the older
`.pre-register.bak`. `--json` returns the outcome for the daemon's witnessed ungovern act.

RETIREMENT (#1874). A member whose expects.json carries `"retired": {date, replaced_by, reason, ref}`
is never planned or registered; a reconcile run UNWIRES any line of it still registered (the
`--remove` path: owned lines, lock, re-read, backup), reports UNGOVERNED when its binary is still on
PATH and NOT-WIRED when `replaced_by` is not wired, and on the run that unwired it retires the id
locally (HESTIA_OPERATOR_KEY set) or prints the exact `hestia member retire` command. See the
retirement section below.

Exit: 0 clean; 6 a write failed validation and was restored; 7 refused (an unrendered placeholder,
HESTIA_HOME unset, or a config that cannot be verified; that member skipped, others proceed);
8 a FOREIGN registration is narrower than the template; 9 pending; 10 a FOREIGN registration's
timeout is below the template's.
"""
from __future__ import annotations

import copy
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import time

try:
    import fcntl
except ImportError:
    fcntl = None
try:
    import msvcrt
except ImportError:
    msvcrt = None

HERE = os.path.dirname(os.path.abspath(__file__))
REPO_ROOT = os.path.dirname(HERE)
MARK = "# hestia: registered by deploy/register-members.py"
_PLACEHOLDER = re.compile(r"@[A-Z_]+@")
FORCE_LINE_SCAN = False   # tests set this to exercise the fallback reader on a host with tomllib
ENV = os.environ
#: The characters a rendered HESTIA_HOME may hold: it lands unquoted on a shell command line (and
#: install-members.sh writes the same value into a sourced ~/.profile, with the same allowlist).
_SAFE_PATH = re.compile(r"^/[A-Za-z0-9/._+@,:-]*$")
DELETE = object()         # a field the reconcile removes


class Unrendered(Exception):
    pass


class TomlUnsupported(Exception):
    """The reader met TOML it cannot verify. The registrar refuses to certify or edit anything."""


class Unlocatable(Exception):
    """A TOML edit could not be placed on, or proved against, the text. Nothing is written."""


def log(msg: str) -> None:
    print(msg, flush=True)


# ---------------------------------------------------------------- rendering --------------
def hestia_home_value(env=None) -> str:
    """The bootstrap locator as it will be written onto a hook line: the deploying environment's
    HESTIA_HOME, resolved to an absolute path. Unset refuses -- there is no default, by design
    (#944); a gate line rendered without it is exactly the #1237/#1242 outage."""
    env = ENV if env is None else env
    raw = env.get("HESTIA_HOME")
    if not raw:
        raise Unrendered("@HESTIA_HOME@: HESTIA_HOME is not set in the deploying environment; "
                         "the bootstrap locator has no default, by design (#944)")
    path = os.path.realpath(os.path.expanduser(raw))
    if not _SAFE_PATH.match(path):
        raise Unrendered(f"@HESTIA_HOME@: HESTIA_HOME resolves to {path!r}, which carries characters "
                         "this registrar will not write onto a shell command line (allowed: letters, "
                         "digits and / . _ + @ , : -)")
    return path


def hooks_root_value(env=None):
    """HESTIA_HOOKS_ROOT, when the deploying environment sets it: a directory the member's account
    cannot write (in the system layout, /opt/hestia/hooks; #1763 slice 3). A member's hooks then
    render under `<root>/<member>` and not under its declared `install.dest`, which sits in the
    account's own home where the account can replace the file. Unset: None, and nothing changes.
    Same grammar as HESTIA_HOME, because it lands on the same shell line."""
    env = ENV if env is None else env
    raw = env.get("HESTIA_HOOKS_ROOT")
    if not raw:
        return None
    if not os.path.isabs(raw):
        raise Unrendered(f"HESTIA_HOOKS_ROOT is {raw!r}; it must be an absolute path")
    # NOT realpath (#1763 slice 2): in the system layout the root is a link the root install step
    # flips per release (/opt/hestia/hooks -> hooks.builds/<build>). Resolving it here would pin
    # every registration to one build's directory, and the next release would leave them pointing
    # at a pruned one. The stable name is what a registration carries; what it resolves to is
    # still checked, in `hooks_root_unprotected`.
    path = os.path.normpath(raw)
    if not _SAFE_PATH.match(path):
        raise Unrendered(f"HESTIA_HOOKS_ROOT resolves to {path!r}, which carries characters this "
                         "registrar will not write onto a shell command line (allowed: letters, "
                         "digits and / . _ + @ , : -)")
    return path


def _account_can_modify(path: str, account_uid: int) -> bool:
    """Can the member's account change `path`? By ownership and mode bits: it owns it, or the path
    is group- or other-writable, or (when this process IS that account) the kernel says it may
    write. ACLs granted to OTHER accounts are not read here; the root-run install owns that."""
    # A link the account owns is one it can repoint (#1763 slice 2: the root may be a link).
    if os.path.islink(path) and os.lstat(path).st_uid == account_uid:
        return True
    st = os.stat(path)
    if st.st_uid == account_uid or st.st_mode & 0o022:
        return True
    return account_uid == os.geteuid() and os.access(path, os.W_OK)


def hooks_root_unprotected(root: str, dest: str, targets, account_uid: int) -> list[str]:
    """Every existing path, from the root's parent down to the gate files, that the member's
    account can modify. Empty means the root does what it is for. A directory the account can
    write is one it can rename a gate out of, so each ancestor counts, not only the file.
    When a path does not exist yet, its nearest existing ancestor answers for it: whoever can
    write there can create it."""
    real = os.path.realpath(root)
    # The root may be a link (slice 2 flips it per release): the link, the directory it holds and
    # the directory THAT sits in all count, since writing any of them redirects every gate.
    want = [os.path.dirname(root), root, os.path.dirname(real), real, dest, *[t for t in targets if t]]
    probe = []
    for p in want:
        q = p
        while q and not os.path.lexists(q) and os.path.dirname(q) != q:
            q = os.path.dirname(q)
        if q and q not in probe:
            probe.append(q)
    return [p for p in probe if _account_can_modify(p, account_uid)]


#: A member's declared default launch role (install.default_role): it lands inside a double-quoted
#: `${HESTIA_ROLE:-...}` on a shell line, so it is held to the role grammar.
_ROLE = re.compile(r"^role:[A-Za-z0-9._:-]+$")
_ROLE_TOKEN = re.compile(r'\bHESTIA_ROLE="\$\{HESTIA_ROLE:-@HESTIA_DEFAULT_ROLE@\}"\s+')


def render_command(cmd: str, member: str, dest: str, env=None, *, default_role=None,
                   source=None) -> str:
    """Render one template command.

    `@HESTIA_DEFAULT_ROLE@` sits inside a PASS-THROUGH, `HESTIA_ROLE="${HESTIA_ROLE:-@HESTIA_DEFAULT_ROLE@}"`:
    HESTIA_ROLE is launch context, never config -- the seat loader refuses it from the vault
    projection (plugins/kimi/hooks/pre_tool_use.py: "HESTIA_ROLE (launch context, never config)"),
    so the hook line is the only place a default can live, and a launcher that knows better (a
    watcher unit, a mesh fire exporting mesh-worker) still overrides it. The default is the member's
    own declaration, `install.default_role`; a member that declares none gets the whole token
    dropped, and the daemon's default (role:constellation:member) applies, as it does today.
    The rendered `${VAR:-default}` is shell text the harness expands, not a placeholder.

    `@HESTIA_PLUGIN_SOURCE@` is the absolute plugin directory being deployed (where files the
    installer does not copy, such as `instance/identity.seed.json`, live)."""
    env = ENV if env is None else env
    cmd = cmd.replace(f"@HESTIA_PLUGIN_ROOT@/{member}/hooks/", dest.rstrip("/") + "/")
    if "@HESTIA_HOME@" in cmd:
        cmd = cmd.replace("@HESTIA_HOME@", hestia_home_value(env))
    if "@HESTIA_DEFAULT_ROLE@" in cmd:
        if default_role is None:
            cmd = _ROLE_TOKEN.sub("", cmd)
        elif isinstance(default_role, str) and _ROLE.match(default_role):
            cmd = cmd.replace("@HESTIA_DEFAULT_ROLE@", default_role)
        else:
            raise Unrendered(f"@HESTIA_DEFAULT_ROLE@: install.default_role {default_role!r} is not a role "
                             "(role:<letters, digits, . _ : ->)")
    if "@HESTIA_PLUGIN_SOURCE@" in cmd:
        src = os.path.realpath(source) if source else None
        if not src or not _SAFE_PATH.match(src):
            raise Unrendered(f"@HESTIA_PLUGIN_SOURCE@: no plugin source directory to render ({src!r})")
        cmd = cmd.replace("@HESTIA_PLUGIN_SOURCE@", src)
    ws = env.get("HESTIA_WORKSPACE")
    if "@HESTIA_WORKSPACE@" in cmd:
        if ws:
            cmd = cmd.replace("@HESTIA_WORKSPACE@", ws)
        else:
            cmd = re.sub(r"\bHESTIA_WORKSPACE=@HESTIA_WORKSPACE@\s+", "", cmd)
    if _PLACEHOLDER.search(cmd):
        raise Unrendered(cmd)
    return cmd


#: Shell separators that can be written flush against a path: `witness.py; printf '{}'`.
#: A whitespace split leaves them ON the token (#1815): antigravity's witness line made the
#: target `witness.py;`, a file that never exists, so the witness was planned under one name,
#: installed under none, and PENDING on every deploy. install-members.sh's reader strips the
#: same set; the two must agree or a registered hook's file is never refreshed.
_SHELL_TAIL = ";&|"


def target_basename(cmd: str) -> str | None:
    """The installer's rule: the target is the token that is an absolute path."""
    p = target_path(cmd)
    return os.path.basename(p) if p else None


def target_path(cmd: str) -> str | None:
    """The installer's rule, the whole path: the first token that is an absolute path, with any
    shell separator written flush against it (`/x/witness.py;`) dropped."""
    for tok in cmd.split():
        if tok.startswith("/"):
            return tok.rstrip(_SHELL_TAIL)
    return None


def rendered_groups(template: dict, member: str, dest: str, env=None, *, default_role=None,
                    source=None) -> dict[str, list[dict]]:
    """{event: [{matcher?, hooks:[{type, command, statusMessage?, timeout?}]}]} with commands
    rendered. Raises Unrendered."""
    hooks = template.get("hooks", template)
    out: dict[str, list[dict]] = {}
    for event, groups in hooks.items():
        if not isinstance(groups, list):
            continue
        for g in groups:
            if not isinstance(g, dict):
                continue
            ng = {k: v for k, v in g.items() if k != "hooks"}
            ng["hooks"] = []
            for h in g.get("hooks") or []:
                if not isinstance(h, dict) or not isinstance(h.get("command"), str):
                    continue
                nh = dict(h)
                nh["command"] = render_command(h["command"], member, dest, env,
                                               default_role=default_role, source=source)
                ng["hooks"].append(nh)
            if ng["hooks"]:
                out.setdefault(event, []).append(ng)
    return out


class Desired:
    """One templated hook: `group` is the template group's keys (matcher, ...) without `hooks`;
    `hook` the rendered template hook."""
    def __init__(self, event: str, base: str, target, group: dict, hook: dict):
        self.event, self.base, self.target, self.group, self.hook = event, base, target, group, hook
        #: Where this hook sat under the member's declared dest, when HESTIA_HOOKS_ROOT moved it.
        #: A line registered THERE is still hestia's: it is rewritten to the new target, so a move
        #: never leaves a second gate registered beside the first.
        self.legacy_target = None

    @property
    def matcher(self):
        return self.group.get("matcher")


def desired_hooks(groups: dict) -> list[Desired]:
    out, seen = [], set()
    for event, gs in groups.items():
        for g in gs:
            for h in g["hooks"]:
                b = target_basename(h["command"]) or ""
                if (event, b) in seen:
                    raise Unrendered(f"the template registers {event}/{b} twice; ownership is keyed by "
                                     "(event, basename), so this template cannot be reconciled")
                seen.add((event, b))
                out.append(Desired(event, b, target_path(h["command"]),
                                   {k: v for k, v in g.items() if k != "hooks"}, h))
    return out


# ---------------------------------------------------------------- reading ----------------
ALL_MATCHERS = (None, "", "*", ".*", ".+")
UNPARSED = object()   # a matcher the reader could not decode: covers NOTHING


def covers(have, want) -> bool:
    """Does an existing registration's matcher cover what the template's matcher asks for?
    A template matcher that matches every tool (absent, "", "*", ".*") is covered only by an
    existing matcher that also matches every tool; a specific one is covered by itself or by an
    all-tools matcher (#1142 review)."""
    if have is UNPARSED:
        return False                      # never certify a gate whose matcher could not be read
    if have in ALL_MATCHERS:
        return True
    if want in ALL_MATCHERS:
        return False
    return have == want


# The strict line grammar (the fallback reader, and the proof of an edit on a host without tomllib).
# Keys: bare or quoted. Headers: [a.b] / [[a.b]] with bare or quoted segments. Values: one basic or
# literal string, an integer, or a boolean. Each line may end in a comment.
_KEY = r"""(?:[A-Za-z0-9_-]+|"(?:[^"\\]|\\.)*"|'[^']*')"""
_KEYPATH = rf"{_KEY}(?:\s*\.\s*{_KEY})*"
_HEADER = re.compile(rf"""^\s*(\[\[|\[)\s*({_KEYPATH})\s*(\]\]|\])\s*(?:#.*)?$""")
_ASSIGN = re.compile(rf"""^\s*({_KEYPATH})\s*=\s*(.*?)\s*$""")
_VALUE = re.compile(r"""^(?:"((?:[^"\\]|\\.)*)"|'([^']*)'|([+-]?[0-9_]+)|(true|false))\s*(?:#.*)?$""")
_KEYSEG = re.compile(_KEY)
_TOML_ESCAPES = {"b": "\b", "t": "\t", "n": "\n", "f": "\f", "r": "\r", '"': '"', "\\": "\\"}


def _toml_basic(s: str) -> str:
    r"""Decode a TOML basic-string body EXACTLY (TOML 1.0: \b \t \n \f \r \" \\ \uXXXX \UXXXXXXXX), or raise
    TomlUnsupported. Never return the raw spelling (#1142's fourth review: `"\U0000006datcher"`)."""
    out, i, n = [], 0, len(s)
    while i < n:
        ch = s[i]
        if ch == "\\":
            if i + 1 >= n:
                raise TomlUnsupported("a basic string ends in a lone backslash")
            e = s[i + 1]
            if e in _TOML_ESCAPES:
                out.append(_TOML_ESCAPES[e])
                i += 2
                continue
            if e in ("u", "U"):
                width = 4 if e == "u" else 8
                hexs = s[i + 2:i + 2 + width]
                if len(hexs) != width or not all(c in "0123456789abcdefABCDEF" for c in hexs):
                    raise TomlUnsupported(f"a malformed \\{e} escape in a basic string")
                cp = int(hexs, 16)
                if cp > 0x10FFFF or 0xD800 <= cp <= 0xDFFF:
                    raise TomlUnsupported(f"\\{e}{hexs} is not a Unicode scalar value")
                out.append(chr(cp))
                i += 2 + width
                continue
            raise TomlUnsupported(f"the escape \\{e} is not TOML")
        if ch != "\t" and (ord(ch) < 0x20 or ord(ch) == 0x7F):
            raise TomlUnsupported("a control character inside a basic string")
        out.append(ch)
        i += 1
    return "".join(out)


def _segments(keypath: str) -> list[str]:
    out = []
    for m in _KEYSEG.finditer(keypath):
        k = m.group(0)
        if k.startswith('"'):
            k = _toml_basic(k[1:-1])
        elif k.startswith("'"):
            k = k[1:-1]
        out.append(k)
    return out


def _scan_value(v: re.Match):
    if v.group(1) is not None:
        return _toml_basic(v.group(1))
    if v.group(2) is not None:
        return v.group(2)
    if v.group(3) is not None:
        return int(v.group(3).replace("_", ""))
    return v.group(4) == "true"


def _toml_scan_hooks(text: str, flat: bool = False):
    """The strict reader: the hooks structure in tomllib's shape -- nested: {event: [{matcher?,
    hooks: [{key: value}]}]}; flat: [{event, command, ...}] -- or TomlUnsupported on anything outside
    its grammar that could bear on hooks. It never guesses.

    #1142 third review: `"matcher" = "shell"` (a quoted key) was not recognised and read as all-tools.
    Quoted keys and header segments are read the TOML way; every other form is a refusal."""
    if '"' * 3 in text or "'" * 3 in text:
        raise TomlUnsupported("a multi-line string (it can hide table headers from a line scan)")
    nested: dict[str, list] = {}
    tables: list[dict] = []
    ctx = None                     # None | ("group", event) | ("entry", event) | ("flat",) | ("other",)
    cur: dict | None = None        # the table the keys land in
    for n, line in enumerate(text.splitlines(), 1):
        st = line.strip()
        if not st or st.startswith("#"):
            continue
        h = _HEADER.match(line)
        if h:
            segs = _segments(h.group(2))
            arr = h.group(1) == "[["
            if flat:
                if segs and segs[0] == "hooks":
                    if arr and segs == ["hooks"]:
                        ctx, cur = ("flat",), {}
                        tables.append(cur)
                        continue
                    raise TomlUnsupported(f"line {n}: hooks table form {st!r} in a flat layout")
                ctx, cur = ("other",), None
                continue
            if segs and segs[0] == "hooks" and not arr and len(segs) >= 2 and segs[1] == "state":
                ctx, cur = ("other",), None   # codex's per-hook approval state: defines no hooks
            elif segs and segs[0] == "hooks":
                if arr and len(segs) == 2:
                    ctx, cur = ("group", segs[1]), {}
                    nested.setdefault(segs[1], []).append(cur)
                elif (arr and len(segs) == 3 and segs[2] == "hooks" and ctx and ctx[0] in ("group", "entry")
                      and ctx[1] == segs[1]):
                    ctx = ("entry", segs[1])
                    cur = {}
                    nested[segs[1]][-1].setdefault("hooks", []).append(cur)
                else:
                    raise TomlUnsupported(f"line {n}: hooks table form {st!r}")
            else:
                ctx, cur = ("other",), None
            continue
        if st.startswith("["):
            raise TomlUnsupported(f"line {n}: unparseable table header {st!r}")
        a = _ASSIGN.match(line)
        segs = _segments(a.group(1)) if a else []
        in_hooks = ctx is not None and ctx[0] in ("group", "entry", "flat")
        if not a:
            if in_hooks:
                raise TomlUnsupported(f"line {n}: {st!r}")
            continue                              # an unrelated value spanning lines (a multi-line array)
        if ctx is None and segs and segs[0] == "hooks":
            raise TomlUnsupported(f"line {n}: hooks set by a top-level key {st!r}")
        if not in_hooks:
            continue
        if len(segs) != 1:
            raise TomlUnsupported(f"line {n}: dotted key inside a hooks table {st!r}")
        v = _VALUE.match(a.group(2))
        if v is None:
            raise TomlUnsupported(f"line {n}: value the scan cannot read {st!r}")
        key, val = segs[0], _scan_value(v)
        if key in ("event", "command", "matcher") and not isinstance(val, str):
            raise TomlUnsupported(f"line {n}: non-string {key} {st!r}")
        if key in cur:
            raise TomlUnsupported(f"line {n}: {key} set twice in one table")
        cur[key] = val
    return tables if flat else nested


def toml_hooks(text: str, flat: bool = False):
    """The hooks structure of a TOML config: a structural parse (tomllib) when the host has one,
    otherwise the strict line grammar. Raises TomlUnsupported."""
    if not FORCE_LINE_SCAN:
        try:
            import tomllib  # type: ignore
        except ImportError:
            tomllib = None
        if tomllib is not None:
            try:
                data = tomllib.loads(text)
            except tomllib.TOMLDecodeError as e:
                raise TomlUnsupported(f"not valid TOML ({e})") from e
            hooks = data.get("hooks")
            if flat:
                return [t for t in hooks if isinstance(t, dict)] if isinstance(hooks, list) else []
            return hooks if isinstance(hooks, dict) else {}
    return _toml_scan_hooks(text, flat)


class Reg:
    """One registered hook. `gi`/`hi` index the nested/JSON layout; `ti` the flat one."""
    def __init__(self, event: str, matcher, hook: dict, base, target, gi: int = -1, hi: int = -1,
                 ti: int = -1):
        self.event, self.matcher, self.hook, self.base, self.target = event, matcher, hook, base, target
        self.gi, self.hi, self.ti = gi, hi, ti


def _matcher_of(holder: dict):
    m = holder.get("matcher")
    return m if (m is None or isinstance(m, str)) else UNPARSED


def index_hooks(hooks, flat: bool) -> list[Reg]:
    out: list[Reg] = []
    if flat:
        for ti, t in enumerate(hooks if isinstance(hooks, list) else []):
            if not isinstance(t, dict) or not isinstance(t.get("event"), str):
                continue
            cmd = t.get("command")
            cmd = cmd if isinstance(cmd, str) else ""
            out.append(Reg(t["event"], _matcher_of(t), t, target_basename(cmd), target_path(cmd), ti=ti))
        return out
    for event, gs in (hooks.items() if isinstance(hooks, dict) else []):
        if not isinstance(gs, list):
            continue
        for gi, g in enumerate(gs):
            if not isinstance(g, dict):
                continue
            for hi, h in enumerate(g.get("hooks") or []):
                cmd = h.get("command") if isinstance(h, dict) else None
                if not isinstance(cmd, str):
                    continue
                out.append(Reg(event, _matcher_of(g), h, target_basename(cmd), target_path(cmd), gi=gi, hi=hi))
    return out


def _have(regs: list[Reg]) -> dict[str, dict[str, list]]:
    out: dict[str, dict[str, list]] = {}
    for r in regs:
        if r.base:
            out.setdefault(r.event, {}).setdefault(r.base, []).append(r.matcher)
    return out


def registered_json(path: str) -> dict[str, dict[str, list]]:
    """{event: {target basename: [matcher of each group that registers it]}}."""
    with open(path, encoding="utf-8") as fh:
        data = json.load(fh)
    return _have(index_hooks(data.get("hooks") or {}, False))


def registered_toml(path: str, flat: bool = False) -> dict[str, dict[str, list]]:
    """{event: {target basename: [matcher of each group that registers it]}} -- read structurally
    (tomllib) or by the strict grammar, which refuses rather than reading an unrecognised matcher
    as absent (absent is all-tools)."""
    with open(path, encoding="utf-8", errors="replace") as fh:
        return _have(index_hooks(toml_hooks(fh.read(), flat), flat))


# ---------------------------------------------------------------- reconcile --------------
#: What the reconcile owns on a hook entry. A key outside these on an owned line is left alone.
NESTED_FIELDS = ("type", "command", "statusMessage", "timeout")
FLAT_FIELDS = ("command", "timeout", "matcher")
#: Env overrides on a registered gate command that no gate reads since one-gate stage C.
INERT_GATE_ENV = re.compile(r"\b(HESTIA_PRE_TOTAL_BUDGET_MS|HESTIA_PRE_REQUEST_TIMEOUT_S|"
                            r"HESTIA_[A-Z]+_GATE_MODE)=\S*")


def _is_num(v) -> bool:
    return isinstance(v, (int, float)) and not isinstance(v, bool)


def _flat_matcher(m):
    return None if m in ALL_MATCHERS else m


def _toml_hook(hook: dict) -> dict:
    """The rendered hook as a nested TOML entry holds it (exactly what toml_block writes)."""
    out = {"type": str(hook.get("type", "command")), "command": hook["command"]}
    if isinstance(hook.get("statusMessage"), str):
        out["statusMessage"] = hook["statusMessage"]
    if _is_num(hook.get("timeout")):
        out["timeout"] = int(hook["timeout"])
    return out


def _want_fields(d: Desired, layout: str) -> dict:
    """{field: value or None (absent)} the owned entry must carry."""
    if layout == "flat":
        t = d.hook.get("timeout")
        return {"command": d.hook["command"], "timeout": int(t) if _is_num(t) else None,
                "matcher": _flat_matcher(d.matcher)}
    h = _toml_hook(d.hook) if layout == "toml" else d.hook
    return {f: h.get(f) for f in NESTED_FIELDS}


def _show(v) -> str:
    return "(none)" if v is None else (repr(v) if isinstance(v, str) else str(v))


class Plan:
    def __init__(self):
        self.ops: list = []       # ("set", Reg, {f: v|DELETE}) | ("gmatch", ev, gi, v|DELETE) | ("drop", Reg) | ("add", Desired)
        self.changes: list = []   # (verb, text): verb in add/rewrite/remove
        self.notes: list = []     # "NARROW ..." / "PENDING ..." / ...
        self.planned: list = []   # (base, target) the installer must put on disk
        self.narrow = False
        self.pending = False


def owned_paths(d) -> set:
    """THE ONE OWNERSHIP RULE for a desired hook (review of #1779, Nova): its rendered target and,
    while a HESTIA_HOOKS_ROOT move is pending, the legacy target under its declared dest. Every
    question "is this registered line ours?" (the planner, the witness classification, removal)
    asks this, so a legacy line is never ours in one place and foreign in another."""
    norm = lambda q: os.path.normpath(q) if q else q  # noqa: E731
    return {norm(t) for t in (d.target, d.legacy_target) if t}


def plan_reconcile(desired: list[Desired], regs: list[Reg], hooks, layout: str, *,
                   installed, dry: bool, plan_mode: bool) -> Plan:
    """Decide every op. `layout` in json/toml/flat. `installed(target)` says whether a target file is
    on disk (preflight passes `lambda t: True`: it judges the registration after the install)."""
    P = Plan()
    flat = layout == "flat"
    norm = lambda p: os.path.normpath(p) if p else p  # noqa: E731
    dropped: set[int] = set()
    dropped_at: set[tuple] = set()               # (event, gi, hi) of every dropped duplicate
    moved: set[int] = set()
    regroup: dict[tuple, list] = {}               # (event, gi) -> [(Reg, Desired)] needing a matcher
    sets: list[tuple] = []
    for d in desired:
        same = [r for r in regs if r.event == d.event and r.base == d.base and r.base]
        mine = owned_paths(d) if d.target else set()
        owned = [r for r in same if norm(r.target) in mine]
        foreign = [r for r in same if r not in owned]
        key = f"{d.event}/{d.base}"
        if owned:
            want = _want_fields(d, layout)
            if flat:
                keep = next((r for r in owned if r.hook.get("matcher") == want["matcher"]), owned[0])
            else:
                keep = next((r for r in owned if r.matcher == d.matcher), owned[0])
            if d.legacy_target and not installed(norm(keep.target)):
                # Never keep the line whose file is missing and drop the one that works.
                keep = next((r for r in owned if installed(norm(r.target))), keep)
            for r in owned:
                if r is not keep:
                    dropped.add(id(r))
                    dropped_at.add((r.event, r.gi, r.hi))
                    P.ops.append(("drop", r))
                    P.changes.append(("remove", f"{key}: duplicate owned entry {_show(r.hook.get('command'))}"
                                                f" (kept one; {len(owned)} were registered)"))
            # A MOVE WAITS FOR ITS TARGET (#1779 review, Nova + mcnugget-claude). The kept line is
            # at the legacy dest and the file under HESTIA_HOOKS_ROOT is not installed: rewriting
            # now would repoint the one working gate at a missing file, and a harness that treats
            # a hook that cannot start as non-blocking then runs the act ungoverned. The legacy
            # line stays exactly as it is, and the move happens on the run after the root install.
            if (d.legacy_target and norm(keep.target) == norm(d.legacy_target)
                    and not installed(d.target)):
                if plan_mode:
                    P.planned.append((d.base, d.target))
                else:
                    P.pending = True
                    P.notes.append(f"PENDING {key} stays at {keep.target} (a working gate); the move to "
                                   f"{d.target} waits for the root-run install to put the file there")
                continue
            diff = {f: v for f, v in want.items() if keep.hook.get(f) != v}
            if diff:
                sets.append((keep, d, diff))
            if not flat and keep.matcher != d.matcher:
                regroup.setdefault((d.event, keep.gi), []).append((keep, d))
            if d.target and not installed(d.target):
                if plan_mode:
                    P.planned.append((d.base, d.target))
                elif not dry:
                    P.pending = True
                    P.notes.append(f"PENDING {key} is registered but {d.target} is not installed "
                                   f"(install-members.sh installs it)")
            continue
        if foreign:
            if any(covers(r.matcher if not flat else r.hook.get("matcher"), d.matcher) for r in foreign):
                for r in foreign:
                    P.notes.append(f"FOREIGN {key} is registered at {r.target}, not under the declared "
                                   f"dest ({os.path.dirname(d.target or '')}); not hestia's line, left as it is")
                    want = d.hook.get("timeout")
                    t = r.hook.get("timeout")
                    if _is_num(want) and not (_is_num(t) and t >= want):
                        P.notes.append(f"SHORT {key} is registered with timeout {t!r}, below the template's "
                                       f"{want!r}, on a line hestia does not own: the gate decides inside the "
                                       f"registered value -- raise it, or let the deploy own the line")
                    stray = sorted({m.group(0) for m in INERT_GATE_ENV.finditer(r.hook.get("command") or "")})
                    if stray:
                        P.notes.append(f"INERT {key} command carries {', '.join(stray)}, which no gate reads "
                                       f"since one-gate stage C; remove it from that (foreign) line")
                continue
            P.narrow = True
            ms = [(r.matcher if not flat else r.hook.get("matcher")) for r in foreign]
            P.notes.append(f"NARROW {key} is registered only for matcher "
                           f"{', '.join('<unreadable>' if m is UNPARSED else repr(m) for m in ms)}; "
                           f"the template wants {d.matcher!r} -- a line hestia does not own (target "
                           f"{foreign[0].target}): left as it is, not reported as registered")
            continue
        P.planned.append((d.base, d.target))
        if plan_mode:
            continue
        if not dry and (d.target is None or not installed(d.target)):
            P.pending = True
            P.notes.append(f"PENDING {key} -> {d.target} is not installed yet; not registered "
                           f"(install-members.sh installs it, then registers)")
            continue
        P.ops.append(("add", d))
        P.changes.append(("add", key))

    # Matchers live on groups (nested/JSON). Rewrite a group's matcher in place only when every
    # surviving hook in it is an owned hook wanting that same matcher; otherwise move each owned hook
    # out to its own group, so no foreign hook's matcher ever moves.
    for (event, gi), pairs in regroup.items():
        # EVERY entry of the group counts, whatever its type (Codex review 17401 P2): the index skips
        # entries without a `command` (a `type: prompt` / agent hook), so counting indexed hooks read a
        # group shared with a foreign prompt as wholly owned and moved the prompt's matcher with it.
        entries = (hooks.get(event) or [])[gi].get("hooks") or [] if isinstance(hooks, dict) else []
        surviving = {hi for hi in range(len(entries)) if (event, gi, hi) not in dropped_at}
        wants = {repr(d.matcher) for _r, d in pairs}
        if surviving == {r.hi for r, _d in pairs} and len(wants) == 1:
            m = pairs[0][1].matcher
            P.ops.append(("gmatch", event, gi, DELETE if m is None else m))
            for r, d in pairs:
                P.changes.append(("rewrite", f"{d.event}/{d.base}: matcher {_show(r.matcher if r.matcher is not UNPARSED else '<unreadable>')} -> {_show(m)}"))
        else:
            for r, d in pairs:
                moved.add(id(r))
                P.ops.append(("drop", r))
                P.ops.append(("add", d))
                P.changes.append(("rewrite", f"{d.event}/{d.base}: matcher {_show(r.matcher if r.matcher is not UNPARSED else '<unreadable>')} -> "
                                             f"{_show(d.matcher)} (moved to its own group: its group also holds "
                                             f"hooks that are not this one)"))
    for keep, d, diff in sets:
        if id(keep) in moved:
            old = {f: keep.hook.get(f) for f in diff}
            P.changes.append(("rewrite", f"{d.event}/{d.base}: " + "; ".join(
                f"{f} {_show(old[f])} -> {_show(v)}" for f, v in diff.items())))
            continue
        P.ops.append(("set", keep, {f: (DELETE if v is None else v) for f, v in diff.items()}))
        P.changes.append(("rewrite", f"{d.event}/{d.base}: " + "; ".join(
            f"{f} {_show(keep.hook.get(f))} -> {_show(v)}" for f, v in diff.items())))
    return P


def _new_group(d: Desired, layout: str) -> dict:
    if layout == "json":
        return {**d.group, "hooks": [dict(d.hook)]}
    g = {"matcher": d.matcher} if isinstance(d.matcher, str) else {}
    g["hooks"] = [_toml_hook(d.hook)]
    return g


def _new_flat(d: Desired) -> dict:
    t = {"event": d.event}
    m = _flat_matcher(d.matcher)
    if isinstance(m, str):
        t["matcher"] = m
    t["command"] = d.hook["command"]
    if _is_num(d.hook.get("timeout")):
        t["timeout"] = int(d.hook["timeout"])
    return t


def apply_structural(hooks, ops: list, layout: str):
    """The reconcile applied to the parsed hooks structure (a deep copy). This is the definition the
    TOML text edit is proved against, and the whole edit for JSON."""
    flat = layout == "flat"
    new = copy.deepcopy(hooks) if hooks is not None else ([] if flat else {})
    drops: set = set()
    adds = []
    for op in ops:
        if op[0] == "set":
            _k, r, fields = op
            tgt = new[r.ti] if flat else new[r.event][r.gi]["hooks"][r.hi]
            for f, v in fields.items():
                if v is DELETE:
                    tgt.pop(f, None)
                else:
                    tgt[f] = v
        elif op[0] == "gmatch":
            _k, event, gi, v = op
            if v is DELETE:
                new[event][gi].pop("matcher", None)
            else:
                new[event][gi]["matcher"] = v
        elif op[0] == "drop":
            r = op[1]
            drops.add(r.ti if flat else (r.event, r.gi, r.hi))
        elif op[0] == "add":
            adds.append(op[1])
    if flat:
        new = [t for i, t in enumerate(new) if i not in drops]
        new += [_new_flat(d) for d in adds]
        return new
    for event in list(new):
        gs = new[event]
        if not isinstance(gs, list):
            continue
        if not any(k[0] == event for k in drops):
            continue
        kept_groups = []
        for gi, g in enumerate(gs):
            hs = g.get("hooks")
            if isinstance(hs, list):
                nh = [h for hi, h in enumerate(hs) if (event, gi, hi) not in drops]
                if not nh and len(nh) != len(hs):
                    continue                      # every hook it held was dropped: the group goes too
                if len(nh) != len(hs):
                    g = dict(g, hooks=nh)
            kept_groups.append(g)
        if kept_groups:
            new[event] = kept_groups
        else:
            del new[event]
    for d in adds:
        new.setdefault(d.event, []).append(_new_group(d, layout))
    return new


# ---------------------------------------------------------------- TOML text edit ---------
class Block:
    """`start`: header line index (-1: the top-level block); `end`: one past its last content line
    (trailing blanks/comments excluded); `keys`: single-segment key -> line index."""
    def __init__(self, start: int, end: int, segs, arr: bool):
        self.start, self.end, self.segs, self.arr = start, end, segs, arr
        self.keys: dict = {}


_VALTOK = r"""(?:"(?:[^"\\]|\\.)*"|'[^']*'|[+-]?[0-9_]+|true|false)"""
_KEYLINE = re.compile(rf"""^(\s*{_KEY}\s*=\s*)({_VALTOK})(\s*(?:#.*)?)$""")


def _blocks(lines: list[str]) -> list[Block]:
    """Every table block of a TOML text, with the line of each single-segment key. Lenient about
    content outside hooks tables (multi-line strings and arrays are skipped); the edit made on these
    blocks is PROVED by re-parsing, so a misplaced header can only refuse, never land."""
    blocks = [Block(-1, 0, None, False)]
    in_ml: str | None = None
    depth = 0
    for i, line in enumerate(lines):
        if in_ml:
            if in_ml in line:
                in_ml = None
            blocks[-1].end = i + 1
            continue
        if depth > 0:
            depth += line.count("[") - line.count("]")
            blocks[-1].end = i + 1
            continue
        st = line.strip()
        if not st or st.startswith("#"):
            continue
        h = _HEADER.match(line)
        if h:
            try:
                segs = _segments(h.group(2))
            except TomlUnsupported:
                segs = ["<undecodable>"]
            blocks.append(Block(i, i + 1, segs, h.group(1) == "[["))
            continue
        blocks[-1].end = i + 1
        a = _ASSIGN.match(line)
        if not a:
            continue
        val = a.group(2)
        for q in ('"""', "'''"):
            if val.startswith(q) and val.count(q) == 1:
                in_ml = q
        if val.startswith("[") and not in_ml:
            depth = val.count("[") - val.count("]")
        try:
            ks = _segments(a.group(1))
        except TomlUnsupported:
            continue
        if len(ks) == 1 and ks[0] not in blocks[-1].keys:
            blocks[-1].keys[ks[0]] = i
    return blocks


def _toml_value(v) -> str:
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, int):
        return str(v)
    return _toml_str(str(v))


def _toml_str(s: str) -> str:
    return json.dumps(s)          # a JSON string literal is a valid TOML basic string


def toml_block(member: str, event: str, group: dict, hook: dict) -> str:
    lines = [f"\n{MARK} ({member}) — do not hand-edit; re-run deploy/install-members.sh",
             f"[[hooks.{event}]]"]
    if isinstance(group.get("matcher"), str):
        lines.append(f"matcher = {_toml_str(group['matcher'])}")
    lines += ["", f"[[hooks.{event}.hooks]]",
              f"type = {_toml_str(str(hook.get('type', 'command')))}",
              f"command = {_toml_str(hook['command'])}"]
    if isinstance(hook.get("statusMessage"), str):
        lines.append(f"statusMessage = {_toml_str(hook['statusMessage'])}")
    t = hook.get("timeout")
    if _is_num(t):
        lines.append(f"timeout = {int(t)}")
    return "\n".join(lines) + "\n"


def toml_block_flat(member: str, event: str, hook: dict, group: dict | None = None) -> str:
    """One flat `[[hooks]]` table (kimi's layout, #1149): the event is a key, not the header. A group
    matcher that is not all-tools is carried as a `matcher` key -- dropping it would widen the gate."""
    lines = [f"\n{MARK} ({member}) — do not hand-edit; re-run deploy/install-members.sh",
             "[[hooks]]",
             f"event = {_toml_str(event)}"]
    m = (group or {}).get("matcher")
    if isinstance(m, str) and m not in ALL_MATCHERS:
        lines.append(f"matcher = {_toml_str(m)}")
    lines.append(f"command = {_toml_str(hook['command'])}")
    t = hook.get("timeout")
    if _is_num(t):
        lines.append(f"timeout = {int(t)}")
    return "\n".join(lines) + "\n"


def _locate(blocks: list[Block], hooks, flat: bool):
    """Map the parsed structure onto text blocks: flat -> [Block per table]; nested ->
    {event: [(group Block, [entry Block])]}. Raises Unlocatable when the text and the parse
    disagree on the shape (inline tables, headers the lenient scan misread, ...)."""
    if flat:
        tbls = [b for b in blocks if b.segs == ["hooks"] and b.arr]
        n = len(hooks) if isinstance(hooks, list) else 0
        if len(tbls) != n:
            raise Unlocatable(f"{len(tbls)} [[hooks]] headers in the text, {n} tables parsed")
        return tbls
    out: dict[str, list] = {}
    for b in blocks:
        if not (b.arr and b.segs and b.segs[0] == "hooks"):
            continue
        if len(b.segs) == 2:
            out.setdefault(b.segs[1], []).append((b, []))
        elif len(b.segs) == 3 and b.segs[2] == "hooks" and out.get(b.segs[1]):
            out[b.segs[1]][-1][1].append(b)
        else:
            raise Unlocatable(f"line {b.start + 1}: hooks header the edit cannot place")
    parsed = {e: gs for e, gs in (hooks.items() if isinstance(hooks, dict) else []) if isinstance(gs, list)}
    if set(parsed) != set(out):
        raise Unlocatable(f"events in the text {sorted(out)} differ from the parse {sorted(parsed)}")
    for e, gs in parsed.items():
        if len(gs) != len(out[e]) or any(len((g.get("hooks") or [])) != len(out[e][i][1])
                                         for i, g in enumerate(gs)):
            raise Unlocatable(f"hooks.{e}: the text's groups/entries do not match the parse")
    return out


def _set_fields(lines: list[str], b: Block, fields: dict, repl: dict, ins: dict) -> None:
    for f, v in fields.items():
        at = b.keys.get(f)
        if v is DELETE:
            if at is not None:
                repl[at] = None
            continue
        if at is not None:
            m = _KEYLINE.match(lines[at])
            if not m:
                raise Unlocatable(f"line {at + 1}: `{f} = ...` is not a value the edit can rewrite")
            repl[at] = m.group(1) + _toml_value(v) + m.group(3)
        else:
            after = max([b.start] + list(b.keys.values()))
            ins.setdefault(after, []).append(f"{f} = {_toml_value(v)}")


def _drop_range(lines: list[str], a: int, b: int, repl: dict) -> None:
    """Delete lines [a, b), the marker comment this script wrote directly above them (and the blank
    line it put before that), and -- when what precedes is already a blank line -- the blank lines
    that follow, so a removal leaves the file's spacing as it was."""
    for i in range(a, b):
        repl[i] = None
    first = a
    if a - 1 >= 0 and lines[a - 1].startswith(MARK):
        repl[a - 1] = None
        first = a - 1
        if a - 2 >= 0 and not lines[a - 2].strip():
            repl[a - 2] = None
            first = a - 2
    prev = first - 1
    while prev >= 0 and repl.get(prev, "") is None:
        prev -= 1
    if prev < 0 or not lines[prev].strip():
        j = b
        while j < len(lines) and not lines[j].strip() and j < len(lines) - 1:
            repl[j] = None
            j += 1


def apply_toml_text(text: str, hooks, ops: list, layout: str, member: str) -> str:
    """The reconcile as a line edit of `text`. Every byte no op names is kept."""
    flat = layout == "flat"
    lines = text.split("\n")
    edits = [op for op in ops if op[0] != "add"]
    repl: dict[int, str | None] = {}
    ins: dict[int, list[str]] = {}
    if edits:
        loc = _locate(_blocks(lines), hooks, flat)
        dropped: dict[tuple, set] = {}
        for op in edits:
            if op[0] == "set":
                r = op[1]
                b = loc[r.ti] if flat else loc[r.event][r.gi][1][r.hi]
                _set_fields(lines, b, op[2], repl, ins)
            elif op[0] == "gmatch":
                _k, event, gi, v = op
                _set_fields(lines, loc[event][gi][0], {"matcher": v}, repl, ins)
            elif op[0] == "drop":
                r = op[1]
                if flat:
                    b = loc[r.ti]
                    _drop_range(lines, b.start, b.end, repl)
                    continue
                gb, entries = loc[r.event][r.gi]
                dropped.setdefault((r.event, r.gi), set()).add(r.hi)
        for (event, gi), his in dropped.items():
            gb, entries = loc[event][gi]
            if len(his) == len(entries):          # the group goes with its last hook
                _drop_range(lines, gb.start, max(e.end for e in entries), repl)
            else:
                for hi in his:
                    _drop_range(lines, entries[hi].start, entries[hi].end, repl)
    out: list[str] = []
    for i, ln in enumerate(lines):
        if i in repl:
            if repl[i] is not None:
                out.append(repl[i])
        else:
            out.append(ln)
        out.extend(ins.get(i, []))
    new = "\n".join(out)
    for op in ops:
        if op[0] == "add":
            d = op[1]
            new += toml_block_flat(member, d.event, d.hook, d.group) if flat else \
                toml_block(member, d.event, d.group, d.hook)
    return new


def _norm_hooks(h, flat: bool):
    if flat:
        return h if isinstance(h, list) else []
    return {e: v for e, v in (h.items() if isinstance(h, dict) else []) if isinstance(v, list)}


def verify_toml_edit(old: str, new: str, expected_hooks, flat: bool) -> str | None:
    """PROVE the text edit: the edited text re-parses to exactly the reconcile's structure, and with
    a structural parser every non-hooks key (and the non-list part of `hooks`, codex's approval
    state) is unchanged. -> None when proved, else why not."""
    try:
        got = toml_hooks(new, flat)
    except TomlUnsupported as e:
        return f"the edited text does not parse ({e})"
    if _norm_hooks(got, flat) != _norm_hooks(expected_hooks, flat):
        return "the edited text does not parse to the reconciled hooks"
    if FORCE_LINE_SCAN:
        return None
    try:
        import tomllib  # type: ignore
    except ImportError:
        return None
    a, b = tomllib.loads(old), tomllib.loads(new)
    rest = lambda d: {k: v for k, v in d.items() if k != "hooks"}  # noqa: E731
    if rest(a) != rest(b):
        return "the edit changed a key outside the hooks tables"
    if not flat:
        side = lambda d: {k: v for k, v in (d.get("hooks") or {}).items() if not isinstance(v, list)}  # noqa: E731
        if side(a) != side(b):
            return "the edit changed a non-hook key under [hooks]"
    return None


def toml_ensure(text: str, ensure: list[dict]) -> tuple[str, list[str]]:
    """Add `line` under `[table]` when no `key =` exists anywhere. Insert after an existing
    header; append the table when there is none."""
    added = []
    for e in ensure or []:
        key, line, table = e.get("key"), e.get("line"), e.get("table")
        if not (key and line and table):
            continue
        if re.search(rf"^\s*{re.escape(key)}\s*=", text, re.M):
            continue
        hdr = re.compile(rf"^\s*\[{re.escape(table)}\]\s*$", re.M)
        m = hdr.search(text)
        if m:
            text = text[:m.end()] + "\n" + line + text[m.end():]
        else:
            text = text.rstrip("\n") + f"\n\n[{table}]\n{line}\n"
        added.append(f"[{table}] {line}")
    return text, added


def validate_toml(text: str) -> str | None:
    try:
        import tomllib  # type: ignore
    except ImportError:
        return None                       # no parser here: the strict grammar proved the edit
    try:
        tomllib.loads(text)
        return None
    except Exception as e:                # noqa: BLE001
        return f"{type(e).__name__}: {e}"


# ---------------------------------------------------------------- writing ----------------
def _backup(path: str) -> None:
    bak = path + ".pre-register.bak"
    if not os.path.exists(bak):
        shutil.copy2(path, bak)


def _write_atomic_bytes(path: str, payload: bytes) -> None:
    d = os.path.dirname(path) or "."
    tmp = os.path.join(d, f".{os.path.basename(path)}.register-tmp")
    with open(tmp, "wb") as fh:
        fh.write(payload)
        fh.flush()
        os.fsync(fh.fileno())
    if os.path.exists(path):
        shutil.copymode(path, tmp)
    os.replace(tmp, path)


def _write_atomic(path: str, text: str) -> None:
    """Write `text` to `path` so a crash leaves the old file or the new one, never half of one.
    The temp file takes the original's mode: ~/.codex/config.toml is 0600."""
    _write_atomic_bytes(path, text.encode("utf-8"))


CONFIG_LOCK_TIMEOUT = 5.0


def _unwritable(cfg: str, e: OSError, *, written: bool, shell: str | None = None) -> str:
    """What an OSError around a config write means, said so the caller never has to guess.

    #1761: the hestia daemon runs with ProtectHome=read-only (writable: ~/.hestia only), and its
    "unwire" runs this script as its child. Creating the lock beside ~/.gemini/settings.json raised
    an OSError (read-only file system) that only ConfigLockTimeout was caught around, so the script
    died with a traceback and nothing on stdout, and the daemon reported "no readable result ...
    whether the harness config was edited is NOT known" -- when nothing had been written at all.
    `written` is True only once the new config is on disk (a later read-back or unlock failed)."""
    if written:
        return (f"{cfg}: the new config WAS written, but {type(e).__name__}: {e} followed it "
                "(reading it back or releasing its lock); check the file before anything else")
    where = (" Run it from the operator's own shell instead: " + shell) if shell else ""
    return (f"{cfg} cannot be written by this process ({type(e).__name__}: {e}); nothing was "
            "written. A registrar run inside a sandbox that keeps the home read-only (the hestia "
            "daemon's ProtectHome=read-only, #1761) cannot edit a harness config." + where)


class ConfigLockTimeout(Exception):
    pass


def _read_config_bytes(path: str) -> bytes | None:
    try:
        with open(path, "rb") as fh:
            return fh.read()
    except FileNotFoundError:
        return None


class _ConfigLock:
    """One advisory lock per harness config, shared by every cooperating registrar run."""
    def __init__(self, path: str, timeout: float = CONFIG_LOCK_TIMEOUT):
        self.path = path
        self.timeout = timeout
        self._fh = None

    def __enter__(self):
        if fcntl is None and msvcrt is None:
            raise OSError("config locking is unsupported on this Python")
        self._fh = open(self.path + ".hestia-register.lock", "a+b")
        try:
            if msvcrt is not None and fcntl is None:
                self._fh.seek(0, os.SEEK_END)
                if self._fh.tell() == 0:
                    self._fh.write(b"\0")
                    self._fh.flush()
            deadline = time.monotonic() + self.timeout
            while True:
                try:
                    if fcntl is not None:
                        fcntl.flock(self._fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                    else:
                        self._fh.seek(0)
                        msvcrt.locking(self._fh.fileno(), msvcrt.LK_NBLCK, 1)
                    return self
                except OSError:
                    if time.monotonic() >= deadline:
                        raise ConfigLockTimeout(
                            f"another registrar operation holds the config lock; nothing written")
                    time.sleep(0.05)
        except Exception:
            self._fh.close()
            self._fh = None
            raise

    def __exit__(self, exc_type, exc, tb):
        try:
            if fcntl is not None:
                fcntl.flock(self._fh.fileno(), fcntl.LOCK_UN)
            else:
                self._fh.seek(0)
                msvcrt.locking(self._fh.fileno(), msvcrt.LK_UNLCK, 1)
        finally:
            self._fh.close()
            self._fh = None
        return False


# ---------------------------------------------------------------- one member -------------
class Loaded:
    def __init__(self, cfg, dest, reader, layout, raw, raw_bytes, data, hooks, desired, reg):
        self.cfg, self.dest, self.reader, self.layout = cfg, dest, reader, layout   # layout: json|toml|flat
        self.raw, self.raw_bytes = raw, raw_bytes
        self.data, self.hooks, self.desired, self.reg = data, hooks, desired, reg


def _load(member: str, spec: dict, template: dict, home: str, env=None, source=None, *,
          for_removal: bool = False):
    """-> Loaded, or (verdict, lines) when the member stops here."""
    reg = spec.get("registration") or {}
    segs, reader = reg.get("path") or [], reg.get("reader", "")
    dest = spec.get("dest") or ""
    if not segs or not reader or not dest:
        return "skip", ["declares no install.registration/dest — nothing to render into"]
    cfg = os.path.join(home, *segs)
    cfg_dir = os.path.dirname(cfg)
    if not os.path.isdir(cfg_dir):
        return "skip", [f"{cfg_dir} absent — harness not on this host"]
    dest = os.path.join(home, dest[2:]) if dest.startswith("~/") else os.path.expanduser(dest)
    legacy_dest = None
    try:
        root = hooks_root_value(env)
        if root:
            legacy_dest, dest = dest, os.path.join(root, member)
        groups = rendered_groups(template, member, dest, env, default_role=spec.get("default_role"),
                                 source=source)
        desired = desired_hooks(groups)
        if legacy_dest:
            for d in desired:
                if d.base:
                    d.legacy_target = os.path.join(legacy_dest, d.base)
            # THE ROOT MUST ACTUALLY BE OUT OF REACH (#1779 review). The account is whoever owns
            # this harness's config directory. If that account can modify the root, the member's
            # directory, a gate file or the root's parent, moving the gate there protects nothing
            # and would be reported as protection. Refused, with the paths named. (uid 0 is not
            # checked: nothing on the filesystem is out of root's reach.)
            account_uid = os.stat(cfg_dir).st_uid
            # Not for a removal: taking a line OUT is safe wherever it points, and a host whose
            # root is misconfigured must still be able to unregister.
            if account_uid != 0 and not for_removal:
                bad = hooks_root_unprotected(root, dest, [d.target for d in desired], account_uid)
                if bad:
                    return "refused", [
                        f"HESTIA_HOOKS_ROOT={root} is not out of this account's reach (uid {account_uid} "
                        f"can modify: {', '.join(bad)}); moving the gate there would protect nothing, so "
                        "nothing was changed. The root, its parent, each member directory and each file "
                        "must be owned by root and not group- or other-writable"]
    except Unrendered as e:
        return "refused", [f"template cannot be rendered: {e}"]
    if not groups:
        return "skip", ["template registers no command hooks"]
    if reader not in ("json-hook-commands", "toml-hook-commands"):
        return "skip", [f"unknown registration reader {reader!r} — refusing to guess"]
    layout = "json" if reader == "json-hook-commands" else ("flat" if reg.get("layout") == "flat" else "toml")
    raw, raw_bytes, data, hooks = "", None, None, None
    if os.path.exists(cfg):
        with open(cfg, "rb") as fh:
            raw_bytes = fh.read()
        raw = raw_bytes.decode("utf-8", errors="replace")
    if layout == "json":
        try:
            data = json.loads(raw) if raw.strip() else {}
        except ValueError as e:
            return "failed", [f"{cfg} is not parseable JSON ({e}); refusing to guess"]
        if not isinstance(data, dict):
            return "failed", [f"{cfg} is not a JSON object"]
        hooks = data.get("hooks") if isinstance(data.get("hooks"), dict) else {}
    else:
        try:
            hooks = toml_hooks(raw, layout == "flat")
        except TomlUnsupported as e:
            return "refused", [f"{cfg}: this config cannot be verified ({e}); nothing registered, "
                               f"nothing certified -- fix the file, or, on a host without tomllib, "
                               f"run with Python >= 3.11 or register by hand"]
    L = Loaded(cfg, dest, reader, layout, raw, raw_bytes, data, hooks, desired, reg)
    L.under_hooks_root = bool(legacy_dest)
    return L


class Prepared:
    """A member's registration, fully prepared and PROVED, nothing written: the reconcile planned,
    the edit placed on the text (TOML) or the document (JSON), `ensure` applied, the result parsed
    back and proved. `new` is the config text to write (None: nothing changes); `hooks` the hooks
    structure the config will carry once it is written."""
    def __init__(self, L, P, changes, new, hooks):
        self.L, self.P, self.changes, self.new, self.hooks = L, P, changes, new, hooks


def prepare_member(member: str, spec: dict, template: dict, home: str, *, dry: bool, plan: bool = False,
                   env=None, source=None, installed=os.path.isfile):
    """THE ONE side-effect-free preparation, shared by the installer (register_member) and the deploy
    preflight (reconciled_commands). Codex review 17401 P1: the preflight once ran only the structural
    reconcile and certified a TOML edit the installer then refused to place -- the new gate would run
    under the stale line. Everything that can refuse lives here, so neither caller can certify what
    the other refuses. -> Prepared, or (verdict, lines) when the member stops (skip/refused/failed/plan)."""
    got = _load(member, spec, template, home, env, source=source)
    if not isinstance(got, Loaded):
        return got
    L = got
    flat = L.layout == "flat"
    regs = index_hooks(L.hooks, flat)
    # Current AND legacy (owned_paths): on the first HESTIA_HOOKS_ROOT migration the success witness
    # is still registered at its legacy path. Counting only the new root target read it as FOREIGN,
    # dropped the failure witness and reported UNCOVERED until a second run (review of #1779, Nova).
    post_targets = set().union(*[owned_paths(d) for d in L.desired
                                 if d.event == "PostToolUse" and d.base == "witness.py" and d.target])
    foreign_post = any(r.event == "PostToolUse" and r.base == "witness.py"
                       and os.path.normpath(r.target) not in post_targets for r in regs)
    owned_post = any(r.event == "PostToolUse" and r.base == "witness.py"
                     and os.path.normpath(r.target) in post_targets for r in regs)
    wants_failure = any(d.event == "PostToolUseFailure" and d.base == "witness.py" for d in L.desired)
    has_failure = any(r.event == "PostToolUseFailure" and r.base == "witness.py" for r in regs)
    uncovered_failure = foreign_post and not owned_post and wants_failure and not has_failure
    if uncovered_failure:
        # A foreign witness owns the whole outcome lifecycle. Do not split success and failure
        # across two witnesses by installing Hestia only for failures, but name the uncovered seat.
        L.desired = [d for d in L.desired
                     if not (d.event == "PostToolUseFailure" and d.base == "witness.py")]
    P = plan_reconcile(L.desired, regs, L.hooks, L.layout, installed=installed, dry=dry, plan_mode=plan)
    if uncovered_failure:
        P.notes.append("UNCOVERED PostToolUseFailure/witness.py: the only PostToolUse witness is "
                       "registered outside the declared destination; failure outcomes on this seat "
                       "are not witnessed by hestia")
    if plan:
        return "plan", [f"{b}\t{t}" for b, t in P.planned] + \
            [n for n in P.notes if n.startswith(("NARROW", "PENDING", "UNCOVERED"))]
    changes = [f"{verb} {text}" for verb, text in P.changes]
    if L.layout == "json":
        if not P.ops:
            return Prepared(L, P, changes, None, L.hooks)
        data = copy.deepcopy(L.data)
        data["hooks"] = apply_structural(L.hooks, P.ops, "json")
        new = json.dumps(data, indent=2) + "\n"
        if json.loads(new).get("hooks") != data["hooks"]:
            return "failed", [f"rendered {L.cfg} does not reload to the reconciled hooks; nothing written"] + P.notes
        return Prepared(L, P, changes, new, data["hooks"])
    new = L.raw
    if P.ops:
        expected = apply_structural(L.hooks, P.ops, L.layout)
        try:
            new = apply_toml_text(L.raw, L.hooks, P.ops, L.layout, member)
        except Unlocatable as e:
            return "refused", [f"{L.cfg}: the reconcile cannot be placed on this file's text ({e}); "
                               f"nothing written -- hestia's lines here need a hand repair once"] + P.notes
        why = verify_toml_edit(L.raw, new, expected, flat)
        if why:
            return "refused", [f"{L.cfg}: the edit could not be proved ({why}); nothing written"] + P.notes
    new, ensured = toml_ensure(new, L.reg.get("ensure") or [])
    changes += [f"ensure {e}" for e in ensured]
    if not changes:
        return Prepared(L, P, changes, None, L.hooks)
    err = validate_toml(new)
    if err:
        return "failed", [f"rendered {L.cfg} would not parse ({err}); nothing written"] + P.notes
    try:
        hooks = toml_hooks(new, flat)
    except TomlUnsupported as e:
        return "failed", [f"rendered {L.cfg} cannot be read back ({e}); nothing written"] + P.notes
    return Prepared(L, P, changes, new, hooks)


def reconciled_commands(member_dir: str, home: str, env=None) -> tuple[str, list[str], str]:
    """The hook commands this member's registration will carry AFTER the install (every planned file
    assumed installed, which is what install-members.sh does before it registers), read back from the
    PROVED edit `prepare_member` produces -- the installer's own preparation, so a registration the
    installer would refuse is refused here too. -> (status, commands, reason); status in
    {ok, absent, refused}."""
    member = os.path.basename(os.path.normpath(member_dir))
    expects = os.path.join(member_dir, "expects.json")
    tpl = os.path.join(member_dir, "hooks", "hooks.json")
    try:
        with open(expects, encoding="utf-8") as fh:
            doc = json.load(fh)
        spec = doc.get("install") or {}
    except (OSError, ValueError, AttributeError) as e:
        return "refused", [], f"expects.json unreadable ({type(e).__name__})"
    retired, bad = retirement_of(doc, os.path.dirname(os.path.normpath(member_dir)), member)
    if bad:
        return "refused", [], f"malformed retirement: {bad}"
    if retired:
        # The install unwires a retired member (#1874): there is no gate of it to probe.
        return "absent", [], f"retired {retired['date']} ({retired['ref']}); the install unwires it"
    if not os.path.isfile(tpl):
        return "absent", [], "ships no hooks/hooks.json template"
    try:
        with open(tpl, encoding="utf-8") as fh:
            template = json.load(fh)
    except (OSError, ValueError) as e:
        return "refused", [], f"hooks/hooks.json unreadable ({type(e).__name__})"
    got = prepare_member(member, spec, template, home, dry=False, env=env, source=member_dir,
                         installed=lambda t: True)
    if not isinstance(got, Prepared):
        verdict, lines = got
        return ("absent" if verdict == "skip" else "refused"), [], "; ".join(lines)
    return "ok", [r.hook["command"] for r in index_hooks(got.hooks, got.L.layout == "flat")
                  if isinstance(r.hook.get("command"), str)], ""


def register_member(member: str, spec: dict, template: dict, home: str, dry: bool,
                    plan: bool = False, raise_timeouts: bool = False, env=None,
                    source=None) -> tuple[str, list[str]]:
    """-> (verdict, lines). verdict in {registered, ok, skip, refused, failed, narrow, pending, plan}.
    `lines`: the changes made (or planned: 'base\\ttarget'), each 'add ...' / 'rewrite ...' /
    'remove ...' / 'ensure ...', then any NARROW / PENDING / SHORT / INERT / FOREIGN notes.
    `raise_timeouts` is accepted and ignored: the reconcile sets every owned timeout.
    The preparation is prepare_member()'s; this function only writes what it proved."""
    got = prepare_member(member, spec, template, home, dry=dry, plan=plan, env=env, source=source)
    if not isinstance(got, Prepared):
        return got
    L, P, changes = got.L, got.P, got.changes

    def done(verdict: str, out: list[str]) -> tuple[str, list[str]]:
        # What this script registers points INTO `dest`; install-members.sh refuses a registration
        # whose directory is absent. For a registration THIS script wrote, the directory is ours to
        # make (HUB 2026-09-28, #1153). Made on the `ok` arm too, so a host left that way repairs.
        if getattr(L, "under_hooks_root", False):
            # NEVER created here (#1779 review). Under HESTIA_HOOKS_ROOT this directory must be one
            # the account cannot write; a registrar that could make it would be the proof that it
            # can. The root-run install creates it.
            return verdict, out
        if not dry and verdict in ("ok", "registered") and not os.path.isdir(L.dest):
            os.makedirs(L.dest, exist_ok=True)
            log(f"  made  {member}: {L.dest} — the directory its registration points into")
        return verdict, out

    if got.new is not None and not dry:
        written = False
        try:
            with _ConfigLock(L.cfg):
                if _read_config_bytes(L.cfg) != L.raw_bytes:
                    return "refused", [f"{L.cfg}: changed since the registration was prepared; "
                                       "refusing to overwrite the intervening edit; rerun the "
                                       "registrar"] + P.notes
                if L.raw:
                    _backup(L.cfg)
                _write_atomic(L.cfg, got.new)
                written = True
                if L.layout != "json":
                    with open(L.cfg, encoding="utf-8", errors="replace") as fh:
                        back = fh.read()
                    err = validate_toml(back)
                    if err:
                        # Restore what THIS run read, not `.pre-register.bak` (written once, on
                        # the first run ever). A file that did not exist goes back to not existing.
                        if L.raw_bytes is not None:
                            _write_atomic_bytes(L.cfg, L.raw_bytes)
                        else:
                            os.remove(L.cfg)
                        return "failed", [f"{L.cfg} failed to parse after write ({err}); "
                                          "restored as it was"] + P.notes
        except ConfigLockTimeout as e:
            return "failed", [f"{L.cfg}: {e}"] + P.notes
        except OSError as e:
            return ("failed" if written else "refused"), [_unwritable(L.cfg, e, written=written)] + P.notes
    lines = changes + P.notes
    # #1142 re-review P2: narrow and pending are unfinished work: they outrank a partial registration.
    if P.narrow:
        return "narrow", lines
    if P.pending:
        return "pending", lines
    if changes:
        return done("registered", lines)
    return done("ok", lines)


def prepare_unregistration(member: str, spec: dict, template: dict, home: str, *,
                           owned_targets=None, env=None, source=None):
    got = _load(member, spec, template, home, env, source=source, for_removal=True)
    if not isinstance(got, Loaded):
        return got
    L = got
    flat = L.layout == "flat"
    norm = lambda p: os.path.normpath(p) if p else p  # noqa: E731
    owned = set().union(*[owned_paths(d) for d in L.desired if d.target]) if L.desired else set()
    regs = index_hooks(L.hooks, flat)
    if owned_targets is None:
        # NO LIST NAMED: every line this member owns that is registered now, current or legacy
        # (review of #1779, Nova). The template's targets alone missed a legacy-only registration
        # under HESTIA_HOOKS_ROOT and refused it as stale. An EXPLICIT list keeps the strict
        # stale-inventory check below.
        targets = {norm(r.target) for r in regs if r.target and norm(r.target) in owned}
    else:
        targets = {norm(t) for t in owned_targets if t}
    # OWNERSHIP IS THIS FILE'S RULE, NOT THE CALLER'S WORD. A named target is removable only if it
    # is one this member's template renders under its declared dest (the reconciler's definition
    # of an owned line, point 3 of the header). Without this, `--owned-target` removed whatever
    # path it was handed, and a FOREIGN line was safe only as long as every caller's own notion
    # of "owned" agreed with this one.
    not_owned = sorted(targets - owned)
    if not_owned:
        return "refused", [f"{L.cfg}: not a target this member's template owns under its declared "
                           f"dest ({', '.join(not_owned)}); a FOREIGN line is never removed here, "
                           "so nothing was removed"]
    found = {norm(r.target) for r in regs if r.target}
    missing = sorted(targets - found)
    if missing:
        return "refused", [f"{L.cfg}: the inventory's owned targets are not all registered "
                           f"({', '.join(missing)}); the registration changed since it was read, "
                           "so nothing was removed"]
    P = Plan()
    for r in regs:
        if r.target and norm(r.target) in targets:
            P.ops.append(("drop", r))
            P.changes.append(("remove", f"{r.event}/{r.base}: {r.hook.get('command')}"))
    if not P.ops:
        return Prepared(L, P, [], None, L.hooks)
    if L.layout == "json":
        data = copy.deepcopy(L.data)
        data["hooks"] = apply_structural(L.hooks, P.ops, "json")
        new = json.dumps(data, indent=2) + "\n"
        if json.loads(new) != data:
            return "failed", [f"rendered {L.cfg} does not reload; nothing written"]
        return Prepared(L, P, [f"{verb} {text}" for verb, text in P.changes], new, data["hooks"])
    expected = apply_structural(L.hooks, P.ops, L.layout)
    try:
        new = apply_toml_text(L.raw, L.hooks, P.ops, L.layout, member)
    except Unlocatable as e:
        return "refused", [f"{L.cfg}: the removal cannot be placed on this file's text ({e}); "
                           "nothing written"]
    why = verify_toml_edit(L.raw, new, expected, flat)
    if why:
        return "refused", [f"{L.cfg}: the removal could not be proved ({why}); nothing written"]
    err = validate_toml(new)
    if err:
        return "failed", [f"rendered {L.cfg} would not parse ({err}); nothing written"]
    return Prepared(L, P, [f"{verb} {text}" for verb, text in P.changes], new, expected)


def _backup_unregistration(path: str, raw_bytes: bytes) -> str:
    fd, backup = tempfile.mkstemp(prefix=f".{os.path.basename(path)}.hestia-unregister.",
                                  dir=os.path.dirname(path) or ".")
    try:
        with os.fdopen(fd, "wb") as fh:
            fh.write(raw_bytes)
            fh.flush()
            os.fsync(fh.fileno())
        shutil.copymode(path, backup)
        with open(backup, "rb") as fh:
            if fh.read() != raw_bytes:
                raise OSError("the unregistration backup did not read back exactly")
    except Exception:
        try:
            os.remove(backup)
        except OSError:
            pass
        raise
    return backup


def _commit_unregistration(got: Prepared, dry: bool, *,
                           lock_timeout: float = CONFIG_LOCK_TIMEOUT, shell: str | None = None) -> dict:
    L, P, changes = got.L, got.P, got.changes
    result = {"status": "unregistered" if changes else "ok",
              "hooks_removed": len(P.ops), "changes": changes, "config": L.cfg,
              "backup": None, "error": None}
    if got.new is None or dry:
        return result
    written = False
    try:
        with _ConfigLock(L.cfg, timeout=lock_timeout):
            if _read_config_bytes(L.cfg) != L.raw_bytes:
                result.update(
                    status="refused", hooks_removed=0,
                    error=f"{L.cfg}: changed since the removal was prepared; refusing to "
                          "overwrite the intervening edit; rerun the inventory and ungovern act")
                return result
            try:
                if L.raw_bytes is not None:
                    result["backup"] = _backup_unregistration(L.cfg, L.raw_bytes)
                _write_atomic(L.cfg, got.new)
                written = True
            except (OSError, ValueError) as e:
                result.update(status="failed", hooks_removed=0,
                              error=f"{L.cfg}: the removal was not written ({e})")
                return result
            if L.layout != "json":
                with open(L.cfg, encoding="utf-8", errors="replace") as fh:
                    back = fh.read()
                err = validate_toml(back)
                if err:
                    if L.raw_bytes is not None:
                        _write_atomic_bytes(L.cfg, L.raw_bytes)
                    else:
                        os.remove(L.cfg)
                    result.update(status="failed", hooks_removed=0,
                                  error=f"{L.cfg} failed to parse after write ({err}); "
                                        "restored as it was")
    except ConfigLockTimeout as e:
        result.update(status="failed", hooks_removed=0, error=f"{L.cfg}: {e}")
    except OSError as e:
        # #1761: the lock, the re-read or the read-back. Before the write, nothing changed and this
        # is a refusal; after it, the file changed and the caller must look before trusting it.
        if written:
            result.update(status="failed", error=_unwritable(L.cfg, e, written=True))
        else:
            result.update(status="refused", hooks_removed=0, backup=None,
                          error=_unwritable(L.cfg, e, written=False, shell=shell))
    return result


def unregister_member(member: str, spec: dict, template: dict, home: str, dry: bool, *,
                      owned_targets=None, env=None, source=None) -> dict:
    got = prepare_unregistration(member, spec, template, home, owned_targets=owned_targets,
                                 env=env, source=source)
    if not isinstance(got, Prepared):
        verdict, lines = got
        return {"status": verdict, "hooks_removed": 0, "error": "; ".join(lines)}
    # The same removal, from a shell that can write the home (#1761): what to tell an operator whose
    # sandboxed daemon could not. Without --owned-target it removes every line this member owns that
    # is registered now, current or legacy (owned_paths); with it, exactly the named lines, and a
    # stale name refuses (prepare_unregistration refuses anything not owned).
    hh = (env or ENV).get("HESTIA_HOME")
    shell = " ".join(([f"HESTIA_HOME={shlex.quote(hh)}"] if hh else []) +
                     ["python3", shlex.quote(os.path.abspath(__file__)), "--remove", "--member",
                      shlex.quote(member), "--home", shlex.quote(home)])
    return _commit_unregistration(got, dry, shell=shell)


# ---------------------------------------------------------------- retirement (#1874) -----
# A HARNESS IS RETIRED FLEET-WIDE BY REVIEWED DATA, NOT BY ONE SEAT'S ACT. `plugins/<member>/
# expects.json` may carry `"retired": {"date", "replaced_by", "reason", "ref"}` (and optionally
# `"binary"`, the harness's executable name; default the plugin directory name). The decision lands
# through review on main; every seat's deploy then acts on it for its own host only:
#   * a retired member is never planned, installed or registered;
#   * where its lines are still registered they are UNWIRED through the same removal `--remove`
#     uses (owned lines only, the config lock, the re-read, a `.hestia-unregister.*` backup);
#   * UNGOVERNED is reported when its binary is still on PATH: unwired, it runs with no gate;
#   * NOT-WIRED is reported when `replaced_by` is not wired here (only on a host where the retired
#     harness left a trace, so a host that never ran either is not nagged every cycle);
#   * the first deploy that unwires it retires the member id locally (`hestia member retire`)
#     when HESTIA_OPERATOR_KEY names a key file, and otherwise prints the exact command. Local
#     retirement stays per-seat and reversible (core/src/server/retirement.rs).
# A malformed `retired` block REFUSES the member (exit 7): neither registered nor unwired.
# Removing the block reinstates the member at the next deploy; plugins/<member> is never deleted.
_RETIRED_FIELDS = ("date", "reason", "ref")
_DATE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
_BINARY = re.compile(r"^[A-Za-z0-9._+-]+$")


def retirement_of(doc, plugins: str, member: str):
    """-> (retired, refusal). (None, None): not retired. (dict, None): retired and well formed.
    (None, str): the block is malformed, and the member must be refused, not guessed at."""
    if not isinstance(doc, dict) or "retired" not in doc:
        return None, None
    r = doc.get("retired")
    if not isinstance(r, dict):
        return None, "`retired` is not an object {date, replaced_by, reason, ref}"
    for k in _RETIRED_FIELDS:
        if not isinstance(r.get(k), str) or not r[k].strip():
            return None, f"`retired.{k}` is missing or empty"
    if not _DATE.match(r["date"]):
        return None, f"`retired.date` {r['date']!r} is not YYYY-MM-DD"
    rb = r.get("replaced_by")
    if rb is not None:
        if not isinstance(rb, str) or not _BINARY.match(rb) or rb.startswith(".") or rb == member:
            return None, f"`retired.replaced_by` {rb!r} does not name another member"
        try:
            with open(os.path.join(plugins, rb, "expects.json"), encoding="utf-8") as fh:
                other = json.load(fh)
        except (OSError, ValueError):
            return None, f"`retired.replaced_by` names {rb!r}, which has no readable plugins/{rb}/expects.json"
        if isinstance(other, dict) and "retired" in other:
            return None, f"`retired.replaced_by` names {rb!r}, which is itself retired"
    b = r.get("binary")
    if b is not None and (not isinstance(b, str) or not _BINARY.match(b)):
        return None, f"`retired.binary` {b!r} is not a bare executable name"
    return r, None


def retired_binary(member: str, retired: dict, env=None):
    """The retired harness's executable on PATH, or None. shutil.which finds files only, never a
    shell builtin (agent-inventory rule 1)."""
    env = ENV if env is None else env
    return shutil.which(retired.get("binary") or member, path=env.get("PATH"))


def member_wired(member: str, plugins: str, home: str, env=None) -> tuple[bool, str]:
    """Is `member`'s gate registered here, at a target hestia owns, with the file on disk?
    -> (wired, the target or why not)."""
    d = os.path.join(plugins, member)
    try:
        with open(os.path.join(d, "expects.json"), encoding="utf-8") as fh:
            spec = json.load(fh).get("install") or {}
        with open(os.path.join(d, "hooks", "hooks.json"), encoding="utf-8") as fh:
            template = json.load(fh)
    except (OSError, ValueError, AttributeError) as e:
        return False, f"its manifest or template is unreadable ({type(e).__name__})"
    got = _load(member, spec, template, home, env, source=d, for_removal=True)
    if not isinstance(got, Loaded):
        return False, "; ".join(got[1])
    owned = set().union(*[owned_paths(x) for x in got.desired if x.target]) if got.desired else set()
    entry = os.path.basename(((spec.get("gate_probe") or {}).get("entry")) or "")
    for r in index_hooks(got.hooks, got.layout == "flat"):
        if r.target and os.path.normpath(r.target) in owned and (not entry or r.base == entry):
            if os.path.isfile(r.target):
                return True, r.target
            return False, f"its gate is registered at {r.target}, which is not on disk"
    return False, f"no hestia gate ({entry or 'owned hook'}) is registered in {got.cfg}"


def retire_command(member_id: str, retired: dict, key: str = "<operator key>") -> list[str]:
    """The local retirement, as argv. `hestia member` takes --key on the parent AND the subcommand
    (measured on nomad 2026-12-23), so it is given on both."""
    return ["hestia", "member", "--key", key, "retire", "--key", key,
            "--reason", f"harness retired fleet-wide {retired['date']}: {retired['reason']}",
            "--ref", retired["ref"], member_id]


def retire_locally(member_id: str, retired: dict, env=None) -> list[str]:
    """Retire the member id in THIS seat's daemon, once, on the deploy that unwired it. Only with an
    operator key the environment already names (HESTIA_OPERATOR_KEY, the CLI's own variable) and a
    `hestia` on PATH; otherwise the exact command is printed. Never fails the deploy."""
    env = ENV if env is None else env
    key = env.get("HESTIA_OPERATOR_KEY") or ""
    exe = shutil.which("hestia", path=env.get("PATH"))
    if not key or not os.path.isfile(key) or not exe:
        why = ("no operator key (HESTIA_OPERATOR_KEY unset or not a file)" if not key or not os.path.isfile(key)
               else "no `hestia` on PATH")
        return [f"RETIRE-ID {member_id}: not retired locally: {why}. As the operator, run: "
                + " ".join(shlex.quote(a) for a in retire_command(member_id, retired))]
    argv = retire_command(member_id, retired, key)
    argv[0] = exe
    try:
        p = subprocess.run(argv, capture_output=True, text=True, timeout=60, env=dict(env))
        ok, said = p.returncode == 0, (p.stdout + p.stderr).strip().replace("\n", " ")[:400]
    except (OSError, ValueError) as e:
        ok, said = False, f"{type(e).__name__}: {e}"
    except Exception as e:  # noqa: BLE001 -- a timeout or anything else must not fail the deploy
        ok, said = False, f"{type(e).__name__}: {e}"
    if ok:
        return [f"RETIRED-ID {member_id}: retired locally ({said})"]
    shown = " ".join(shlex.quote(a) for a in retire_command(member_id, retired))
    return [f"RETIRE-ID {member_id}: the local retirement did not go through ({said}). As the "
            f"operator, run: {shown} (add --confirm-active if the daemon names recent acts)"]


def handle_retired(member: str, retired: dict, spec: dict, template, home: str, dry: bool,
                   plugins: str, env=None) -> tuple[int, list[str]]:
    """The deploy's whole act for one retired member. -> (rc, lines). Never registers anything."""
    env = ENV if env is None else env
    rb = retired.get("replaced_by")
    head = f"retired {retired['date']} ({retired['ref']})" + (f", replaced by {rb}" if rb else "")
    out: list[str] = []
    rc = 0
    trace = False
    if template is None:
        out.append(f"RETIRED {member} — {head}; it ships no hooks template, so any registration of "
                   "it here is a hand edit to remove by hand")
    else:
        result = unregister_member(member, spec, template, home, dry, source=os.path.join(plugins, member),
                                   env=env)
        st = result.get("status")
        if st == "unregistered":
            trace = True
            for c in result.get("changes") or []:
                out.append(f"  {'would ' if dry else ''}{c}")
            out.append(f"UNWIRED {member} — {head}; {'would remove' if dry else 'removed'} "
                       f"{result.get('hooks_removed', 0)} owned hook(s) from {result.get('config')}"
                       + (f"; backup {result['backup']}" if result.get("backup") else ""))
            if not dry:
                out += retire_locally(spec.get("member") or member, retired, env)
        elif st == "ok":
            trace = True   # its config is here, so the harness was on this host at some point
            out.append(f"RETIRED {member} — {head}; not wired here, nothing to unwire")
        elif st == "skip":
            out.append(f"RETIRED {member} — {head}; {result.get('error') or 'harness not on this host'}")
        else:
            rc = 6 if st == "failed" else 7
            out.append(f"{'FAILED' if st == 'failed' else 'REFUSED'} {member} — {head}, but it could not "
                       f"be unwired: {result.get('error')}")
    exe = retired_binary(member, retired, env)
    if exe:
        trace = True
        out.append(f"UNGOVERNED {member}: the retired harness's binary is still on PATH at {exe}, and "
                   "with its hooks unwired it runs with NO hestia gate. Uninstall it"
                   + (f" and use {rb}" if rb else "")
                   + f", or reinstate the member (drop `retired` from plugins/{member}/expects.json)")
    if rb and trace:
        wired, why = member_wired(rb, plugins, home, env)
        if not wired:
            out.append(f"NOT-WIRED {rb}: {member} is retired in favour of {rb}, which is not wired on "
                       f"this host ({why}){' as of this dry run' if dry else ''}. Install {rb} and "
                       "re-run deploy/install-members.sh")
    return rc, out


# ---------------------------------------------------------------- main -------------------
_VERB ={"add": "REGISTERED", "rewrite": "REWROTE", "remove": "REMOVED", "ensure": "REGISTERED"}
_NOTES = ("NARROW ", "PENDING ", "SHORT ", "INERT ", "FOREIGN ", "UNCOVERED ")


def main(argv: list[str]) -> int:
    plugins = os.path.join(REPO_ROOT, "plugins")
    home = os.path.expanduser("~")
    global FORCE_LINE_SCAN
    only = None
    plan = False
    remove = False
    machine = False
    owned_targets = []
    # --raise-timeouts: an accepted no-op alias since the reconcile (dp 2026-10-06) sets every owned
    # timeout to the template's value.
    argv = [a for a in argv if a != "--raise-timeouts"]
    if "--toml-line-scan" in argv:
        FORCE_LINE_SCAN = True
        argv = [a for a in argv if a != "--toml-line-scan"]
    it = iter(argv)
    for a in it:
        if a == "--plugins":
            plugins = next(it)
        elif a == "--home":
            home = next(it)
        elif a == "--member":
            only = next(it)
        elif a == "--plan":
            plan = True
        elif a == "--remove":
            remove = True
        elif a == "--json":
            machine = True
        elif a == "--owned-target":
            owned_targets.append(next(it))
        elif a in ("-h", "--help"):
            print(__doc__)
            return 0
    dry = ENV.get("DRY_RUN") == "1"
    if remove and not only:
        print("register-members: --remove requires --member", file=sys.stderr)
        return 2
    if (machine or owned_targets) and not remove:
        print("register-members: --json and --owned-target require --remove", file=sys.stderr)
        return 2
    rc = 0
    acted = False
    retired_later = []
    if not plan and not (remove and machine):
        log(f"register-members: plugins={plugins} home={home}{' DRY RUN' if dry else ''}")
    for member in sorted(os.listdir(plugins)):
        if only and member != only:
            continue
        expects = os.path.join(plugins, member, "expects.json")
        tpl = os.path.join(plugins, member, "hooks", "hooks.json")
        if not os.path.isfile(expects):
            continue
        try:
            with open(expects, encoding="utf-8") as fh:
                doc = json.load(fh)
            spec = doc.get("install") or {}
        except (ValueError, AttributeError):
            log(f"  skip  {member} — expects.json unparseable")
            continue
        retired, bad = retirement_of(doc, plugins, member)
        if bad:
            # Neither registered nor unwired: a retirement that cannot be read is not guessed at.
            if not plan and not (remove and machine):
                log(f"  REFUSED {member} — malformed retirement in expects.json: {bad}")
            if not remove:
                rc = rc or 7
                continue
        if retired and not remove:
            # Never planned and never registered (#1874). The unwire runs after every other member,
            # so the replacement's state is the one this run leaves.
            if not plan:
                retired_later.append((member, retired, spec,
                                      json.load(open(tpl, encoding="utf-8")) if os.path.isfile(tpl) else None))
            continue
        if not os.path.isfile(tpl):
            if spec.get("registration") and not plan:
                log(f"  skip  {member} — declares a registration but ships no hooks/hooks.json "
                    "template; its registration stays a hand edit until it does")
            continue
        with open(tpl, encoding="utf-8") as fh:
            template = json.load(fh)
        if remove:
            acted = True
            try:
                result = unregister_member(member, spec, template, home, dry,
                                           owned_targets=owned_targets or None,
                                           source=os.path.join(plugins, member))
            except Exception as e:  # noqa: BLE001 -- the caller must get an answer, never EOF (#1761)
                result = {"status": "failed", "hooks_removed": 0,
                          "error": f"the registrar raised {type(e).__name__}: {e}; whether the "
                                   "harness config was edited is NOT known -- read it before anything else"}
            result.update(member=member, dry_run=dry)
            if machine:
                print(json.dumps(result))
            else:
                for line in result.get("changes") or []:
                    log(f"  {'would ' if dry else ''}{line}")
                if result.get("error"):
                    log(f"  {result['status'].upper()} {member}: {result['error']}")
                else:
                    log(f"  {result['status'].upper()} {member}: "
                        f"{result['hooks_removed']} owned hook(s) removed"
                        + (f"; backup {result['backup']}" if result.get("backup") else ""))
            if result["status"] in ("failed",):
                rc = 6
            elif result["status"] not in ("ok", "unregistered"):
                rc = rc or 7
            continue
        verdict, lines = register_member(member, spec, template, home, dry, plan=plan,
                                         source=os.path.join(plugins, member))
        if plan:
            # machine-readable, for install-members.sh: member<TAB>basename<TAB>absolute target
            for ln in lines:
                if "\t" in ln and not ln.startswith(("NARROW", "PENDING")):
                    print(f"{member}\t{ln}", flush=True)
            continue
        changes = [ln for ln in lines if not ln.startswith(_NOTES)]
        notes = [ln for ln in lines if ln.startswith(_NOTES)]
        if verdict in ("registered", "narrow", "pending", "ok"):
            for c in changes:
                verb, text = c.split(" ", 1)
                if dry:
                    log(f"  would {member}: would {verb} {text}")
                else:
                    log(f"  {_VERB.get(verb, verb.upper())} {member}: {c if verb == 'ensure' else text}")
            for n in notes:
                log(f"  {n.split(' ', 1)[0]} {member}: {n.split(' ', 1)[1]}")
            if verdict == "ok" and any(n.startswith("UNCOVERED ") for n in notes):
                log(f"  partial {member} — templated hooks are registered, but failure coverage is not")
            elif verdict == "ok":
                log(f"  ok    {member} — every templated hook is registered as the template renders it")
            # the exit code comes from the NOTES, not the headline verdict
            if any(n.startswith("NARROW ") for n in notes):
                rc = rc or 8
            if any(n.startswith("PENDING ") for n in notes):
                rc = rc or 9
            if any(n.startswith("SHORT ") for n in notes):
                rc = rc or 10
        elif verdict == "skip":
            log(f"  skip  {member} — {'; '.join(lines)}")
        elif verdict == "refused":
            log(f"  REFUSED {member} — {'; '.join(lines)}")
            rc = rc or 7
        else:
            log(f"  FAILED {member} — {'; '.join(lines)}")
            rc = 6
    for member, retired, spec, template in retired_later:
        r_rc, lines = handle_retired(member, retired, spec, template, home, dry, plugins)
        for ln in lines:
            log(f"  {ln}")
        if r_rc == 6:
            rc = 6
        elif r_rc:
            rc = rc or r_rc
    if remove and not acted:
        if machine:
            print(json.dumps({"status": "refused", "member": only, "hooks_removed": 0,
                              "error": "member has no readable expects.json and hooks template"}))
        else:
            log(f"  REFUSED {only} — member has no readable expects.json and hooks template")
        return 2
    return rc


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
