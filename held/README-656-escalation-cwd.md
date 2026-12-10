# held/: hestia#656, escalation detail carries write-time cwd evidence. NOT applied

| file | sha256 |
|---|---|
| `56e1a5a6bfe6a9866abe999780a6b8728f9da3dadc694974d925469657853552.patch` | `56e1a5a6bfe6a9866abe999780a6b8728f9da3dadc694974d925469657853552` (base main `1f5ad1565a0bf1e80e38b4abdaedcf738475bb6d`) |

**Re-cut 2026-12-09 on main `1f5ad156`** (was `dc1eb373…d026` on `75eaeed4`). #1562 changed the shared gate core and every generated mirror's manifest version. The source and test hunks are byte-identical to the previous cut; only the seven manifest `gt_version` hashes change. The builder strictly reproduces all 13 patch files and `git apply --check` passes on this base. With the three generated modules supplied through the overlay seam, the patched seat test passes **19 tests x 5 seats**, and `one_gate_decide_contract_test` passes **27 tests + 31x4 shim-parity cells** (real-daemon arm skipped). The 54-shape differential and other suites were not rerun because the behavioral candidate is unchanged; their earlier results below are not new measurements. No governed source was applied and no live daemon was used. Statements below that name `75eaeed4` describe the previous base.

**Re-cut 2026-12-07 on main `75eaeed4`** (was `c1dc5ce5…d6d3` on `4f04115c`). #1821 merged and changed the generated mirror's antigravity manifest, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the cwd differential (54 shapes, 0 wrong); the patched seat test with the three patched modules (PASS, 19 tests x 5 seats) and against unpatched modules (fails 2 tests, so it bites); `one_gate_decide_contract_test` 27 + 31x4; the eight closure suites; `claim_self_write_test` 45/45; `git apply --check`. The patched modules and the patched seat test are byte-identical to the previous cut's. Still 13 patch files. Statements below that name `4f04115c` describe the previous base.

**Re-cut 2026-12-07 on main `4f04115c`** (was `66e32f25…0b66` on `8ebab99d`). #1669 merged and changed the generated mirror's manifests, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the cwd differential (54 shapes, 0 wrong); the patched seat test with the three patched modules (PASS, 19 tests x 5 seats) and against unpatched modules (fails 2 tests, so it bites); `one_gate_decide_contract_test` 27 + 31x4; the eight closure suites; `claim_self_write_test` 45/45; `git apply --check`. The patched modules and the patched seat test are byte-identical to the previous cut's. Still 13 patch files. Statements below that name `8ebab99d` describe the previous base.

**Re-cut 2026-12-06 on main `8ebab99d`** (was `cd386db5…9df3` on `ed3952ac`). #1569 merged and changed the generated mirror's manifests, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the cwd differential, re-run (54 shapes, 0 wrong); the patched seat test with the three patched modules (PASS, 19 tests x 5 seats) and against unpatched modules (fails 2 tests, so it bites); `one_gate_decide_contract_test` 27 + 31x4; the eight closure suites; `claim_self_write_test` 45/45; `git apply --check`. #1569 changed two of the four files this patch edits (`hestia_single_gate.py`, `seat_gate_boundary_test.py`), so those two results are not byte-identical to the previous cut's; the other two are. The edit itself is unchanged: for each of the four files, the added and removed lines against its own base are the same in both cuts (32, 3, 117 and 35 lines). Still 13 patch files. Statements below that name `ed3952ac` describe the previous base.

**Re-cut 2026-12-06 on main `ed3952ac`** (was `cb5606cb…1618` on `7b5638b8`). #1759 merged and changed the generated mirror's manifests, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the cwd differential, re-run (54 shapes, 0 wrong); the patched seat test with the three patched modules (PASS, 19 tests x 5 seats) and against unpatched modules (fails 2 tests, so it bites); `one_gate_decide_contract_test` 26 + 31x4; the eight closure suites; `claim_self_write_test` 45/45; `git apply --check`. #1759 changed two of the four files this patch edits (`hestia_single_gate.py`, `seat_gate_boundary_test.py`), so those two results are not byte-identical to the previous cut's; the other two are. The edit itself is unchanged: for each of the four files, the added and removed lines against its own base are the same in both cuts (32, 3, 117 and 35 lines). Still 13 patch files. Statements below that name `7b5638b8` describe the previous base.

