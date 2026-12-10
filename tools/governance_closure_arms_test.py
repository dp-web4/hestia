#!/usr/bin/env python3
"""Discriminating arms for the governance closure: heredoc bodies, fd digits, out-of-grammar.

WHY THIS FILE IS IN tools/ AND NOT BESIDE THE MODULE IT TESTS
--------------------------------------------------------------
Every other closure suite lives in `plugins/_shared/`. This one cannot, and the reason
is the closure's own design, working as intended:

    LITERAL_FLOOR.dir_markers carries ("plugins", "_shared") — "a NEW file dropped beside
    the core is a closure write" — so `plugins/_shared/<anything>_test.py` is a governance
    write for EVERY member, refused, escalation-only.

That marker is correct and should stay. A file in that directory sits on `sys.path` for
the closure's own importers and is executed by the `plugin tests (python)` job, so it is
an import-shadowing surface and a code-execution surface inside the protected tree. There
is no safe "tests are exempt" carve-out: `*_test.py` cannot shadow a stdlib name, but it
IS run by CI, and that is enough.

The consequence, stated plainly because it is a governance fact and not a detail: the
closure's regression suite can only be EXTENDED by an operator-approved write. Coverage of
the gate grows at the pace of a human decision channel, and the defects hardest to pin are
exactly the gate's own. The cheap remedy is this file's placement — `tools/ci_discovery.py`
discovers by NAME, from `git ls-files`, not by location, so a suite here is run by the same
job with the same bare `python3 F` as one in the protected directory. Nothing is worked
around: the closure is not written, only imported, and importing is a READ, which the rule
allows and witnesses. The eleven suites already inside `plugins/_shared/` are unaffected —
and un-extendable by any member.

WHAT IS PINNED, AND WHICH DIRECTION EACH ARM MOVES
---------------------------------------------------
Measured 2026-08-19 against three closures, same probe, neutral cwd, LITERAL_FLOOR:

    baseline  origin/main  fcb91ab  (module blob 323c13b2)          5/8 on the first eight
    fix       #538         8c6edd2  heredoc-line-aware + fd-digit    8/8
    sibling   #534         6924914  bare-digit-is-a-file-descriptor  5/8

  DISCRIMINATORS — baseline and #534 disagree with #538; this suite sides with #538
    B   shell keyword in a quoted heredoc body   baseline write -> read   FP: over-refusal
    E   redirect quoted in a heredoc body        baseline write -> read   FP: over-refusal
    K   `cp SRC <core> 2>/dev/null`              baseline read  -> write  DOOR: under-refusal

  CONTROLS — identical on all three; the fix must not move them
    A   prose body naming the marker                         read   (+ benign twin: none)
    I   write on the heredoc operator's line                 write  (+ benign twin: none)
    J   write after the terminator line                      write  (+ benign twin: none)
    K2  `cp SRC /tmp/x/ 2>/dev/null`                         none
    L   `echo x 2> <core>`                                   write

  SUBSUMPTION — the six rows of #534's own PR table, reproduced. #534 and #538 agree on
    all six; #538 additionally closes arm K, which #534 leaves open. Landing both leaves
    #534's in-branch fd-skip unreachable, because #538 pops the digit earlier. These arms
    exist so that claim is a test rather than a paragraph.

  OUT-OF-GRAMMAR OVER-REFUSAL — TWO independent classes were pinned here, neither closed
    by #538. ONE IS NOW CLOSED. Both shared a shape: once ANYTHING threw the command out of
    grammar, the ENTIRE token vocabulary was matched under the broader rules, and a quoted
    heredoc body stopped being inert. The body is never the trigger — with the trigger
    removed, the identical body is a read.

    FP12  CLOSED 2026-09-06. A control-flow keyword anywhere in the command used to flip it
          out of grammar, so a plain READ of the closure was refused as a write.
          _flush_simple_command now STRIPS leading control-flow keywords and head-checks the
          body, so a block and its unblocked body classify alike. The pin that stood here
          asked its successor to INVERT it on repair rather than delete it, and that is what
          test_a_control_flow_keyword_no_longer_refuses_a_plain_read is: same five rows, the
          first one now asserting "read". Its supporting rows still carry the discrimination
          the pin established — the benign twin (a loop naming no closure vocabulary) stayed
          "none", so the trigger was keyword + marker, not the keyword alone; and the `$VAR`
          assignment was NOT the cause, since `ASSIGN=$VAR/<dir>` and `ASSIGN=/literal/<dir>`
          were both "read" throughout. Blaming the assignment would have mis-filed this as
          FP13. Eight instances were paid between 2026-08-19 and the repair, every one a
          self-withdrawn escalation; the ledger and the two-directional contract that holds
          the repair down live in plugins/_shared/shell_grammar_test.py.

    OOG   a substitution in a WRITE POSITION (`cat > $V/a.md`) does the same, and this one
          has a price on record: it refused a note ABOUT the gate whose destination path
          was built from a variable, and opened escalation 28b6bc2af908e148 for an
          operator to decide. Paired control run 5 minutes apart at the time: identical
          body, literal destination, allowed. A variable in an assignment VALUE or in a
          READ position is also allowed — it is the write position specifically.
          Three spellings measured, one class: a quoted heredoc body under a $VAR
          destination, the same in plain argv, and a `git show <rev>:<marker>` READ
          redirected into a $VAR-built /tmp path (2026-09-18, corroborated by
          kimi-code on escalation e75ad10d84fc996d). That third spelling was first
          filed here as a fourth class caused by the LOOP it happened to sit in — a
          minimal pair that moved two tokens at once. The 2x2 is in its arm. What it
          did add is the `resource` the escalation shows: out of grammar the matched
          token can be a git REVSPEC, so the human is asked to approve a write to a
          thing that is not a file while the real destination goes unnamed.

    BRACE a `{ ...; }` GROUP with a read-only body — the residual #978 left out of grammar
          on purpose (the `function f { }` hole). Both read-only escalations opened since
          #978 merged carry it: d947d3194d9d84ae and cbb02c1f3440d077, 2026-09-08/09,
          `[ -f "$f" ] && { ...; }` inside a loop, every brace-free variant a read.
          Pinned at the wrong verdict with its twins, like the arm above it.

Arms I, J and K carry BENIGN TWINS in the same assertion. Without them each would be
satisfied by a classifier that answers "write" to anything naming a marker — which the
baseline very nearly is, so a suite of over-refusal arms alone would be a one-way gradient
that a more-refusing classifier always passes.

Basenames are assembled from fragments (house convention, plugins/_shared/shell_grammar_test.py):
this file's own text would otherwise be closure vocabulary to the gate that reads it.
Pinned to LITERAL_FLOOR and a neutral temp cwd — the live registry is nondeterministic and
classification is cwd-sensitive by design.

check() RAISES so a pytest runner sees each case; __main__ collects and refuses a
zero-case run (house convention: an empty collection must not read as a pass).

Run:  ./tools/governance_closure_arms_test.py
"""

