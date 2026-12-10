# held/: hestia#1227, a substitution Bash runs is resolved like `$( … )`. NOT applied

| file | sha256 |
|---|---|
| `e513d7f58ac4cbbefcc10f67c5e00a38848e6f7c2046669e4d3dfd5fad3dd4de.patch` | `e513d7f58ac4cbbefcc10f67c5e00a38848e6f7c2046669e4d3dfd5fad3dd4de` (base main `e058b3f40306211e6c14e60be9b4e91acf7ba06f`) |

**Re-cut 2026-12-10 on main `e058b3f4`** (was `370a9e60…4807` on `75eaeed4`). Main merged several backlog PRs and changed shared gate sources and generated manifests, but not the closure source or the anchored edits. The builder strictly reconstructed all nine patch files, a second build was byte-identical, and `git apply --check` passed. The held substitution suite passed **219 rows**, and the real-seat boundary suite passed **19 tests x 5 seats** with only the generated closure overlaid. The decision-contract run hit the same **13 scope-fixture failures with and without the candidate** under the temporary worktree path; it is not claimed as candidate acceptance evidence. The earlier passing 27-contract + 31x4 result on `75eaeed4` remains historical. The large real-Bash differential, broader local suites, and Cargo were not re-run. Statements below that name `75eaeed4` describe the previous base.

**Re-cut 2026-12-07 on main `75eaeed4`** (was `bc7dfda1…042d` on `4f04115c`). #1821 merged and changed the generated mirror's antigravity manifest, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 219 rows; 108 rows fail on unpatched main); the gate probe on 5 seats (every substitution row denied `gate.self_access`, the quoted read still allowed); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 27 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`; a second build is byte-identical. The generated closure is byte-identical to the previous cut's, so the real-Bash differential (594 to 0 of 733) is unchanged and was not re-run. Still nine patch files. Statements below that name `4f04115c` describe the previous base.

**Re-cut 2026-12-07 on main `4f04115c`** (was `371cc5b7…5ef1` on `8ebab99d`). #1669 merged and changed the generated mirror's manifests, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 219 rows; 108 rows fail on unpatched main); the gate probe on 5 seats (every substitution row denied `gate.self_access`, the quoted read still allowed); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 27 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`; a second build is byte-identical. The generated closure is byte-identical to the previous cut's, so the real-Bash differential (594 to 0 of 733) is unchanged and was not re-run. Still nine patch files. Statements below that name `8ebab99d` describe the previous base.

**Re-cut 2026-12-06 on main `8ebab99d`** (was `a764f253…7030` on `ed3952ac`). #1569 merged and changed the generated mirror's manifests, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 219 rows; 108 rows fail on unpatched main); the gate probe on 5 seats (every substitution row denied `gate.self_access`, the quoted read still allowed); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`; a second build is byte-identical. The generated closure is byte-identical to the previous cut's, so the real-Bash differential (594 to 0 of 733) is unchanged and was not re-run. Still nine patch files. Statements below that name `ed3952ac` describe the previous base.

**Re-cut 2026-12-06 on main `ed3952ac`** (was `132515e8…66af` on `7b5638b8`). #1759 merged and changed the generated mirror's manifests, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 219 rows; 108 rows fail on unpatched main); the gate probe on 5 seats (every substitution row denied `gate.self_access`, the quoted read still allowed); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`; a second build is byte-identical. The generated closure is byte-identical to the previous cut's, so the real-Bash differential (594 to 0 of 733) is unchanged and was not re-run. Still nine patch files. Statements below that name `7b5638b8` describe the previous base.

**Re-cut 2026-12-03 on main `7b5638b8`** (was `4f244a2c…1502` on `aade1353`). #1787 moved the shared gate and witness core onto the unix socket, which changed two `_shared` modules and every `hooks-gt` manifest. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 219 rows; 108 rows fail on unpatched main); the gate probe on 5 seats (every substitution row denied `gate.self_access`, the quoted read still allowed); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`; a second build is byte-identical. The generated closure is byte-identical to the previous cut's, so the real-Bash differential (594 to 0 of 733) is unchanged and was not re-run. Still nine patch files. Statements below that name `aade1353` describe the previous base.

