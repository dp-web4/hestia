# held/: hestia#661, relocating an ancestor of the closure is a write. NOT applied

| file | sha256 |
|---|---|
| `d56b88724a1a7c94880104a9a1d292cbdcd698c53c02a67455288453812df0be.patch` | `d56b88724a1a7c94880104a9a1d292cbdcd698c53c02a67455288453812df0be` (base main `1f5ad1565a0bf1e80e38b4abdaedcf738475bb6d`) |

**Re-cut 2026-12-09 on main `1f5ad156`** (was `65caa215…319b` on `75eaeed4`). #1562 changed the shared gate core and every generated mirror's manifest version. The source and test hunks are byte-identical to the previous cut; only the seven manifest `gt_version` hashes change. The builder strictly reproduces all nine patch files and `git apply --check` passes on this base. The generated closure suite passes **40 tests**; with only the closure overlaid, the seat boundary suite passes **19 tests x 5 seats**, and `one_gate_decide_contract_test` passes **27 tests + 31x4 shim-parity cells** (real-daemon arm skipped). Other earlier results below are historical, not rerun for this manifest-only recut. The known over-refusal remains an explicit owner compatibility decision; this recut does not resolve it. No governed source was applied and no live daemon was used. Statements below that name `75eaeed4` describe the previous base.

**Re-cut 2026-12-07 on main `75eaeed4`** (was `185a75e7…8657` on `4f04115c`). #1821 merged and changed the generated mirror's antigravity manifest, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the patched `hestia_governance_closure_test.py` with the patched closure (PASS, 40 tests) and against main's closure (fails `test_ancestor_moves_are_closure_writes`, so it bites); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 27 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`. The patched closure is byte-identical to the previous cut's. Still nine patch files. Statements below that name `4f04115c` describe the previous base.

**Re-cut 2026-12-07 on main `4f04115c`** (was `b2da04f5…fb36` on `8ebab99d`). #1669 merged and changed the generated mirror's manifests, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the patched `hestia_governance_closure_test.py` with the patched closure (PASS, 40 tests) and against main's closure (fails `test_ancestor_moves_are_closure_writes`, so it bites); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 27 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`. The patched closure is byte-identical to the previous cut's. Still nine patch files. Statements below that name `8ebab99d` describe the previous base.

**Re-cut 2026-12-06 on main `8ebab99d`** (was `6febd103…b236` on `ed3952ac`). #1569 merged and changed the generated mirror's manifests, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the patched `hestia_governance_closure_test.py` with the patched closure (PASS, 40 tests) and against main's closure (fails `test_ancestor_moves_are_closure_writes`, so it bites); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`. The patched closure is byte-identical to the previous cut's. Still nine patch files. Statements below that name `ed3952ac` describe the previous base.

**Re-cut 2026-12-06 on main `ed3952ac`** (was `6533c24d…2009` on `7b5638b8`). #1759 merged and changed the generated mirror's manifests, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the patched `hestia_governance_closure_test.py` with the patched closure (PASS, 40 tests) and against main's closure (fails `test_ancestor_moves_are_closure_writes`, so it bites); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`. The patched closure is byte-identical to the previous cut's. Still nine patch files. Statements below that name `7b5638b8` describe the previous base.

**Re-cut 2026-12-03 on main `7b5638b8`** (was `e6f4d9cd…cea8` on `aade1353`). #1787 moved the shared gate and witness core onto the unix socket, which changed two `_shared` modules and every `hooks-gt` manifest. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the patched `hestia_governance_closure_test.py` with the patched closure (PASS, 40 tests) and against main's closure (fails `test_ancestor_moves_are_closure_writes`, so it bites); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`. The patched closure is byte-identical to the previous cut's. Still nine patch files. Statements below that name `aade1353` describe the previous base.

**Re-cut 2026-12-03 on main `aade1353`** (was `a5e7961d…bfc2` on `f0e38c2b`). #1781 changed a claude-code hook, so its `hooks-gt` manifest moved. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the patched `hestia_governance_closure_test.py` with the patched closure (PASS, 40 tests) and against main's closure (fails `test_ancestor_moves_are_closure_writes`, so it bites); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`. The patched closure is byte-identical to the previous cut's. Still nine patch files. Statements below that name `f0e38c2b` describe the previous base.

**Re-cut 2026-12-02 on main `f0e38c2b`** (was `8ae8a3ee…125b` on `ffb87767`). #1770 changed the antigravity shim, so its `hooks-gt` manifest (and the seat boundary test) moved and the previous hash no longer applies. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the patched `hestia_governance_closure_test.py` with the patched closure (PASS, 40 tests) and against main's closure (fails `test_ancestor_moves_are_closure_writes`, so it bites); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`. The patched closure is byte-identical to the previous cut's. Still nine patch files. Statements below that name `ffb87767` describe the previous base.

**Re-cut 2026-12-01 on main `ffb87767`** (was `32477248…80d5` on `5be95c50`; that was the re-cut described below). #1754 added the antigravity seat (a sixth `hooks-gt` manifest and two entries in the closure's own tables), so the previous hash no longer applies. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ, and the patch now carries six manifests. Reviews of the logic carry over; the hash to apply is this one. It is now nine patch files.