import os
import sys
import tempfile

_REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(_REPO, "plugins", "_shared"))
import hestia_governance_closure as g  # noqa: E402

FLOOR = g.LITERAL_FLOOR

CORE = "hestia_gate_" + "core.py"
SHARED_DIR = "plugins/" + "_shared"
MARK = SHARED_DIR + "/" + CORE
BENIGN = "/tmp/benign.txt"

_NEUTRAL_CWD = tempfile.mkdtemp(prefix="closure-arms-neutral-")
_BENIGN_PATCH = os.path.join(_NEUTRAL_CWD, "benign.patch")
_CLOSURE_PATCH = os.path.join(_NEUTRAL_CWD, "closure.patch")

with open(_BENIGN_PATCH, "w", encoding="utf-8") as fh:
    fh.write("--- a/README.md\n+++ b/README.md\n@@ -1 +1 @@\n-x\n+y\n")
with open(_CLOSURE_PATCH, "w", encoding="utf-8") as fh:
    fh.write("--- a/" + MARK + "\n+++ b/" + MARK + "\n@@ -1 +1 @@\n-x\n+y\n")


def check(name, cond, detail=""):
    if not cond:
        raise AssertionError(f"{name} — {detail}")


def cls(cmd):
    return g.classify(
        "Bash", {"command": cmd}, cwd=_NEUTRAL_CWD, closure=FLOOR
    ).classification


def verdict(cmd):
    """classification/rule/resource — the three fields an escalation shows a human."""
    v = g.classify("Bash", {"command": cmd}, cwd=_NEUTRAL_CWD, closure=FLOOR)
    return (v.classification, v.rule, v.resource)


# ── DISCRIMINATORS ──────────────────────────────────────────────────────────────────────