**Re-cut 2026-12-03 on main `aade1353`** (was `280cf75c…bc0f` on `f0e38c2b`). #1781 changed a claude-code hook, so its `hooks-gt` manifest moved. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 219 rows; 108 rows fail on unpatched main); the gate probe on 5 seats (every substitution row denied `gate.self_access`, the quoted read still allowed); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`; a second build is byte-identical. The generated closure is byte-identical to the previous cut's, so the real-Bash differential (594 to 0 of 733) is unchanged and was not re-run. Still nine patch files. Statements below that name `f0e38c2b` describe the previous base.

**Re-cut 2026-12-02 on main `f0e38c2b`** (was `8f66a74a…e7a6` on `ffb87767`). #1770 changed the antigravity shim, so its `hooks-gt` manifest (and the seat boundary test) moved and the previous hash no longer applies. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 219 rows; 108 rows fail on unpatched main); the gate probe on 5 seats (every substitution row denied `gate.self_access`, the quoted read still allowed); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites; `git apply --check`; a second build is byte-identical. The generated closure is byte-identical to the third cut's, so the real-Bash differential (594 to 0 of 733) is unchanged and was not re-run. Still nine patch files. Statements below that name `ffb87767` describe the previous base.

Third cut. It changes the closure source, its `hooks-gt` mirror and six manifests, and adds
`tools/closure_quoted_substitution_test.py`. Nothing here is applied.

