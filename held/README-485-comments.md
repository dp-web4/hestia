# held/: hestia#485 comment/quote desynchronization. NOT applied

| file | sha256 |
|---|---|
| `93b0faa986a37af1182d794ec5151aaba415a8105cfefa7b3234b1d287a00cf6.patch` | `93b0faa986a37af1182d794ec5151aaba415a8105cfefa7b3234b1d287a00cf6` |

Base: main `ffb877679919cf4a6a523db5e0d0d50514b706d9`.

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
