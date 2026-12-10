# held/: hestia#629, explicit process failures reach outcome.success. NOT applied

| file | sha256 |
|---|---|
| `ecfce79cb383ed85d14f5ab2a4bbecfb8455569c7705f8500269218b5cb7322e.patch` | `ecfce79cb383ed85d14f5ab2a4bbecfb8455569c7705f8500269218b5cb7322e` (base main `1f5ad1565a0bf1e80e38b4abdaedcf738475bb6d`) |

## The defect

The shared outcome witness returned `success=True` whenever the tool envelope lacked an error flag. A command
that ran and exited nonzero is a well-formed tool call, so its process failure never reached the outcome record.

## The change

- `derive_success` recognizes numeric `exit_code`, `exitCode`, `returncode`, and `return_code` fields, including
  signed ASCII numeric strings and JSON-encoded response objects. Booleans are not process statuses. Structured
  status now decides before rendered text: structured zero is success even with `Exit Code: 1`, and structured
  nonzero is failure even with `Exit Code: 0`. Malformed strings keep the legacy fallback rather than raising.
- Gemini shell results with a documented `Exit Code: N` footer are recognized for native shell tools, including
  signed statuses. The last label wins, because Gemini's footer follows anything the command printed. Synthetic
  Codex-shaped strings exercise the same parser, but no live Codex `PostToolUse` payload was available; this is
  not live Codex coverage, and Codex label placement remains an open compatibility question. Arbitrary unlabeled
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

On base `1f5ad156`, with the generated core loaded from the scratch overlay:

- `hestia_witness_core_test.py`: **ALL CHECKS PASSED**. Structured field spellings, Gemini `llmContent` and
  `returnDisplay`, synthetic Codex-shaped strings, final-footer precedence, structured zero/nonzero precedence,
  signed statuses, malformed strings, non-ASCII digits, oversized string and `llmContent` statuses, and four
  end-to-end `hestia_record_outcome` calls all pass. The outcome records join the gate's original action.
- Against reviewed head `93cb38bd`, the revised suite raises the reported 4300-digit `ValueError` at the new
  5000-digit arm. Against the unpatched base it fails **exactly 16 failure-evidence checks**; the new oversized
  fallback arms pass there.
- `hestia_witness_receipt_test.py`: **ALL CHECKS PASSED**.
- `decision_witness_contract_test.py`: **PASS, 20 tests**. The isolated real-daemon arm was skipped because its
  endpoint was unset.
- `closure_read_tool_names_test.py`: **PASS, 8 tests**. `one_gate_decide_contract_test.py` with the generated core
  overlay: **PASS, 25 tests + 31x4 shim-parity cells**; its real-daemon arm was also skipped because its endpoint
  was unset.
- `tools/hooks_gt.py check`: clean on the base. The builder strictly reproduces all eight patch files, including
  the hooks-gt copy and five manifests. `git apply --check` passes and the patch filename matches its SHA-256.
- Ruff was not available (`No module named ruff`).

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
