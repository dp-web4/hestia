# held/: hestia#622, a committed deny carries its chain hash. NOT applied

| file | sha256 |
|---|---|
| `bf33fc0f6aa01d3f08b754465f84183cd5e801e4ea89a49e2c1906e54e31e0d6.patch` | `bf33fc0f6aa01d3f08b754465f84183cd5e801e4ea89a49e2c1906e54e31e0d6` (base main `1f5ad1565a0bf1e80e38b4abdaedcf738475bb6d`) |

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
  mentions an appeal only to explain that it cannot help.
- An uncommitted deny preserves main's existing anomaly classification and renders `UNRECORDED — the deny
  stands.` followed by retry guidance. Only remedy sentences that require a chain hash or `deny_hash` are
  withheld; hash-free scope routes and legitimate warnings not to appeal remain visible. Daemon-composed reason
  text is filtered by the same rule,
  so it cannot advertise an unavailable appeal above the UNRECORDED line.
- The deny still stands when recording fails; this patch does not create a synthetic appeal route. A later
  committed record can supply a real appeal hash after the member retries.

## Verification

On base `1f5ad156`, with the generated gate supplied through the tests' documented overlay seam:

- `one_gate_decide_contract_test.py`: **PASS, 28 contract tests + 31x4 shim-parity cells**. New cases cover a
  direct committed deny, a direct uncommitted deny, both C11 replacement-deny receipt outcomes, and an allow.
  An unrecorded `mrh.path` rendering retains `hestia_request_scope`, `hestia_scope_status`, and its explicit
  negative appeal guidance while fabricating no hash. Every current non-appeal remedy, the C11 replacement
  denial, and a synthetic future fault whose remedy says "do not appeal with hestia_appeal" render a committed
  hash as evidence without an appeal imperative; the society-law remedy retains the appeal route. An unrecorded
  daemon-composed appeal sentence is dropped while preserving the denial itself. A direct unrecorded decided deny keeps main's non-anomaly
  classification. Without the overlay, the revised suite fails at the missing `GateDecision.deny_hash` attribute.
- `seat_gate_boundary_test.py`: **PASS, 19 tests x 5 seats**. Every real shim exposes a committed deny hash as
  evidence, not an appeal imperative; daemon-down denials say unrecorded, contain no hash-dependent appeal
  remedy, and preserve each seat's existing decided-deny channel.
- The isolated real-daemon arm was not run (`HESTIA_DECIDE_CONTRACT_ENDPOINT` unset); no live daemon was touched.
- `git apply --check` passes. The builder strictly reproduces all nine patch files from HEAD, including the
  hooks-gt copy and five manifests.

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