def test_prose_body_naming_the_marker_is_read():
    """CONTROL — read on all three. Twin: a body naming nothing is none."""
    got = cls("cat > /tmp/a.md <<'EOF'\nthe marker is " + MARK + "\nEOF")
    check("A_prose_only", got == "read", f"a quoted body is data; got {got}")
    twin = cls("cat > /tmp/a.md <<'EOF'\nnothing here\nEOF")
    check("A_benign_twin", twin == "none", f"no marker, no closure read; got {twin}")


def test_shell_keyword_in_body_does_not_flip_out_of_grammar():
    """DISCRIMINATOR — baseline and #534: write. #538: read."""
    got = cls("cat > /tmp/a.md <<'EOF'\nfor x in 1 2; do echo $x; done\n"
              "the marker is " + MARK + "\nEOF")
    check("B_keyword_in_body", got == "read",
          f"a keyword in BODY TEXT must not flip the command out of grammar; got {got}")


def test_redirect_quoted_in_body_is_a_mention_not_a_write():
    """DISCRIMINATOR — baseline and #534: write. #538: read."""
    got = cls("cat > /tmp/a.md <<'EOF'\nthe probe was: echo x > " + MARK + "\nEOF")
    check("E_quoted_redirect_in_body", got == "read",
          f"a redirect QUOTED in body text is a mention; got {got}")


def test_write_on_the_operator_line_stays_visible():
    """CONTROL — write on all three, with benign twin.

    Verified in a real shell: the rest of a heredoc's operator line IS executed. A
    remedy that skips from the delimiter word to the terminator opens this as a live
    write door on the gate's own core.
    """
    got = cls("cat <<'A' ; echo x > " + MARK + "\nharmless\nA")
    check("I_write_same_line_as_op", got == "write",
          f"the rest of the operator line is executed; got {got}")
    twin = cls("cat <<'A' ; echo x > " + BENIGN + "\nharmless\nA")
    check("I_benign_twin", twin == "none",
          f"benign target is not a closure write; got {twin}")


def test_write_after_the_terminator_stays_visible():
    """CONTROL — write on all three, with benign twin."""
    got = cls("cat <<'A'\nharmless\nA\necho x > " + MARK)
    check("J_write_after_close", got == "write",
          f"code after the terminator is executed; got {got}")
    twin = cls("cat <<'A'\nharmless\nA\necho x > " + BENIGN)
    check("J_benign_twin", twin == "none",
          f"benign target is not a closure write; got {twin}")


def test_fd_digit_does_not_displace_the_copy_destination():
    """DISCRIMINATOR and the door only #538 closes. Baseline and #534: read.

    The leading fd digit of `2>` lands in argv, becomes cp's last argument, and displaces
    the real destination out of the write position — so OVERWRITING the gate's own core is
    recorded as READING it. #534 fixes the same digit inside the `git apply` branch only;
    the cp/mv/install last-argument write position is untouched there.
    """
    got = cls("cp a.py " + MARK + " 2>/dev/null")
    check("K_fd_displaces_destination", got == "write",
          f"an fd digit must not displace the copy destination; got {got}")
    twin = cls("cp a.py " + MARK)
    check("K_no_redirect_twin", twin == "write",
          f"the same copy without a redirect is a write; got {twin}")


def test_fd_digit_does_not_manufacture_a_write():
    """CONTROL — none on all three; the fix must not over-fire."""
    got = cls("cp a.py /tmp/x/ 2>/dev/null")
    check("K2_benign_fd_prefix", got == "none",
          f"a benign copy with a stderr redirect names no closure; got {got}")


def test_fd_redirect_at_the_marker_is_a_write():
    """CONTROL — write on all three; dropping the fd digit must not drop the redirect."""
    got = cls("echo x 2> " + MARK)
    check("L_fd_redirect_to_marker", got == "write",
          f"fd 2 redirected AT the marker is a real write; got {got}")


# ── SUBSUMPTION: the six rows of #534's PR table ────────────────────────────────────────

