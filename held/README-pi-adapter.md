# held/ — the governed half of the Pi adapter, NOT applied

`c8d5950c0d3ad4f8cb831fb70033c2fcacbfcfc0db14009548c07de828e29923.patch`

- sha256: `c8d5950c0d3ad4f8cb831fb70033c2fcacbfcfc0db14009548c07de828e29923`. The file name is its digest, so `sha256sum held/c8d5950c*.patch` proves it.
- Status: **held, not applied.** Every file it touches is a governance marker (`plugins/*/hooks`, `plugins/_shared`), so the seat that wrote it was refused the write (`gate.self_access`, rule governance-closure-write) and did not route around the refusal. Landing it is the operator's act: one reviewable `git apply` from the repo root.
- Base: `origin/main` at `c5a2e806`. `git apply --check` passes there.
- Diffstat: 8 files, +971 −2.
  - `plugins/pi/hooks/hooks.json` (new, +32): the registration template.
  - `plugins/pi/hooks/index.ts` (new, +288): the Pi extension that is Pi's missing hook engine (it decides nothing; see its header).
  - `plugins/pi/hooks/pre_tool_use.py` (new, +371): the certified shim. Template sections 0, 1 and 4 byte-identical (`_load_projection` cca6c6ca, `_authority_dir` 92b53007, `_load_gate` 2226ad10, `_emergency_block` 29e2591c, `main` 111a36c5).
  - `plugins/pi/hooks/witness.py` (new, +231): codex's witness shim with the two identity lines changed.
  - `plugins/_shared/SHIM_LEDGER.md` (+17): the `pi` section, with current hashes.
  - `plugins/_shared/hestia_governance_closure.py` (+12): `pi` in `MEMBER_INSTALL_DECLARATIONS` (mirrors `plugins/pi/expects.json`, which `member_install_surface_test.py` pins), and in `LITERAL_FLOOR` the dir markers `.pi/agent/extensions` and `.pi/extensions` and the exact paths `.pi/agent/settings.json` and `.pi/settings.json`.
  - `plugins/_shared/seat_gate_boundary_test.py` (+20): `pi` as a seat (`SEATS`, `ANOMALY_CHANNEL`, `native`, and `run` filling the session cwd Pi always sends).
  - `plugins/_shared/shim_structure_test.py` (+2 −2): `pi` in `SHIMS`.

## Why the closure change

Pi loads every `.ts`/`.js` under `<agent dir>/extensions/` and a trusted project's `.pi/extensions/` into its own process at start, with the agent's permissions and no `tool_call` in between, and `settings.json` can add extension paths and packages. The bridge itself lives there. Without the change, a Pi agent can overwrite the bridge or drop a new extension, and the gate allows it: measured by `plugins/pi/tests/pi_e2e_conformance.py` (row `self-write-bridge`, `gate.allow`) and by `plugins/pi/tests/gate_contract_test.py` section A1 (4 rows red). The dir markers also bind every other seat on the same host, which is intended: they are governance surfaces wherever Pi is installed.

## What was verified, and what was not

**Revision 2 (c8d5950c, after the mcnugget-claude NOT-SAME review on #1869).** Two changes to `index.ts` only; the other seven files are byte-identical to revision 1 (69bd2528):
- `runHook` settles from the timeout callback (after the group SIGKILL, it destroys our pipe ends and unrefs the child), so a descendant that `setsid`s and holds stdout can no longer keep `close` from firing and hang the call. The witness uses the same runner.
- With no Pi session id, the `tool_use_id` session half is one random id per process (`no-session-<uuid>`), not the shared `no-session`, so the witness cannot join across sessions.

The rows below were measured on revision 1. Revision 2 was checked only by `git apply --check` and by reading it; the e2e matrix and the contract test have not been re-run on it (re-staging the hook bytes needs a write the seat's gate refuses as out-of-grammar).

Verified against the staged bytes this patch was cut from (not against an applied tree):

- `plugins/pi/tests/gate_contract_test.py` with `HESTIA_CONTRACT_SHIMS` pointing at the staged hooks: all rows pass except section A1, which needs the closure change.
- `plugins/pi/tests/pi_e2e_conformance.py` (real Pi AgentSession, Pi's faux provider, the built `pi` CLI, stub daemon): every claimed row passes; the one open gap is the bridge self-write, which needs the closure change.
- `tools/shim_ledger_check.py --ledger <staged ledger> --gate pi=<staged shim>` plus every other seat: ok.
- `tools/gate_collapse_meter.py` per-seat measurement of the staged shim: 0 forked, 238 law-bearing sloc by the meter's lexical rule (about 2.9%, between codex's 2.2% and antigravity's 4.0%).

NOT verified, because each needs the patched governed files in place and the seat that cut the patch may not write them:

- the closure change itself (any file named `hestia_governance_closure.py` is closure wherever it lives, so no staged copy was made);
- `member_install_surface_test.py`, `seat_gate_boundary_test.py`, `shim_structure_test.py`, `hestia_governance_closure_test.py` on the patched tree;
- `tools/hooks_gt.py check`: `pi` is declared (its `expects.json` landed) but not published. After applying, publish with `python3 tools/hooks_gt.py publish --emit-patch <file>` and apply that patch as well; until then `hooks_gt.py check` reports `pi: declared but never published`.

## After applying

Run `plugins/pi/tests/gate_contract_test.py` (expect all pass), `plugins/_shared/member_install_surface_test.py`, `plugins/_shared/seat_gate_boundary_test.py`, `plugins/_shared/shim_structure_test.py`, `tools/shim_ledger_check.py`, `tools/gate_collapse_meter.py` (pick a `--max-seat-pct pi=` pin from the measured value), and `tools/hooks_gt.py check` after publishing. Delete this README and the patch in the same commit that applies it.
