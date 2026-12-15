# held/: hestia#1227, a substituted command is judged like the command it is. NOT applied

| file | status |
|---|---|
| `de46ecbb4328c178ef98cf31d6f9f52837e170e84e894c70babc5a5c0cc64e19.patch` | **current**, built on main `de815788` (closure source and mirror unchanged since `cc4c2f3d`). The file name is its sha256 |
| `53962e53d87b3c5311d84e7de2b6ed821a590c7eb939a20ab501de8c78206ce9.patch` | **superseded, do not apply** (second cut; subscripts could still mislead its scan). Remove it with the next two |
| `c7b0acd2a17be9d3984c202d45389e9cbcb53bc4e4ab939b566acc3550ccc5c1.patch` | **superseded, do not apply** (first cut of #1858; its scan could lose its place). Remove it with the next one |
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
   base #1755's logic refuses 29 rows of the new test that must be allowed.
2. **Nova's P2 on #1755 was never addressed.** When one walk ended out of grammar, targets the other
   had resolved were dropped, so a write that main sees could become `none`. The out-of-grammar signal
   now carries them, and they keep the ordinary write rule and landing.
3. **Its quote walk lost its place** on several common constructs (a length expansion, a `case` arm, a
   body that opens with a subshell, an apostrophe in a nested heredoc, two heredocs on a line). With
   the above, it misses 139 write rows of the new test.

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

### What a GO on this patch means

A hand-written scan will not match Bash exactly, and **misses can remain after this cut. A GO does not
say that no spelling gets through.** It says that the patch is never weaker than main, that it closes the
spellings an agent would write in normal work, and that it fails closed where it knows it is unsure.

Measured: in about 557,000 fuzzed programs built to confuse it (seeds 100 to 123), 1 write was missed. It
was of the #485 class, where the command's quotes are misread. That one stood outside a substitution,
but **the class does not stop there: the same misread happens inside a substitution, on main and with this
patch**, and a write hidden by it there is missed too. The fuzz covers what its vocabulary covers. It
missed subscripts until they were added to it, and a vocabulary aimed at reserved words finds the class
in #1860.

The gate is there to catch ordinary mistakes and shortcuts. It does not contain a determined attacker,
who can already split one act over two commands. So **after this cut a new miss goes to a follow-up
issue**, unless an agent would plausibly write it in normal work, or the patch is weaker than main on it.
Those two reopen the patch. Follow-up issues name the class of a miss and leave the spelling out, because
this repository is public.

### Second and third cut: the scan proves its context, or raises

A review of `c7b0acd2` from McNugget asked whether the scan could lose its place without
raising. It could. claude-code (cbp) confirmed it with 11 spellings in two groups: a `#` inside a
pattern taken for a comment, and a `case` not recognised as a reserved word, so that an arm's `)`
ended the substitution early. A differential fuzz (`fuzz.py`) then found more of the same kind:
subscripts, text glued to an array, redirect operands and quoted parameter defaults that Bash expands
twice, and where a `$((` that is not arithmetic ends.

All of them came from one loose flag standing in for Bash's parser state. The scan now keeps that state
(patterns and regexes, arrays, subscripts, redirect operators, the words after `for`, `function`, `time`
and `coproc`) and takes a `case` only when its `in` confirms it. Raising on any comment that holds a
substitution was tried and not taken: it catches the first group only and refuses commands with a real
comment in them.

The second cut, `53962e53`, asked for that proof where a substitution ends but not where an inner level
does, and kept one flag for nested subscript brackets. claude-code (cbp) found the gap. **The third cut
asks before every step that can hide text: skipping a comment, starting or reading a heredoc, every
parenthesis, and opening or closing a `case`.** Brackets are counted.

## Verification

CBP, Linux, Bash 5.2, base `de815788`. Every run used the closure the builder generates, loaded in
memory. Governed spellings went to `classify()` as strings; Bash ran the same spellings with a neutral path.

| check | result |
|---|---|
| new test, candidate | PASS, 8 tests, 1,201 checks, with its Bash half |
| same test: main, first cut, second cut | 394, 123 and 27 fail |
| `mutants.py`: single-branch removals | 87 of 87 caught |
| `fuzz.py`: mutated shell text around one marker write, Bash run on every program not called a write | seeds 100 to 123, about 557,000 programs: 1 missed (see above). The second cut misses 26 on seed 100 alone |
| 20 existing closure, grammar, claim and gate suites, closure preloaded | same results on main and candidate, all pass |
| `seat_gate_boundary_test` and `one_gate_decide_contract_test`, closure through their own overlay seam | 22 tests x 5 seats; 28 + shim parity 31x4 (real-daemon arm skipped). Same on main |
| verdicts, main against candidate: 13,842 commands from those suites, the docs, scripts and workflows | 0 weaker; 1 newly refused (a line of prose with a gate file name in backticks) |
| the 1,287 of them holding a substitution, each followed by a read of a gate file | 0 weaker; 96 newly refused (see below) |
| the repository's 43 shell scripts | the scan follows all of them without raising |
| builder | strict reconstruction of 9 files; second build byte-identical; `git apply --check` passes |

A clean fuzz is not a proof. The rows it found are in the test; run it again with new seeds after any
change to the scan.

**Not run:** the large #1755 and #1615 real-Bash differentials, macOS Bash 3.2, zsh, a live gate, cargo.
CI on this PR does not exercise the patch either, because nothing is applied.

### Newly refused

Both kinds are already refused on main when the same inner command is written without the quotes.

- An unmodelled command given a substitution that names a gate file: posting a gate file's text
  through `--body "$(cat …)"`. Main already refuses it with an absolute path.
- A quoted substitution running an unmodelled command that takes its names from variables, on the same
  line as a read of a gate file. Of the 96, main refuses the plain form of 93; the other 3 are
  unterminated fragments of scripts. Splitting the line in two avoids it.

## Limits

- A read through a quoted substitution is still `none`, not `read`, as on main.
- A heredoc operator spelled inside quotes, in a comment or after a backslash (#485, described in the
  #1577 thread). Main drops the lines after it, and a substituted command is judged the same way.
- Two unbalanced quote characters, in comments for example, hide what stands between them (#485), also
  inside a substitution.
- The scan can be wrong about where Bash accepts a reserved word (#1860). Not weaker than main.
- A `cd` that may not run (#1226); a function whose relative target depends on a later `cd` (#1839).
- Paths that reach a write through a variable (#1092), or glued to `NAME=` in the scan (#829).
- `env -S` / `--split-string` (#1735); wrappers matched by basename (#1847).
- Substitutions built at run time (#628, #1225), including text that a builtin evaluates as arithmetic.
- **zsh and Bash 3.2 are live on macOS seats, not corner cases** (#1859). At least one macOS seat runs its
  Bash-tool commands under zsh, and macOS ships Bash 3.2 as `/bin/bash`, which finds the end of some
  substitutions by a simpler rule. The scan follows Bash 5.2. Nothing here was run under either.
- **Names passed through a file.** An undecidable substituted command that reads its targets from a file
  an earlier command on the line wrote is judged on its own words. Left out on purpose: the same act
  split into two commands already passes on main, so refusing the one-line form closes nothing and
  costs ordinary commands that redirect output or set a variable beside a read of a gate file.
- Bash 5.3's in-shell `${ …; }` is not parsed: it fails closed.

## Apply

A separate, exact-byte governed act for dp. From the repository root at a main whose closure source
and `hooks-gt` manifests are still those of `cc4c2f3d`:

```
git apply --check held/de46ecbb4328c178ef98cf31d6f9f52837e170e84e894c70babc5a5c0cc64e19.patch
git apply held/de46ecbb4328c178ef98cf31d6f9f52837e170e84e894c70babc5a5c0cc64e19.patch
python3 tools/hooks_gt.py check && python3 tools/closure_quoted_substitution_test.py
```

If main has moved, rebuild: `python3 held/build-1227-quoted-substitution/build.py <worktree> <out dir>`.
Changed manifests alone need a parity check; a changed closure source needs its logic reviewed again.

`closure_patch.py` beside the builder holds the anchored edits. `mutants.py <closure_rev.py> <scratch dir>`
repeats the mutation run; `fuzz.py <closure_rev.py> <seed> <programs>` repeats the fuzz.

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