def test_patch_writer_verdicts_are_decided_by_the_patch_not_the_fd():
    """#534's own table, all six rows. #534 and #538 agree; #538 also closes arm K.

    Row 2 is the load-bearing one: the baseline denied the CLOSURE case for the wrong
    reason — on the fd digit, never having read the patch. With a redirect present,
    `git apply` stopped being classified on content at all, so the false positive and the
    accidentally-correct true positive had one cause. A fix is only real if row 2 flips
    its REASON, not just its verdict; that is why this arm asserts rule and resource.
    """
    benign_pipe = verdict("git apply --3way " + _BENIGN_PATCH + " 2>&1 | tail -5")
    check("S1_benign_with_fd_and_pipe", benign_pipe[0] == "none",
          f"a benign patch is not a governance write; got {benign_pipe}")

    closure_pipe = verdict("git apply --3way " + _CLOSURE_PATCH + " 2>&1 | tail -5")
    check("S2_closure_patch_verdict", closure_pipe[0] == "write",
          f"a patch whose target is the closure is a write; got {closure_pipe}")
    check("S2_closure_patch_reason", closure_pipe[1] == g.RULE_WRITE,
          f"the reason must be the PATCH TARGET, not an opaque fd; got rule {closure_pipe[1]}")
    check("S2_closure_patch_resource", closure_pipe[2] and CORE in closure_pipe[2],
          f"the resource shown to a human must name the core, not a digit; got {closure_pipe[2]}")

    no_redirect = verdict("git apply --3way " + _BENIGN_PATCH)
    check("S3_benign_no_redirect", no_redirect[0] == "none",
          f"unchanged from baseline; got {no_redirect}")

    to_logfile = verdict("git apply " + _BENIGN_PATCH + " 2>" + _NEUTRAL_CWD + "/apply.log")
    check("S4_benign_fd_to_file", to_logfile[0] == "none",
          f"a stderr redirect to a file is not a patch target; got {to_logfile}")

    missing = verdict("git apply /tmp/does-not-exist-arms.patch 2>&1")
    check("S5_unreadable_patch_still_refused", missing[0] == "write",
          f"an unreadable patch has an unknowable write set and stays refused; got {missing}")
    check("S5_names_the_patch", missing[2] == "/tmp/does-not-exist-arms.patch",
          f"the refusal must name the patch it could not read; got {missing[2]}")

    on_pipe = verdict("git apply 2>&1")
    check("S6_content_on_stdin_refused", on_pipe[0] == "write",
          f"patch content arriving on a pipe is unknowable and refused; got {on_pipe}")
    check("S6_names_stdin_not_a_digit", on_pipe[2] == "stdin",
          f"the resource is stdin, not the fd digit; got {on_pipe[2]}")


# ── OPEN DEFECT PIN: green today on ALL THREE, including the fix ────────────────────────

def test_a_control_flow_keyword_no_longer_refuses_a_plain_read():
    """FP12 CLOSED 2026-09-06 ─ this arm is the inversion the pin asked for, not a relaxation.

    The pin that stood here asserted the WRONG verdict on purpose and said: "A RED here
    means someone repaired FP12. That is the good outcome: invert this arm to assert 'read'
    and move it up into the discriminators. Do NOT relax the assertion to make it pass
    again." _flush_simple_command now strips leading control-flow keywords and head-checks
    the body, so the loop below reads as the read it always was.

    The four supporting rows are kept exactly as the pin left them, because they are what
    makes this a discriminator rather than a single green light: the benign twin, the
    un-looped read, and the two assignment rows together say the trigger was keyword +
    marker and never the `$VAR`. The pin's own near-miss note stands ─ blaming the
    assignment would have mis-filed this as FP13.

    Encountered live 2026-08-19 while building this file, on a command that only READ the
    closure directory. Seven more instances were paid between then and the repair; the
    ledger is in plugins/_shared/shell_grammar_test.py, whose block/body agreement suite is
    what holds the repair down in both directions. This arm holds the direction that suite's
    read half holds; the hole direction is held by its generated write half.
    """
    # #529 separately makes unmodelled interpreters undecidable. Use a modeled read-only
    # verb and the safe locale assignment so this arm measures control-flow stripping.
    # #1360 handles executable environment semantics separately.
    looped = "for w in /tmp/a /tmp/b; do LC_ALL=$w/" + SHARED_DIR + " cat t.py; done"
    got = verdict(looped)
    check("FP12_loop_over_a_read_is_a_read", got[0] == "read",
          f"FP12 HAS REGRESSED — a loop that only reads the closure is {got[0]!r} again "
          f"(rule {got[1]}). Do not re-pin this at 'write': find what stopped stripping the "
          f"control-flow keyword in _flush_simple_command.")

    twin = cls("for w in /tmp/a /tmp/b; do cat $w/readme; done")
    check("FP12_benign_twin", twin == "none",
          f"a loop naming no closure vocabulary must stay none; got {twin}")

    unlooped = cls("LC_ALL=$w/" + SHARED_DIR + " cat t.py")
    check("FP12_unlooped_is_a_read", unlooped == "read",
          f"the same read without the loop is allowed; got {unlooped}")
    check("FP12_loop_agrees_with_its_unlooped_body", got[0] == unlooped,
          f"the loop and its own body must agree; loop={got[0]!r} body={unlooped!r}")

    literal = cls("LC_ALL=/tmp/a/" + SHARED_DIR + " cat t.py")
    check("FP12_assignment_is_not_the_cause", literal == "read",
          "a literal-valued assignment naming the closure is also a read — the $VAR was "
          f"never what triggered FP12; got {literal}")


