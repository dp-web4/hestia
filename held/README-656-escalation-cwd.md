# held/: hestia#656, escalation detail carries write-time cwd evidence. NOT applied

| file | sha256 |
|---|---|
| `0ab481325d00a0c4c52cae4504d049670bb0e7beb15873401c51b95e9218c85e.patch` | `0ab481325d00a0c4c52cae4504d049670bb0e7beb15873401c51b95e9218c85e` (base main `5be95c504b0cc7bb4aa2ba38ee7cf81c9d793667`) |

This is the second cut. The first (`57d63986…0b55`, base `59f2478e`) is superseded and no longer applies:
#1753 changed `claim_self_write` (deliberate escalation, `refusal_rule`) under it. Reviews of the first hash do
not carry over. What changed against the first cut is listed under "Second cut" below.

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
  `builtin cd` and a `cd` into a missing directory report `UNKNOWN`.
- The same patched test against the UNPATCHED modules **fails** (`claim-carries-event-cwd`,
  `relative-write-claim-carries-fallback-cwd`), so the checks are reached.
- Real-Bash differential of `effective_cwd`: **51 shapes, 0 wrong**. Each shape is run under `bash -c` in a
  scratch tree and the directory where the file landed is compared with the claimed one. It includes the five
  shapes above, their neighbours, symlinked directories and redirects on the `cd` itself.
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
  Not run: macOS, zsh.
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