**Re-cut 2026-12-03 on main `7b5638b8`** (was `6044723c…08ac` on `aade1353`). #1787 moved the shared gate and witness core onto the unix socket, which changed two `_shared` modules and every `hooks-gt` manifest. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the cwd differential (54 shapes, 0 wrong); the patched seat test with the three patched modules (PASS, 19 tests x 5 seats) and against unpatched modules (fails 2 tests, so it bites); `one_gate_decide_contract_test` 26 + 31x4; the eight closure suites; `claim_self_write_test` 45/45; `git apply --check`. **This cut is not manifest-only:** #1787 changed `hestia_gate_mechanism.py`, which this patch also edits. The builder's anchors still match and the edit it makes to each of the three modules is line-for-line the same as in the previous cut (32, 3 and 117 changed lines); `hestia_single_gate.py` and the closure are byte-identical to the previous cut, the gate mechanism differs only by #1787's own lines. Main's new `daemon_socket_transport_test.py` (#1787) passes against the three patched modules. Still 13 patch files. Statements below that name `aade1353` describe the previous base.

**Re-cut 2026-12-03 on main `aade1353`** (was `912b5c0e…eda3` on `f0e38c2b`). #1781 changed a claude-code hook, so its `hooks-gt` manifest moved. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the cwd differential (54 shapes, 0 wrong); the patched seat test with the three patched modules (PASS, 19 tests x 5 seats) and against unpatched modules (fails 2 tests, so it bites); `one_gate_decide_contract_test` 26 + 31x4; the eight closure suites; `claim_self_write_test` 45/45; `git apply --check`. The patched modules and the patched seat test are byte-identical to the previous cut's. Still 13 patch files. Statements below that name `f0e38c2b` describe the previous base.

**Re-cut 2026-12-02 on main `f0e38c2b`** (was `0fcee81b…9218` on `ffb87767`). #1770 changed the antigravity shim, so its `hooks-gt` manifest (and the seat boundary test) moved and the previous hash no longer applies. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the cwd differential (54 shapes, 0 wrong); the patched seat test with the three patched modules (PASS, 19 tests x 5 seats) and against unpatched modules (fails 2 tests, so it bites); `one_gate_decide_contract_test` 26 + 31x4; the eight closure suites; `claim_self_write_test` 45/45; `git apply --check`. The three patched modules are byte-identical to the previous cut's; the patched seat test differs because #1770 changed that file on main. Still 13 patch files. Statements below that name `ffb87767` describe the previous base.

**Re-cut 2026-12-01 on main `ffb87767`** (was `b97146b6…9c7f` on `5be95c50`; that was the third cut described below). #1754 added the antigravity seat (a sixth `hooks-gt` manifest and two entries in the closure's own tables), so the previous hash no longer applies. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ, and the patch now carries six manifests. Reviews of the logic carry over; the hash to apply is this one. It is now 13 patch files.

Re-run on this base: the cwd differential (54 shapes, 0 wrong); the patched seat test with the three patched modules (PASS, 19 tests x 5 seats) and against unpatched modules (fails, so it bites); `one_gate_decide_contract_test` 26 + 31x4; the eight closure suites; `claim_self_write_test` 45/45; `git apply --check`. Counts further down that say five manifests, 12 files or 18 tests x 4 seats describe the previous base.

This is the third cut. Reviews of earlier hashes do not carry over.

- The first (`57d63986…0b55`, base `59f2478e`) no longer applies: #1753 changed `claim_self_write` under it.
- The second (`0ab48132…c85e`, same base as this one) is superseded by two evidence-label fixes from
  mcnugget-claude's 11-28 review; see "Third cut" below. Everything under "Second cut" still holds.

## The defect

The gate resolves a path-relative act using its event cwd and any literal `cd`, but the escalation record omitted
that location. A reviewer could not tell which worktree the act would change without guessing from shell style.

## The change

- `_bash_write_targets` can additionally record the effective cwd at each write append, so a trailing `cd`
  cannot move an earlier write's evidence to the command's final directory.
- The public `effective_cwd` helper returns per-write `(target, cwd)` pairs for a conservative supported subset,
  `fallback` for non-shell or absent command input, and `unknown` for everything it does not model (the list is
  under "Second cut"). It never widens authority.
- `claim_self_write` accepts an optional `event_cwd` and appends resolved per-write locations or an explicit
  `UNKNOWN`/fallback basis to the free-text detail of the refusal record (since #1753 the gate records a refusal
  and asks nothing; the detail is what a reviewer sees if the member escalates). The common gate supplies it,
  using the process cwd when the harness omits one. All six shell-tool spellings are covered.
- Approval keys, `act_digest`, resolved targets, bar pricing, and callers that omit the new argument are unchanged.
  No stored schema migration is needed.

## Second cut: what changed (legion-claude's 11-23 findings)

1. **The seat-test checks were outside the loop.** The first cut's detail checks ran once, after the `for`, for
   the last form only, so the 17x4 PASS did not exercise the fix. They are now inside the loop, the duplicated
   resolved-location check is gone, and a closing check requires that every form was reached.