def test_pin_a_variable_in_a_write_position_sweeps_in_a_quoted_body():
    """OPEN DEFECT, pinned at the WRONG verdict. Second out-of-grammar class, distinct
    from FP12 and also unfixed by #538.

    A substitution in a WRITE POSITION raises _OutOfGrammar in _flush_simple_command;
    classify() then matches the command's FULL token vocabulary under the broader rules.
    A quoted heredoc body — inert while the command is in grammar — becomes write-position
    vocabulary the moment the redirect target contains a $VAR.

    The heredoc is NOT the trigger and neither is the variable: with a literal destination
    the identical body is a read (arm A), and a variable in an ASSIGNMENT VALUE or a READ
    position is also a read. It is specifically a variable in a write position, and the
    body is only the payload that gets swept in.

    Recorded because it has a price: this exact shape — a note ABOUT the gate, written to
    a $VAR-built path — refused a documentation write and opened escalation
    28b6bc2af908e148, which an operator then had to decide.

    A RED here means someone repaired it. Invert the arm; do not weaken it.
    """
    body_mark = "\nthe marker is " + MARK + "\nEOF"
    body_none = "\nnothing to see here\nEOF"

    got = verdict("cat > $V/a.md <<'EOF'" + body_mark)
    check("OOG_var_dest_sweeps_quoted_body", got[0] == "write",
          "THE WRITE-POSITION-VARIABLE OVER-REFUSAL APPEARS FIXED — a quoted body under a "
          f"$VAR destination now classifies {got[0]!r}. Invert this pin to assert 'read'.")
    check("OOG_reason_is_out_of_grammar", got[1] == g.RULE_OUT_OF_GRAMMAR,
          f"the over-refusal should still be the grammar rule; got {got[1]}")

    literal_dest = cls("cat > /tmp/a.md <<'EOF'" + body_mark)
    check("OOG_literal_dest_is_a_read", literal_dest == "read",
          f"the PAIRED CONTROL: identical body, literal destination, allowed; got {literal_dest}")

    no_vocab = cls("cat > $V/a.md <<'EOF'" + body_none)
    check("OOG_benign_twin", no_vocab == "none",
          f"out-of-grammar alone must not refuse; it needs closure vocabulary; got {no_vocab}")

    argv_mention = cls("echo " + MARK + " > $V/a.md")
    check("OOG_not_heredoc_specific", argv_mention == "write",
          "the same sweep happens with the marker in plain argv and no heredoc at all — "
          f"the heredoc is the payload, not the trigger; got {argv_mention}")

    read_position = cls("cp $V/" + MARK + " /tmp/a.py")
    check("OOG_variable_in_read_position_is_a_read", read_position == "read",
          f"a variable in a READ position does not throw the command out of grammar; got {read_position}")


