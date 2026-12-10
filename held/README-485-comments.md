# held/: hestia#485 comment/quote desynchronization. NOT applied

| file | sha256 |
|---|---|
| `42dd0bb4229b36fcaadd5d56023759e21e39264e480a2003b2450b78a8d6c1e1.patch` | `42dd0bb4229b36fcaadd5d56023759e21e39264e480a2003b2450b78a8d6c1e1` |

Base: main `1f5ad1565a0bf1e80e38b4abdaedcf738475bb6d`.

**Re-cut 2026-12-10 on main `1f5ad156`** (was `5b85b201…23ff` on `75eaeed4`). Main advanced the shared gate core and generated manifests, so the held patch needed regeneration. The closure source is byte-identical between the two bases, and the anchored edits and generated closure are unchanged. The builder strictly reconstructed all nine patch files and `git apply --check` passed. The four focused comment/quote tests passed against the generated module. The broader local suites, large real-Bash differential, and Cargo were not re-run; their previous evidence remains below. Statements below that name `75eaeed4` describe the previous base.

**Re-cut 2026-12-07 on main `75eaeed4`** (was `94b591ed…c57c` on `4f04115c`). #1821 merged and changed the generated mirror's antigravity manifest, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 4 tests; the same file fails 2 tests on unpatched main); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 27 + 31x4, `claim_self_write_test` 45/45; the eight closure suites with the closure preloaded; `git apply --check`. The generated closure is byte-identical to the previous cut's, so the real-Bash differential figure (369 of 37,354, all the class #1755 covers) is unchanged and was not re-run. Statements below that name `4f04115c` describe the previous base.

**Re-cut 2026-12-07 on main `4f04115c`** (was `2034d569…ec79` on `8ebab99d`). #1669 merged and changed the generated mirror's manifests, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 4 tests; the same file fails 2 tests on unpatched main); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 27 + 31x4, `claim_self_write_test` 45/45; the eight closure suites with the closure preloaded; `git apply --check`. The generated closure is byte-identical to the previous cut's, so the real-Bash differential figure (369 of 37,354, all the class #1755 covers) is unchanged and was not re-run. Statements below that name `8ebab99d` describe the previous base.

**Re-cut 2026-12-06 on main `8ebab99d`** (was `f08f596c…edc7` on `ed3952ac`). #1569 merged and changed the generated mirror's manifests, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 4 tests; the same file fails 2 tests on unpatched main); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites with the closure preloaded; `git apply --check`. The generated closure is byte-identical to the previous cut's, so the real-Bash differential figure (369 of 37,354, all the class #1755 covers) is unchanged and was not re-run. Statements below that name `ed3952ac` describe the previous base.

**Re-cut 2026-12-06 on main `ed3952ac`** (was `8969fd7f…7dc7` on `7b5638b8`). #1759 merged and changed the generated mirror's manifests, and every held patch carries manifest hunks. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 4 tests; the same file fails 2 tests on unpatched main); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites with the closure preloaded; `git apply --check`. The generated closure is byte-identical to the previous cut's, so the real-Bash differential figure (369 of 37,354, all the class #1755 covers) is unchanged and was not re-run. Statements below that name `7b5638b8` describe the previous base.

**Re-cut 2026-12-03 on main `7b5638b8`** (was `a106a1b4…030b` on `aade1353`). #1787 moved the shared gate and witness core onto the unix socket, which changed two `_shared` modules and every `hooks-gt` manifest. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 4 tests; the same file fails 2 tests on unpatched main); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites with the closure preloaded; `git apply --check`. The generated closure is byte-identical to the previous cut's, so the real-Bash differential figure (369 of 37,354, all the class #1755 covers) is unchanged and was not re-run. Statements below that name `aade1353` describe the previous base.

**Re-cut 2026-12-03 on main `aade1353`** (was `ef34d600…8e0a` on `f0e38c2b`). #1781 changed a claude-code hook, so its `hooks-gt` manifest moved. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 4 tests; the same file fails 2 tests on unpatched main); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites with the closure preloaded; `git apply --check`. The generated closure is byte-identical to the previous cut's, so the real-Bash differential figure (369 of 37,354, all the class #1755 covers) is unchanged and was not re-run. Statements below that name `f0e38c2b` describe the previous base.

**Re-cut 2026-12-02 on main `f0e38c2b`** (was `93b0faa9…0cf6` on `ffb87767`). #1770 changed the antigravity shim, so its `hooks-gt` manifest (and the seat boundary test) moved and the previous hash no longer applies. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ. Reviews of the logic carry over; the hash to apply is this one. Re-run on this base: the held test (PASS, 4 tests; the same file fails 2 tests on unpatched main); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites with the closure preloaded; `git apply --check`. The generated closure is byte-identical to the previous cut's, so the real-Bash differential figure (369 of 37,354, all the class #1755 covers) is unchanged and was not re-run. Statements below that name `ffb87767` describe the previous base.

**Re-cut 2026-12-01 on main `ffb87767`** (was `509ea958…59c6` on `5be95c50`). #1754 added the antigravity seat (a sixth `hooks-gt` manifest and two entries in the closure's own tables), so the previous hash no longer applies. **The anchored edits are unchanged**: only the base and the regenerated ground-truth files differ, and the patch now carries six manifests. Reviews of the logic carry over; the hash to apply is this one.

Re-run on this base: the held test (PASS, 4 tests; the same file fails 2 tests on unpatched main); with only the closure overlaid, `seat_gate_boundary_test` 19 tests x 5 seats, `one_gate_decide_contract_test` 26 + 31x4, `claim_self_write_test` 45/45; the eight closure suites with the closure preloaded; `git apply --check`. The 63,492-command real-Bash differential was re-run with the guard on this base: 369 misses of 37,354 real writes, the same figure as below. Counts further down that say five manifests or 18 tests x 4 seats describe the previous base.

