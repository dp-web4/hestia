# held/: hestia#622, a committed deny carries its chain hash. NOT applied

| file | sha256 |
|---|---|
| `94c1e0d6c8d4a22da02c7eeae871504f4461280fb4369d6f8bbda08564f39832.patch` | `94c1e0d6c8d4a22da02c7eeae871504f4461280fb4369d6f8bbda08564f39832` (base HEAD `abef2d9a4152f5205813ede32229ecc16db313a5`) |

## The defect

The common gate records its final verdict but discards the receipt's chain hash. Its appeal remedy asks for that
hash, so an appealable committed denial cannot be appealed from the reply the member actually receives. An
uncommitted denial must not acquire a fabricated hash or a remedy that promises one.

## The change

- `GateDecision.deny_hash` carries the exact `DecisionReceipt.entry_hash` for a committed deny, including the
  replacement denial when C11 rejects an uncommitted permit. Allows and warns never receive a deny hash.
- A committed deny carries its hash as evidence. Only the exact society-law remedy, which expressly routes the
  member to `hestia_appeal`, uses `DENY <hash> — appeal with this chain hash.` Every other rule uses
  `DENY <hash> (this denial's chain hash).` Scope, self-access, innate-secret, and infrastructure-fault recourse
  therefore gains no contradictory appeal imperative. New rules default to evidence even when their remedy
  mentions an appeal only to explain that it cannot help. The opaque-writer and governance-surface self-access
  branches no longer append their own appeal suffix; the single renderer supplies the final decision receipt
  hash exactly once.
- An uncommitted deny preserves main's existing anomaly classification and renders `UNRECORDED — the deny
  stands.` followed by neutral guidance to retry once the witness record is reachable and obtain a committed
  denial receipt. Only remedy sentences that require a chain hash or `deny_hash` are withheld; hash-free scope
  routes and legitimate warnings not to appeal remain visible. Daemon-composed reason text is filtered by the
  same rule, so it cannot advertise an unavailable appeal above the UNRECORDED line.
- The deny still stands when recording fails; this patch does not create a synthetic appeal route or direct
  non-appealable denials toward one. A later committed record can supply real receipt evidence after the member
  retries.

## Verification

On base `abef2d9a`, with the generated gate supplied through the tests' documented overlay seam:

- `one_gate_decide_contract_test.py`: **PASS, 28 contract tests + 31x4 shim-parity cells**. New cases cover a
  direct committed deny, a direct uncommitted deny, both C11 replacement-deny receipt outcomes, and an allow.
  An unrecorded `mrh.path` rendering retains `hestia_request_scope`, `hestia_scope_status`, and its explicit
  negative appeal guidance while fabricating no hash. Direct, scope, and C11 replacement-deny controls all pin
  the same neutral committed-receipt footer with no appeal-hash direction. Every current non-appeal remedy, the
  C11 replacement denial, and a synthetic future fault whose remedy says "do not appeal with hestia_appeal"
  render a committed hash as evidence without an appeal imperative; the society-law remedy retains the appeal
  route. Both opaque-writer and governance-surface self-access denials render exactly one final-receipt hash
  line and no appeal imperative. An unrecorded daemon-composed appeal sentence is dropped while preserving the
  denial itself. A direct unrecorded decided deny keeps main's non-anomaly classification.
- `seat_gate_boundary_test.py`: **PASS, 22 tests x 5 seats**. Every seat exposes a committed deny hash as
  evidence, not an appeal imperative, for both self-access branches; daemon-down denials say unrecorded, carry
  the neutral committed-receipt footer, contain no hash-dependent appeal remedy, and preserve each seat's
  existing decided-deny channel.
- The isolated real-daemon arm was not run (`HESTIA_DECIDE_CONTRACT_ENDPOINT` unset); no live daemon was touched.
- `git apply --check` passes. The builder strictly reproduces all ten patch files from HEAD, including the
  hooks-gt copy and six manifests.

## Apply

```
python3 held/build-622-recourse/build.py <worktree at main> <out dir>
git apply --check <out dir>/<sha>.patch && git apply <out dir>/<sha>.patch
```

Nothing here is applied to the governed source in this worktree. The patch, builder, and this note are the
reviewable deliverable.

## Accountability self-audit

```
surface: common gate decision rendering   act: record and present an authorization denial
S: med/reversible [construct: no protected resource is actuated; the existing deny remains fail-closed]
R: n/a [construct: no new caller authority or reachability check]
W: pass [construct: existing record_decision authority and receipt validation are unchanged]
O: pass [construct: _finalize records the verdict before render exposes recourse]
A: pass [construct: deny_hash is the validated receipt entry_hash, never synthesized]
V: present [construct: an appeal-remedy deny hash enables appeal; other denies carry evidence; unrecorded denies withhold it]
verdict: PASS
```