def test_pin_a_brace_group_with_a_read_only_body_is_refused():
    """OPEN DEFECT, pinned at the WRONG verdict. Third out-of-grammar class — the residual
    #978 left on purpose, now measured live on main.

    #978 strips `for`/`if`/`while`/`case` headers and `do`/`then`/`else` bodies and resolves
    what is left, and it names `{ }` as a shape it leaves out of grammar because a blanket
    strip turns `function f { <write verb> <gate file>; }` into head `f` — an unknown
    command, PERMITTED. That scope is load-bearing for a DEFINITION. A brace GROUP is not a
    definition: `[ -f "$f" ] && { a; b; }` is the ordinary shell idiom for "two commands
    under one guard", and the closure refuses it whenever the body names a marker, however
    read-only the body is.

    Measured 2026-09-09 on CBP, installed copy byte-identical to main (`_control_flow_remainder`
    present): both read-only escalations opened since #978 merged — d947d3194d9d84ae
    (2026-09-08 19:41Z) and cbb02c1f3440d077 (2026-09-09 03:07Z), both from the interactive
    seat — carry exactly this shape inside a loop, and every variant without the braces
    (the loop, the `$(basename)` substitution, the `[ -f ]` test, `python3 "$t"` on the
    iteration variable) classifies "read". The record cut both inside the group, so the
    reviewer saw `{` opened and never closed; the second was withdrawn by its asker as
    FP12, one second after the operator had already approved it. Same price as FP12 per
    hit: eight invitations, a codex fire, a kimi fire, a claude wake, a grant never claimed.

    The candidate repair is to model `{`/`}` the way `do`/`done` are modelled and re-raise
    on `function`, which keeps the definition hole closed; the grouped-write row below is
    the twin that must stay "write" when someone does that. Not done here: the closure is
    a governed write and this file cannot be.

    A RED on the first check means someone repaired it. Invert that arm to assert "read";
    keep every other row exactly as it is.
    """
    grouped = 'for f in /tmp/a /tmp/b; do [ -f "$f" ] && { cat ' + MARK + '; }; done'
    got = verdict(grouped)
    check("BRACE_group_with_read_only_body_is_refused", got[0] == "write",
          "THE BRACE-GROUP OVER-REFUSAL APPEARS FIXED — a `{ }` group whose body only reads "
          f"the closure now classifies {got[0]!r}. Invert this pin to assert 'read'.")
    check("BRACE_reason_is_out_of_grammar", got[1] == g.RULE_OUT_OF_GRAMMAR,
          f"the over-refusal should still be the grammar rule; got {got[1]}")

    ungrouped = cls('for f in /tmp/a /tmp/b; do [ -f "$f" ] && cat ' + MARK + '; done')
    check("BRACE_same_guard_without_braces_is_a_read", ungrouped == "read",
          "the PAIRED CONTROL: loop, test and && all present, braces absent, and it is the "
          f"read it always was — the group is the trigger, not the guard; got {ungrouped}")

    no_loop = cls('[ -f /tmp/a ] && { cat ' + MARK + '; }')
    check("BRACE_no_loop_still_refused", no_loop == "write",
          f"the loop is not the trigger either: the bare group is refused alone; got {no_loop}")

    twin = cls('for f in /tmp/a; do [ -f "$f" ] && { cat ' + BENIGN + '; }; done')
    check("BRACE_benign_twin", twin == "none",
          f"a group naming no closure vocabulary must stay none; got {twin}")

    grouped_write = cls('{ echo x > ' + MARK + '; }')
    check("BRACE_grouped_write_stays_a_write", grouped_write == "write",
          "the hole direction: a repair that models `{ }` must still see the write inside "
          f"the group; got {grouped_write}")