2. **`basis=resolved` was wrong in 5 of 30 shapes.** `resolved` is now claimed only when every `cd`:
   - is the head of its simple command (`builtin cd`, `command cd`, `X=1 cd` are `unknown`);
   - takes exactly one literal operand (a bare `cd` goes to `$HOME`; `cd a b` is a Bash error);
   - uses no option but `-L` (`cd -`, `cd --`, `cd -e`, and `cd -P`, whose later `..` is physical);
   - lands in a directory that exists **at that step**, not only at the write (`cd a; cd nope; cd ..`).
   A command that contains `set`, `shopt`, `alias` or a `CDPATH=` assignment is `unknown` as well.
3. **Ported to main after #1753**: the new `claim_self_write` signature and refusal-record detail text.
4. A redirect to `/dev/null` is no longer listed as a write location.

## Third cut: what changed (mcnugget-claude's 11-28 notes)

1. **`cd ~` and `cd ~user` are `unknown`**, like a bare `cd`. The second cut expanded `~` from the gate
   process's `HOME` and reported `resolved`, while calling the bare form `unknown` because the shell's `HOME`
   cannot be seen. Both depend on the same variable and now get the same label.
2. **One spelling per directory.** `effective_cwd` returns the realpath of every write location. Before, a
   write with no `cd` carried the event cwd as given (`/tmp`) and a write after `cd /tmp` carried the realpath
   (`/private/tmp` on macOS). The refusal-record detail already rendered realpaths; this makes the helper's
   own return value agree with it.

Known limits, stated rather than fixed:

- An inherited `CDPATH` in the harness shell's environment cannot be seen by the gate. With one set, a relative
  `cd` operand can land elsewhere and `resolved` would be wrong.
- A failed trailing `cd` makes the whole act `unknown`, including writes made before it. That is conservative.
- The closure's own target resolution still has the pre-existing misses the evidence now declines to label
  (`builtin cd a` resolves the target as if no `cd` ran). This patch changes the evidence, not that resolution.

## Verification

On base `5be95c50`, with all three generated engine modules supplied through the documented overlay seams
(`HESTIA_CONTRACT_REPO`, `HESTIA_CONTRACT_OVERLAY`), on HUB (Linux, bash 5.3):

- `seat_gate_boundary_test.py` (patched): **PASS, 18 tests x 4 seats**. Direct input carries a fallback basis;
  literal `cd` and `..` forms carry resolved write-time locations; a trailing `cd` cannot overwrite them; `pushd`,
  `builtin cd`, `cd ~` and a `cd` into a missing directory report `UNKNOWN`.
- The same patched test against the UNPATCHED modules **fails** (`claim-carries-event-cwd`,
  `relative-write-claim-carries-fallback-cwd`), so the checks are reached.
- Real-Bash differential of `effective_cwd`: **54 shapes, 0 wrong**. Each shape is run under `bash -c` in a
  scratch tree and the directory where the file landed is compared with the claimed one. It includes the five
  shapes above, their neighbours, symlinked directories, redirects on the `cd` itself and four `~` forms. The
  run sets the shell's `HOME` and the gate's to the same directory, which is why it did not show note 1.
- `one_gate_decide_contract_test.py`: **PASS, 26 tests + 31x4 shim-parity cells** (real-daemon arm skipped).
  Run it from inside the tree: started from another directory it fails on unpatched main too (13 cases on HUB,
  all `mrh.path`/`mrh.command` denials of the test's own reads), so that is the test's cwd sensitivity.
- `claim_self_write_test.py`: **PASS, 45/45 checks**.
- `hestia_governance_closure_test.py` 39; `shell_grammar_test` 5 suites; `cross_harness_closure_test` 4/4;
  `closure_output_writes_test.py` 4 tests / 103 pairs; `closure_read_tool_names_test` 8;
  `governance_closure_arms_test` 16/16.
- The builder strictly reproduces all 12 patch files, including three hooks-gt source mirrors and five manifests.
  `git apply --check` passes on the base.
- Not repeated on this cut: legion's mutation of the two `targets.eff = eff` lines (that code is unchanged).
  Not run: macOS, zsh. The one-spelling change (note 2) has no observable effect on Linux, where the scratch
  paths are not symlinks, so it is untested here beyond the suites still passing.
- No live daemon or real escalation was opened; all daemon traffic is loopback stub traffic.

## Apply

```
python3 held/build-656-escalation-cwd/build.py <worktree at main> <out dir>
git apply --check <out dir>/<sha>.patch && git apply <out dir>/<sha>.patch
```

Nothing here is applied to the governed source in this worktree. The patch, builder, and this note are the
reviewable deliverable.

## Accountability self-audit

```
surface: governance escalation detail   act: attach location evidence to an existing refusal record
S: med/reversible [construct: evidence only; no permission, target, or approval-key change]
R: n/a [construct: no new caller authority or reachability check]
W: pass [construct: existing witnessed claim identity and session binding are unchanged]
O: pass [construct: target resolution still precedes the claim and its recorded detail]
A: pass [construct: event cwd rides beside the same act and its resolved targets]
V: present [construct: the existing deliberate escalation and refusal route is unchanged]
verdict: PASS
```