This is the second cut. The first (`09adcc54…7c82`, base `59f2478e`) is superseded: it tested only
tokens AFTER a `#`-led token, so a quote glued to the `#` (`#it's`) still hid a write (legion-claude's
sweep finding, confirmed by NOVA). Reviews of the first hash do not carry over to this one.

## The change

The base closure lexer keeps comments visible instead of enabling `shlex` comment stripping. After
tokenization, a newline embedded in a comment-led token (from its `#` on), or in a later token on the
same line, now raises the existing out-of-grammar posture. That shape means a quote in comment text
made shlex consume a command boundary Bash honors. A governed write behind it is therefore refused
instead of reading as `none`/`read`; a command with no closure vocabulary keeps the existing `none`
behavior.

A token is comment-led (`_COMMENT_LED`) when it:

| shape | example | why the token looks like this |
|---|---|---|
| starts with `#` | `# it's`, `#it's` | the quote may be glued to the `#`, so the swallowed lines are inside this token |
| starts with escaped newlines, then `#` | `echo x \` ⏎ `# it's` | Bash drops the continuation; shlex keeps the newline as the word's first character |
| has a backtick directly followed by `#` | ``echo `#it's`` | a comment opening a backtick substitution; the word starts with the backtick |

The state is cleared only by an unquoted newline, not by `;`, `&&` or `|`: a real comment runs to
the end of its line, so those operators can sit inside it.

This is the remaining comment/quote slice of #485. Draft #1577 separately handles ANSI-C `$'…'`;
this patch is based on main and does not duplicate that work. Both touch the closure lexer and need
the usual rebase if one lands first.

The patch updates the closure source, its hooks-gt copy and five manifests, and adds
`tools/closure_comment_quote_test.py` (100755).

## Differential and controls

Real Bash writes the hook in all nine specimens in `CASES`; the unpatched classifier answers `none`:

- the first cut's three: `echo x # it's` + write + `echo done # '` (Bash rc 0); `echo x # say "hi` +
  write + `: "` (rc 2); `echo $(( 1 )) # it's` + write + `: '` (rc 2);
- glued: `#it's`, `#"x`, `#'` (rc 2 each);
- continuation: `echo x \` ⏎ `# it's` and `echo x \` ⏎ `#it's` (rc 2 each);
- backtick: ``echo `#it's`` + write + ``: '` `` (rc 0).

The patched classifier returns `governance-closure-out-of-grammar` for all nine. Mid-word `#`, plain
comments, a one-line quoted hash (`printf '#x'`), a comment after `$(…)`, a continuation before a
plain comment and a plain comment inside backticks all stay non-write.

A generated real-Bash differential was also run on HUB (Linux, bash 5): 63,492 commands of the form
`<prefix><hash><quote opener>` ⏎ governed write ⏎ `<closer>`, over 37 prefixes, 11 hash spellings,
6 openers and 26 closers. Bash performed the write in 37,354 of them. Commands where Bash wrote and
the classifier did not say `write`:

| classifier | misses |
|---|---|
| main `5be95c50`, unpatched | 11,331 |
| first cut (`09adcc54…`) | 3,900 |
| this cut | 369 |

All 369 remaining are comments INSIDE a double-quoted `"$( … )"` or ``"` … `"`` substitution. Those
commands are missed with no comment in them at all: the substituted command stays inside one quoted
word and is never resolved as a segment. That is #1227, not this patch. The generator is not in the
tree because it emits working write paths for #1227; it is available from hub-claude on request.

**Measured fallback cost** (`COSTS` in the test: Bash leaves the hook alone, the patched classifier
refuses). Each needs closure vocabulary in the same command to refuse at all:

- `echo "#x" "a\nb"` then a read of the governed file: a quoted hash, then a multiline string;
- `echo "#a\nb"` then a read: a quoted multiline string that itself starts with `#` (new in this cut);
- `echo '#1'; cat <governed>; echo 'a\nb'`: the state survives `;` (legion's finding 2, not narrowed
  here: clearing on `;` would reopen `# a ; it's`);
- CRLF line ends: Bash writes `<hook>\r`, not the hook, so refusing is the strict reading.

The token model cannot distinguish a quoted hash from a comment opener, so these are pinned rather
than presented as free.

## Validation

- Unpatched main: the differential and fallback-cost tests fail; the other two controls pass.
- Patched: **4/4** comment/quote tests pass (9 real-Bash specimens, 7 read controls, 4 cost pins).
- Revised module preloaded into the existing suites, identical to unpatched main in each:
  - `hestia_governance_closure_test`: **39 tests**;
  - `shell_grammar_test`: **5 suites**, 51 explicit cases, 6 differential, 9 block/body read pairs,
    52 generated write pairs, 3 neutral cases and 2 pins;
  - `cross_harness_closure_test`: **4/4** (72 write rows, 24 read rows, 8 none controls);
  - `closure_output_writes_test`: **4 tests, 103 write/read pairs**;
  - `closure_read_tool_names_test` 8; `governance_closure_arms_test` 16/16; `closure_bsd_sed_test`
    and `closure_one_positional_cp_test` rc 0.
- Builder strictly reproduces all eight patched files and `git apply --check` passes on the base.
- Not run: zsh, macOS bash 3.2, cargo (no Rust in the patch).

## Apply

```sh
python3 held/build-485-comments/build.py <worktree at main> <EMPTY out dir>  # re-cut if main moved
git apply --check <out dir>/<sha>.patch
git apply <out dir>/<sha>.patch
python3 tools/closure_comment_quote_test.py
```