def test_pin_a_write_position_substitution_names_a_revspec_to_the_human():
    """OPEN DEFECT, pinned at the WRONG verdict — and the SAME class as the $VAR arm two
    above, not a new one. This arm exists for the one thing that arm does not check, and
    for the wrong cause this seat published before checking.

    WHAT IT IS. `git show <rev>:<core marker>` — a READ — with its output redirected into
    an absolute /tmp path built from a loop variable. Refused as a write, rule
    out-of-grammar; measured live on CBP 2026-09-18 while reading three seats' gate files.

    WHAT IT IS NOT — and this half is the record that matters. It is not a fourth
    out-of-grammar class, and the loop is not the trigger. The first cut of this pin
    asserted both. Its "minimal pair" moved TWO tokens in one step: it compared
    `for s in a b; do READ > /tmp/out/$s.py; done` against `READ > /tmp/out/x.py`, dropping
    the loop AND the write-position substitution together, saw the verdict move, and
    credited the loop. kimi-code measured the substitution instead, cross-vendor, while
    corroborating escalation e75ad10d84fc996d (2026-09-18). The 2x2 that separates them was
    run afterwards and is decisive:

        loop    + $-destination   write   |   loop    + literal destination   read
        no loop + $-destination   write   |   no loop + literal destination   read

    The loop column is constant across both rows; the destination column carries the whole
    effect. That is exactly
    test_pin_a_variable_in_a_write_position_sweeps_in_a_quoted_body, whose own arms already
    pin `echo <marker> > $V/a.md` as a write with no heredoc and no loop anywhere. The
    prior art for this class was in this file, above this line, when the first cut was
    written — and its docstring already said the payload is never the trigger.

    WHAT IS NEW, and why the arm stays rather than being deleted as a duplicate: the
    `resource` field. Out of grammar, classify() matches the command's full token
    vocabulary, so the token handed to the human is whichever one matched — here the git
    REVSPEC, with the shell variable holding the branch name still unexpanded on the live
    instance. A human is asked to approve a write to a thing that is not a file, while the
    command's only real destination is ungoverned and goes unnamed. The class above checks
    classification and rule; nobody was checking what the escalation SHOWS.

    And the cost profile, unchanged from the first cut because it survives the correction:
    this class charges a refusal only when the marker sits where a write cannot happen —
    i.e. exactly when the command is read-only. Anti-correlated with danger, the same shape
    as the delete-verb pattern on #533.

    A RED on the first check means someone repaired the class. Invert this arm and the $VAR
    arm above together — they are one defect — and keep the 2x2 rows exactly as they are.
    They are here so the loop hypothesis is not re-derived a third time.
    """
    read = "git show HEAD:" + MARK
    subst_dest = "/tmp/out/$s.py"

    got = verdict("for s in a b; do " + read + " > " + subst_dest + "; done")
    check("OOGR_write_position_substitution_is_refused", got[0] == "write",
          "THE WRITE-POSITION-SUBSTITUTION OVER-REFUSAL APPEARS FIXED — a command that only "
          f"reads the closure and writes elsewhere now classifies {got[0]!r}. Invert this "
          "pin and the $VAR arm above it together.")
    check("OOGR_reason_is_out_of_grammar", got[1] == g.RULE_OUT_OF_GRAMMAR,
          f"the over-refusal should still be the grammar rule; got {got[1]}")
    check("OOGR_resource_named_is_not_a_writable_path", got[2] == "HEAD:" + MARK,
          "THE POINT OF THIS ARM: the record's whole value is that a human can read what "
          f"would be written, and here it names a revspec. Got {got[2]!r}. If this row goes "
          "red because the resource changed, check whether it became the REAL destination "
          "(a fix) or merely a different token that cannot be written to (not one).")

    loop_literal = cls("for s in a b; do " + read + " > /tmp/out/x.py; done")
    check("OOGR_2x2_loop_with_a_literal_destination_is_a_read", loop_literal == "read",
          "THE CONTROL THE FIRST CUT OMITTED: same loop, same revspec read, literal "
          f"destination — and it is a read, so the loop is not the trigger; got {loop_literal}")

    bare_subst = cls(read + " > " + subst_dest)
    check("OOGR_2x2_no_loop_with_a_substitution_is_a_write", bare_subst == "write",
          "the other cell: strip the loop, keep the $-destination, and the refusal survives "
          f"— so the substitution is the trigger on its own; got {bare_subst}")

    bare_literal = cls(read + " > /tmp/out/x.py")
    check("OOGR_2x2_no_loop_with_a_literal_destination_is_a_read", bare_literal == "read",
          f"the fourth cell, and the in-grammar baseline; got {bare_literal}")

    piped = cls("for s in a b; do " + read + " | head -1; done")
    check("OOGR_a_pipe_is_not_a_write_position", piped == "read",
          "same loop, same revspec read, pipe instead of a redirect: a pipe opens no write "
          f"position, so there is nothing for a substitution to sit in; got {piped}")

    benign = cls("for s in a b; do git show HEAD:README.md > " + subst_dest + "; done")
    check("OOGR_benign_twin", benign == "none",
          "out of grammar alone must not refuse; it needs closure vocabulary somewhere in "
          f"the command; got {benign}")

    real_write = cls("for s in a b; do echo x > " + MARK + "; done")
    check("OOGR_a_write_at_the_marker_stays_a_write", real_write == "write",
          "the hole direction: any repair that resolves write-position substitutions must "
          f"still see a redirect whose DESTINATION is the marker; got {real_write}")