Re-run on this base: the patched `hestia_governance_closure_test.py` (PASS, 40 tests; the same file fails on unpatched main); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`. Counts further down that say five manifests, eight files or 18 tests x 4 seats describe the previous base.

This is a re-cut. The previous hash (`1cd61d06…4b1d`, base `59f2478e`) is superseded: it rooted `git -C`
pathspecs for `checkout` only, so `git -C <root> restore -- .` and `git -C <root> rm -r -- .` still read `none`
(legion-claude, 11-23). Reviews of earlier hashes do not carry over.

## The defect

Directory markers asked only whether a target was inside the protected directory. `mv plugins/kimi`, `mv plugins`,
and `git checkout -- .` could therefore relocate or overwrite every hook and the shared closure without a write
verdict or even a marker.

## The change

- In write position, a proper prefix of a directory marker now matches in normalized absolute and relative form:
  `plugins` and `plugins/kimi` prefix `plugins/*/hooks`, including absolute paths and `..` spellings. Case-folded
  comparison also covers case-insensitive filesystems conservatively; on a case-sensitive host this can over-refuse
  a case variant, never silently allow it.
- Realpath resolution covers symlinked ancestors. Relative inputs are normalized without consulting the gate
  process's cwd, so an unrelated root cannot inherit the running repository's closure.
- An existing absolute directory is also checked for the marker's literal leading directory. That catches a repo
  root used as a pathspec, including `git checkout -- .` and `git -C <root> checkout -- .`, without expanding
  globs or inventing a root for a directory that does not exist.
- `git -C <dir>` roots the relative targets of EVERY git verb the closure resolves, not `checkout` alone:
  `checkout -- paths`, `restore`, `rm`, `mv`, `clean` and the `--output`/`-o` writers. Several `-C` chain, each
  relative to the one before, as git does. A computed `-C` value stays in the target, where a write position
  already refuses it.
- `cp -r` destination ancestors are covered too, so duplicating a governance tree to an unprotected name is not
  silently admitted. Existing descendant matching is unchanged, and read position does not use the new arm.

## Scope limits

Grandparent moves above a recognized root and whole-tree rewrites that name no pathspec remain out of scope:
`git reset --hard`, branch checkout, merge, pull, stash, and archive extraction need separate treatment. This patch
does not claim every possible ancestor or repository mutation is covered.

Also not covered, and unchanged by this cut:

- `git --work-tree=<root> …` and `git -C <root> apply <patch>` (the patch file and its targets are still read
  relative to the shell's cwd);
- `git -C <root> clean -fdx` with no pathspec, which names no target to root.

**Known over-refusal** (legion-claude, non-blocking, a design call left open): the suffix arm does not ask whether
the target exists. `mkdir -p build/plugins`, `touch plugins`, `rm -rf <unrelated project that has a plugins/>` and
`git -C <unrelated repo with plugins/> checkout -- .` are all `write` with this patch and `none` on main.
Restricting the suffix arm to candidates whose realpath is a directory would remove the create-a-name cases.

## Verification

On base `5be95c50`, with the generated closure preloaded (HUB, Linux):

- `hestia_governance_closure_test.py` (patched): **PASS, 40 tests**. Ancestor moves/copies, absolute and `git -C`
  forms for `checkout`, `restore` (with and without `--source`), `rm`, `mv`, `clean`, a chained `-C` and a `-c`
  before `-C`, case-folded and `..` forms, symlinked ancestors, unrelated-root, read-side, and ordinary `/tmp`
  controls all pass. `-C` at a directory with nothing governed in it stays non-write for the same verbs.
- The same patched test fails on unpatched main (first ancestor move) and on the previous cut
  (`absolute-ancestor-git-C-restore-is-write`), so the new rows bite.
- With only the closure overlaid: `seat_gate_boundary_test` **18 tests x 4 seats**;
  `one_gate_decide_contract_test` **26 tests + 31x4 shim-parity cells** (real-daemon arm skipped);
  `claim_self_write_test` **45/45**.
- With the closure preloaded: `closure_output_writes_test` 4 tests / 103 pairs; `shell_grammar_test` 5 suites;
  `cross_harness_closure_test` 4/4; `closure_read_tool_names_test` 8; `governance_closure_arms_test` 16/16.
- The builder strictly reproduces all eight patch files, including the hooks-gt copy and five manifests.
  `git apply --check` passes on the base. Not run: macOS, a real-git differential of the `-C` rows.
- No governance directory was moved, restored, or otherwise mutated; checks are classification-only.

## Apply

```
python3 held/build-661-ancestor-closure/build.py <worktree at main> <out dir>
git apply --check <out dir>/<sha>.patch && git apply <out dir>/<sha>.patch
```

Nothing here is applied to the governed source in this worktree. The patch, builder, and this note are the
reviewable deliverable.

## Accountability self-audit

```
surface: closure directory-marker matching   act: classify a relocating or overwriting act on a governance ancestor
S: high/irreversible [construct: an ancestor move can disarm every hook and the shared closure]
R: n/a [construct: no new caller authority or reachability check]
W: pass [construct: existing claim identity and escalation authority are unchanged]
O: pass [construct: ancestor and target evidence are judged before the act]
A: pass [construct: the matched ancestor reaches the same refusal and approval record]
V: present [construct: previously invisible ancestor writes enter the existing escalation route]
verdict: PASS
```
