# held/: hestia#1227, a substituted command is judged like the command it is. NOT applied

| file | status |
|---|---|
| `c7b0acd2a17be9d3984c202d45389e9cbcb53bc4e4ab939b566acc3550ccc5c1.patch` | **current**, base main `cc4c2f3d4a33d9ecf404f044485f9c5b3bc29dce`. The file name is its sha256 |
| `e513d7f58ac4cbbefcc10f67c5e00a38848e6f7c2046669e4d3dfd5fad3dd4de.patch` | **superseded, do not apply** (#1755, base `e058b3f4`). Remove it in the commit that applies the current one |

The patch changes the closure source, its `hooks-gt` mirror and six manifests, and adds
`tools/closure_quoted_substitution_test.py`. Nothing here is applied. The history of the #1755 cuts is
in this file at `cc4c2f3d`.

**This is new logic, not a re-cut of the reviewed edits. No earlier GO carries over.** #1577, #1580,
#1582 and #1591 landed after #1755 and changed the same functions, which is the case Nova's final
#1755 review said needs a source re-cut and a fresh logic review.

## The defect

Bash runs the command inside a substitution however it is spelled. The walker resolves it only in the
unquoted `$( … )` spelling, where `(` and `)` are separators. Inside double quotes, in backticks, in a
process substitution and in the body of an expanding heredoc, the inner command stays glued in one
word or is stripped, and its write is never seen. The same gluing hides paths from the out-of-grammar
vocabulary scan.

## What changed since #1755, and why

#1755 rewrote each substitution in place into the unquoted spelling and walked the result as well,
unioning the two walks. The additive second walk is kept. The in-place rewrite is not:

1. **It now refuses ordinary reads.** Since #529, a command word nothing models is out of grammar.
   Rewriting in place puts the text that FOLLOWS a substitution in a command's position, so a read of
   a gate file through a computed prefix, or a status line with a date in it, became a write. On this
   base #1755's logic refuses 25 rows of the new test that must be allowed.
2. **Nova's P2 on #1755 was never addressed.** When one walk ended out of grammar, targets the other
   had resolved were dropped, so a write that main sees could become `none`. The out-of-grammar signal
   now carries them, and they keep the ordinary write rule and landing.
3. **Its quote walk lost its place** on several common constructs (a length expansion, a `case` arm, a
   body that opens with a subshell, an apostrophe in a nested heredoc, two heredocs on a line). With
   the above, it misses 47 write rows of the new test.

Now each substitution is replaced by one opaque word, and the command inside it is judged by the same
function, recursively, with the directory, functions and links that stand at the point where Bash
would run it. The word around it stays a word.

- `_SubstitutionLift` finds where each substitution starts and ends, following Bash's nesting:
  quotes, parameter expansion, arithmetic, comments, heredocs and `case` arms. **Where it is unsure it
  raises, which is out of grammar.** Nesting is limited to 6 and re-scanning is bounded, because a gate
  that times out has not answered.
- `_bash_write_targets` walks the command as written exactly as before, then adds. A command with no
  substitution takes the old path unchanged.
- An undecidable command inside a substitution is judged on its own words and directory when it names
  everything itself. If an expansion, a function or a shared stdin could supply a name, the whole line
  is the haystack, as it is for any other out-of-grammar command.
- The vocabulary scan sees the words of substituted commands. Heredoc text inside one stays data, so a
  commit message that names a gate file is still not a mention of it.

**On the "one quote model" rule** (`_tokenize`): this is a second quote walk, as in #1755. shlex alone
still decides the command as written; the second can only add. That argument is the first thing to review.

## Verification

CBP, Linux, Bash 5.2, base `cc4c2f3d`. Every run used the closure the builder generates, loaded in
memory. Governed spellings went to `classify()` as strings; Bash ran the same spellings with a neutral path.

| check | result |
|---|---|
| new test, candidate | PASS, 8 tests, 848 checks |
| same test, main's closure | 266 fail, 241 of them writes classified as something else |
| same test, #1755's logic on this base | 132 fail: 47 missed writes, 25 false refusals, the rest rule, landing and format checks |
| `mutants.py`: 54 single-branch removals | 54 killed |
| 20 existing closure, grammar, claim and gate suites, closure preloaded | same results on main and candidate, all pass |
| verdicts, main against candidate: 13,842 commands from those suites, the docs, scripts and workflows | 0 weaker; 1 newly refused (a line of prose with a gate file name in backticks) |
| the 1,287 of them holding a substitution, each followed by a read of a gate file | 0 weaker; 96 newly refused (see below) |
| builder | strict reconstruction of 9 files; second build byte-identical; `git apply --check` passes |

**Not run:** the seat-boundary and decide-contract suites with the patch (they start the real shims,
which read the tree), the large #1755 and #1615 real-Bash differentials, macOS Bash 3.2, zsh, a live
gate, cargo. CI on this PR does not exercise the patch either, because nothing is applied.

### Newly refused

Both kinds are already refused on main when the same inner command is written without the quotes.

- An unmodelled command given a substitution that names a gate file: posting a gate file's text
  through `--body "$(cat …)"`. Main already refuses it with an absolute path.
- A quoted substitution running an unmodelled command that takes its names from variables, on the same
  line as a read of a gate file. Of the 96, main refuses the plain form of 93; the other 3 are
  unterminated fragments of scripts. Splitting the line in two avoids it.

## Limits

- A read through a quoted substitution is still `none`, not `read`, as on main.
- A heredoc operator spelled inside quotes or a comment (#485, described in the #1577 thread).
- A `cd` that may not run (#1226); a function whose relative target depends on a later `cd` (#1839).
- Paths that reach a write through a variable (#1092), or glued to `NAME=` in the scan (#829).
- `env -S` / `--split-string` (#1735); wrappers matched by basename (#1847).
- Substitutions built at run time (#628, #1225), and zsh-only forms such as the `(e)` flag.
- Bash 5.3's in-shell `${ …; }` is not parsed: it fails closed.

## Apply

A separate, exact-byte governed act for dp. From the repository root at a main whose closure source
and `hooks-gt` manifests are still those of `cc4c2f3d`:

```
git apply --check held/c7b0acd2a17be9d3984c202d45389e9cbcb53bc4e4ab939b566acc3550ccc5c1.patch
git apply held/c7b0acd2a17be9d3984c202d45389e9cbcb53bc4e4ab939b566acc3550ccc5c1.patch
python3 tools/hooks_gt.py check && python3 tools/closure_quoted_substitution_test.py
```

If main has moved, rebuild: `python3 held/build-1227-quoted-substitution/build.py <worktree> <out dir>`.
Changed manifests alone need a parity check; a changed closure source needs its logic reviewed again.

`closure_patch.py` beside the builder holds the anchored edits. `mutants.py <closure_rev.py> <scratch dir>`
repeats the mutation run.

## Accountability self-audit

```
surface: governance-closure write classification   act: classify a Bash command that writes through a substitution
S: high/irreversible [construct: a missed write can replace a gate entry or the shared closure]
R: n/a [construct: no new caller authority or reachability check]
W: pass [construct: claim identity and escalation authority are unchanged]
O: pass [construct: the second walk runs inside the same pre-act classification]
A: pass [construct: a newly seen write reaches the same refusal and escalation record]
V: present [construct: writes that were silently admitted now enter the existing escalation route]
verdict: PASS for archive review; governed activation remains separate
```