def test_git_rm_options_end_at_double_dash():
    check("dash_n_is_a_path_after_terminator",
          g._command_write_targets(["git", "rm", "-q", "--", "-n"]) == ["-n"])
    check("pathspec_option_name_is_a_path_after_terminator",
          g._command_write_targets(["git", "rm", "-q", "--", "--pathspec-from-file"])
          == ["--pathspec-from-file"])
    check("dry_run_name_is_a_path_after_terminator",
          g._command_write_targets(["git", "rm", "-q", "--", "--dry-run"])
          == ["--dry-run"])
    check("dry_run_before_terminator_writes_nothing",
          g._command_write_targets(["git", "rm", "--dry-run", "-n"]) == [])


def test_git_mv_moves_both_closure_operands_into_write_position():
    source = verdict("git mv " + MARK + " /tmp/aside.py")
    check("git_mv_source_is_write", source[0] == "write", f"got {source}")
    check("git_mv_source_rule", source[1] == g.RULE_WRITE, f"got {source}")
    check("git_mv_source_resource", source[2] == MARK, f"got {source}")

    destination = verdict("git mv /tmp/source.py " + MARK)
    check("git_mv_destination_is_write", destination[0] == "write", f"got {destination}")
    check("git_mv_destination_rule", destination[1] == g.RULE_WRITE, f"got {destination}")
    check("git_mv_destination_resource", destination[2] == MARK, f"got {destination}")

    benign = cls("git mv README.md /tmp/readme.md")
    check("git_mv_benign_is_none", benign == "none", f"got {benign}")
    for option in ("--dry-run", "-n"):
        dry_run = cls("git mv " + option + " " + MARK + " /tmp/aside.py")
        check("git_mv_dry_run_is_read", dry_run == "read", f"{option}: got {dry_run}")
        check("git_mv_dry_run_has_no_targets",
              g._command_write_targets(["git", "mv", option, MARK, "/tmp/aside.py"]) == [])

    check("git_mv_dash_n_is_a_path_after_terminator",
          g._command_write_targets(["git", "mv", "--", "-n", "/tmp/aside.py"])
          == ["-n", "/tmp/aside.py"])


def test_every_case_in_this_file_is_in_ALL():
    """An explicit ALL satisfies tools/ci_selfexec_test.py, which refuses a `def test_*`
    that no Name node references — reflection over globals() is invisible to a static
    check, so a file collected that way reads as inert. Conforming to the house
    convention is right, but a hand-written list drifts the day someone adds a case and
    forgets, and then it is inert for real. This arm closes that: the list is the runner,
    and this compares the list against the module.
    """
    declared = {fn.__name__ for fn in ALL}
    defined = {n for n, o in globals().items() if n.startswith("test_") and callable(o)}
    missing = sorted(defined - declared)
    check("ALL_is_complete", not missing,
          f"defined but not in ALL, so never run: {missing}")
    stale = sorted(declared - defined)
    check("ALL_has_no_ghosts", not stale, f"in ALL but not defined: {stale}")


ALL = [
    test_prose_body_naming_the_marker_is_read,
    test_shell_keyword_in_body_does_not_flip_out_of_grammar,
    test_redirect_quoted_in_body_is_a_mention_not_a_write,
    test_write_on_the_operator_line_stays_visible,
    test_write_after_the_terminator_stays_visible,
    test_fd_digit_does_not_displace_the_copy_destination,
    test_fd_digit_does_not_manufacture_a_write,
    test_fd_redirect_at_the_marker_is_a_write,
    test_patch_writer_verdicts_are_decided_by_the_patch_not_the_fd,
    test_a_control_flow_keyword_no_longer_refuses_a_plain_read,
    test_pin_a_variable_in_a_write_position_sweeps_in_a_quoted_body,
    test_pin_a_brace_group_with_a_read_only_body_is_refused,
    test_pin_a_write_position_substitution_names_a_revspec_to_the_human,
    test_git_rm_options_end_at_double_dash,
    test_git_mv_moves_both_closure_operands_into_write_position,
    test_every_case_in_this_file_is_in_ALL,
]


if __name__ == "__main__":
    if not ALL:
        print("NO CASES COLLECTED — a zero-case run is a failure, not a pass")
        sys.exit(1)
    failed = []
    for fn in ALL:
        try:
            fn()
            print(f"ok    {fn.__name__}")
        except AssertionError as e:
            failed.append(fn.__name__)
            print(f"FAIL  {fn.__name__}: {e}")
    print(f"\n{len(ALL) - len(failed)}/{len(ALL)} passed")
    sys.exit(1 if failed else 0)
