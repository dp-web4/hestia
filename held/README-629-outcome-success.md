# held/: hestia#629, explicit process failures reach outcome.success. NOT applied

| file | sha256 |
|---|---|
| `e4e1dfe9484e6d75bccf340739e0f4ddf7fdb6ed25fb0f61020ab930ca946409.patch` | `e4e1dfe9484e6d75bccf340739e0f4ddf7fdb6ed25fb0f61020ab930ca946409` (base main `af3ab16fb884064bff24110fabb8d08519839756`) |

## The defect

The shared outcome witness returned `success=True` whenever the tool envelope lacked an error flag. A command
that ran and exited nonzero is a well-formed tool call, so its process failure never reached the outcome record.

## The change

- `derive_success` recognizes numeric `exit_code`, `exitCode`, `returncode`, and `return_code` fields, including
  signed ASCII numeric strings and JSON-encoded response objects. Booleans are not process statuses. Structured
  status now decides before rendered text: structured zero is success even with `Exit Code: 1`, and structured
  nonzero is failure even with `Exit Code: 0`. Malformed strings keep the legacy fallback rather than raising.
- Gemini shell results with a documented `llmContent` / `Exit Code: N` footer are recognized for native shell
  tools, including signed statuses. The last numeric label wins, so footer precedence holds only when that footer
  is numeric. A signal/abort footer of `(none)` is not a process status; an earlier label printed by the command
  can then be mistaken for the outcome. `returnDisplay` and Codex-shaped strings are synthetic parser controls:
  no captured live payload confirms either shape, and live Codex label placement remains open. Arbitrary unlabeled
  numbers are ignored, non-ASCII digits are not accepted, and oversized numeric labels keep the legacy fallback
  rather than raising.
- Nonzero status records `success=False` with `exit status N` and bounded stderr detail when available. Explicit
  interruption also records failure. Zero, stderr-only warnings, and missing status evidence keep their existing
  behavior; no status is inferred from an ordinary error message.
- The existing `PostToolUseFailure` and envelope-error paths are unchanged.

This is deliberately narrower than a claim that every outcome is now known: a harness that omits act-level status
still gets the legacy best-effort answer. Denied-act decision records and live historical census work are separate
from this patch. The UNKNOWN wire/model for ambiguous output labels remains an owner-level design decision, and
Claude failure-event registration remains with #1628; this update does not settle either one.

## Verification

On base `af3ab16f`, with the generated core loaded from the scratch overlay:

- `hestia_witness_core_test.py`: **ALL CHECKS PASSED**. Structured field spellings, documented Gemini `llmContent`,
  synthetic `returnDisplay` and Codex-shaped strings, numeric-label precedence, structured zero/nonzero precedence,
  signed statuses, malformed strings, non-ASCII digits, oversized statuses, and four end-to-end
  `hestia_record_outcome` calls all pass. The outcome records join the gate's original action.
- `hestia_witness_receipt_test.py`: **ALL CHECKS PASSED**.
- `tools/hooks_gt.py check`: clean on the base. Independent builder runs produce a byte-identical patch, and the
  builder strictly verifies all nine patch files, including the hooks-gt copy and six manifests.
  `git apply --check` passes and the patch filename matches its SHA-256.
- No captured live Gemini `returnDisplay` or Codex payload was available. No real-daemon arm was run in this
  mechanical re-cut.

## Apply

```
python3 held/build-629-outcome-success/build.py <worktree at main> <out dir>
PYTHONPATH=plugins/_shared python3 <out dir>/hestia_witness_core_test.py
git apply --check <out dir>/<sha>.patch && git apply <out dir>/<sha>.patch
```

Nothing here is applied to the governed source in this worktree. The patch, builder, and this note are the
reviewable deliverable.

## Accountability self-audit

```
surface: outcome success derivation   act: record an already-completed act's process outcome
S: med/reversible [construct: post-hoc evidence only; no new protected act or permit]
R: n/a [construct: no new caller authority or reachability check]
W: pass [construct: existing witness identity and action-id joins are unchanged]
O: n/a [construct: outcome recording remains after the act; preflight order is unchanged]
A: pass [construct: explicit status and bounded error ride the same outcome record]
V: n/a [construct: no new permit path; existing gate escalation is unchanged]
verdict: PASS
```