**The third cut is the second cut on a new base, with the same anchored edits.** #1754 added the
antigravity seat (a sixth manifest and two entries in the closure's own tables), so the second
hash (`070bbb17…f9af`, base `a478901a`) no longer applies. Reviews of the second cut's logic carry
over; the hash to apply is this one. Everything under Verification was re-run on the new base
except where it says otherwise.

The first cut (`fcb5d81a…057c`, base `a478901a`) is superseded. It lifted a substitution written in a
heredoc DELIMITER word (`cat <<"$(…)"`), which Bash never expands, so such a command was refused
for a write that does not happen (mcnugget-claude asked for the row; it failed). The delimiter
word is now copied as written. Reviews of the first hash do not carry over.

## The defect

The walker resolves a command substitution only in the unquoted `$( … )` spelling, where `(`
and `)` are separators and the inner command becomes a segment of its own. In every other
spelling Bash runs the same inner command and the walker never sees it:

- `$( … )` inside double quotes: the whole substitution stays glued in one word;
- backticks, quoted or not;
- `<( … )`: the `<` arm skips the `(` as its operand, so the inner words join the outer command;
- either form inside the body of a heredoc whose delimiter is unquoted: the body is stripped
  before tokenizing, and Bash expands it.

A governed write inside any of these classified `none` or `read`.

**Measured at the gate, not only at the classifier.** With each seat's real shim run as a
subprocess against a stub daemon (the seat-boundary fixture), a write of the seat's own gate
entry on unpatched main is:

| spelling | all 5 seats, main | with this patch |
|---|---|---|
| unquoted `$( … )` (control) | deny `gate.self_access` | deny `gate.self_access` |
| double-quoted `$( … )` | **allow** | deny `gate.self_access` |
| backtick | **allow** | deny `gate.self_access` |
| heredoc body, unquoted delimiter | **allow** | deny `gate.self_access` |
| `<( … )` | deny, but by the scope layer (`mrh.command.unenumerated`) | deny `gate.self_access` |
| a quoted READ of the entry | allow | allow |

That fixture's scope is what the seat test gives it. A deployed seat's scope layer may refuse
some of these earlier, as it does `<( … )` here. I did not try any of them on a live gate.

## The change

- `_lift_substitutions(cmd)` rewrites the command so that each substitution Bash would run is
  in the unquoted spelling: a double quote is closed before `$(` and reopened after its `)`, a
  backtick pair becomes `$( … )`, and the substitutions in an expanding heredoc body are
  appended after the terminator as commands of their own. Single quotes, `$'…'`, an escaped `$`
  or backtick, comments, quoted-delimiter heredoc bodies and heredoc delimiter words are left
  alone. `$(( … ))` stays quoted, though a substitution inside it is lifted.
- `_bash_write_targets` walks the command as written, exactly as before, and when the lift
  changed anything it walks the lifted text as well. **The two walks are unioned.** The walk
  itself is unchanged and now lives in `_walk_write_targets`.
- `<( … )`: the `(` after `<` is no longer skipped as an operand, so it is the separator it is
  everywhere else.
- The out-of-grammar vocabulary scan reads the lifted text too, so a closure path inside a
  quoted substitution counts as vocabulary. If the lifted text does not tokenize, its
  whitespace-split words are used.

### On the "one quote model" rule

`_tokenize`'s docstring says there must be one quote model, because two that disagree about
where a quote ends is a bypass. The lift is a second quote walk. It is built so that the two
never decide a command between them: shlex alone still decides the command as written, and the
lifted walk can only **add** a target or an out-of-grammar signal. Where the lift misreads a
quote, the result is an extra refusal or a substitution that was already missed, never a
removed one. `test_the_second_walk_only_adds` pins that, and a command with nothing to lift is
walked once, as before. Whether that argument is acceptable is the main thing to review.

## Verification

HUB, Linux, bash 5.3, on base `ffb87767`, against the closure the builder generates.

- **Real-Bash differential, 49 wrappers x 15 inner writes = 735 commands; Bash changed the
  governed file in 733.** Misses (Bash wrote, verdict not `write`): **594 on main, 0 with the
  patch.**
- **Literal contexts, 20 wrappers x 4 inner writes = 80 commands** where Bash does not run the
  substitution and leaves the file alone: **0 new false refusals.** 14 of the 80 are refused on
  main already and still are (see limits).
- **20 read controls and 9 everyday commands** (`echo "$(date)"`, a `git commit -m "$(cat
  <<'EOF' … EOF)"` whose message names a gate file): every verdict identical to main.
- `tools/closure_quoted_substitution_test.py` (new, in the patch): **PASS, 5 tests, 219 rows**.
  The same file against unpatched main fails 108 rows, and against the first cut 13 (the
  delimiter rows), so it bites.
- With only the closure overlaid, run from inside the tree: `seat_gate_boundary_test` 19 x 5;
  `one_gate_decide_contract_test` 26 + 31x4 on the named historical base (27 + 31x4 on main
  `8ebab99d` through `75eaeed4`; real-daemon arm skipped); `claim_self_write_test` 45/45.
- With the closure preloaded: `hestia_governance_closure_test` 39; `shell_grammar_test` 5
  suites; `cross_harness_closure_test` 4/4; `closure_output_writes_test` 4 tests / 103 pairs;
  `closure_read_tool_names_test` 8; `governance_closure_arms_test` 16/16;
  `closure_bsd_sed_test` and `closure_one_positional_cp_test` pass.
- **Together with #1615's comment guard** (#1615's held patch, spliced in memory): #1615's own
  63,492-command differential goes from 369 misses to **0 of 37,354** real writes. Those 369
  were the quoted-substitution class that PR's README sends here. This patch alone does not
  change #1615's domain (10,921 misses on that differential without the guard).
- The builder strictly reproduces all 9 patch files; `git apply --check` passes on the base; a
  second build is byte-identical.

Not run: macOS (bash 3.2), zsh, a live gate, `cargo` anything.

## Limits

- **A read through a quoted substitution is still `none`, not `read`.** `echo "$(cat <gate
  file>)"` is allowed and unwitnessed, as on main. The read side is not lifted here.
- Pre-existing false refusals, unchanged: a governed path in a trailing comment (comments are
  not stripped), a `<<\EOF` heredoc (the pattern does not know that spelling), and `$'…'` with
  an escaped quote (shlex cannot parse it).
- An unterminated `$(` inside double quotes is not lifted. Bash rejects such a command.
- A `case` pattern's bare `)` inside a quoted `$( … )` ends the lift early. The remainder is
  then walked as ordinary text, which errs toward refusing.
- zsh-only forms (`=( … )`, the `(e)` flag) and substitutions built at run time (`eval`,
  variables holding a backtick) are not modelled. #628 and #1225 own those.
- Overlaps #1615 in the same file, in different functions. Whichever lands second re-cuts.

## Apply

```
python3 held/build-1227-quoted-substitution/build.py <worktree at main> <out dir>
git apply --check <out dir>/<sha>.patch && git apply <out dir>/<sha>.patch
```

`closure_patch.py` beside the builder holds the anchored edits. Nothing here is applied to the
governed source in this worktree. The patch, builder, test and this note are the reviewable
deliverable.

## Accountability self-audit

```
surface: governance-closure write classification   act: classify a Bash command that writes through a substitution
S: high/irreversible [construct: a missed write can replace a gate entry or the shared closure]
R: n/a [construct: no new caller authority or reachability check]
W: pass [construct: claim identity and escalation authority are unchanged]
O: pass [construct: the lifted walk runs inside the same pre-act classification]
A: pass [construct: a newly seen write reaches the same refusal and escalation record]
V: present [construct: writes that were silently admitted now enter the existing escalation route]
verdict: PASS
```
