# held/ — the governed half of #1874 (harness retirement), NOT applied

`88da221e1529321d719384db6d388dc66b9f123ff769d4fed2c6907f78e3aeef.patch`

- sha256: `88da221e1529321d719384db6d388dc66b9f123ff769d4fed2c6907f78e3aeef`. The file name is its digest, so `sha256sum held/88da221e*.patch` proves it.
- Status: **held, not applied.** `deploy/install-members.sh` is a governance-closure exact path (`LITERAL_FLOOR`), so the seat that wrote this was refused the write (`gate.self_access`, rule governance-closure-write) and did not route around the refusal. Landing it is the operator's act: one reviewable `git apply` from the repo root.
- Base: branch `nomad/harness-retirement` at `2b8f42d1` (on `origin/main` `c5a2e806`). `git apply --check` passes there. With `core.fileMode=false` git prints "has type 100644, expected 100755" for both files; that is the worktree setting, not the patch. The patch keeps both files at 100755 and adds no new file.
- Diffstat: 2 files, +128 −2.
  - `deploy/install-members.sh` (+45 −2):
    - the registration preflight reads each member's `retired` block through the registrar's own `retirement_of()`, so the two cannot disagree. A retired member is logged `RETIRED <m> — …; not installed` and skipped: nothing of it is installed, refreshed or recorded in `current-build.json`. A malformed block is `FATAL` before any member file is written.
    - the REGISTER step passes `HESTIA_OPERATOR_KEY`: the environment's own value, else `$HESTIA_HOME/operator.key` when that file exists (the seat-document step's convention). No new key handling: the registrar hands it to `hestia member`'s own `--key`.
    - every `UNGOVERNED`, `NOT-WIRED` and `RETIRE-ID` line from the registrar is repeated on stderr as `WARN:`.
  - `tools/register_members_test.py` (+83 −1): `INSTALL_MEMBERS`, the installer the end-to-end tests copy (`_e2e_root` uses it too), and two tests that need the patched installer:
    - `test_install_members_never_installs_a_retired_member_and_unwires_it`
    - `test_install_members_refuses_a_malformed_retirement_before_any_write`

  The test change rides in the patch so the branch stays green until the installer lands.

## What the committed half already does

Commit `2b8f42d1` holds everything that is not a governance surface: the `retired` block in `plugins/gemini/expects.json` (date 2026-12-23, `replaced_by: antigravity`, ref `#1874, #1746`, `binary: gemini`), the retirement logic in `deploy/register-members.py`, the inventory and dashboard states, the seat seeder skip, and 9 registrar tests plus inventory and seeder tests. Without this patch the registrar half already works on a deploy: `--plan` gives no gemini rows and REGISTER unwires it. But the installer's own member loop still refreshes gemini's installed hook files where gemini is still registered, and records them in `current-build.json` for that one run, until this patch lands. Those files are inert once REGISTER unwires them in the same run, and the next run does not see gemini as registered.

## What was verified, and what was not

Verified before the patch was cut:

- `tools/register_members_test.py` 100/100 on the committed tree, including the 9 retirement tests. One of them checks that removing gemini's lines from `~/.gemini/settings.json` leaves antigravity's `~/.gemini/config/hooks.json` byte-identical, both through a reconcile and through `--remove --member gemini`.
- With the test-module installer pointed at the STAGED patched installer (`INSTALL_MEMBERS` set by a scratch runner, nothing written under `deploy/`), these pass: the two new tests, `test_install_members_end_to_end_in_an_isolated_home`, `test_install_members_reports_a_foreign_narrow_gate_and_widens_an_owned_one` and `test_install_names_the_seat_document_step_and_never_fails_on_it`. As a control, the two new tests fail against the unpatched installer.
- `bash -n` on the staged installer.
- `plugins/agent-inventory/test_inventory.py`, `tools/seed_seat_config_test.py`, `plugins/_shared/member_install_surface_test.py`, `hestia_governance_closure_test.py`, `seat_gate_boundary_test.py`, `tools/hooks_gt.py check`, `deploy/from-main/gate_preflight_test.py`, `registration_resolver_test.py`, `fleet_manifest_test.py`, `daemon_warmup_roster_test.py`, `installer_derives_target_test.py`, `installer_shared_engine_test.py`, `ci_test_coverage_test.py`, `discover_pane_contract_test.py` and `retire_control_contract_test.py`, all green on the committed tree.

NOT verified:

- the patch applied in a real tree (that write is the operator's), so the full `register_members_test.py` has not run with both halves together;
- `tools/dashboard_no_undef.mjs`: it needs a node module this host does not have;
- the local `hestia member retire` call against a real daemon. It was tested with a stub `hestia` that records its argv (`member --key K retire --key K --reason … --ref … gemini`, the form measured on nomad), and with the stub refusing.

## After applying

Run every test listed above, plus `tools/shebang_exec_bit_test.py` after the commit (it compares HEAD). Expect `tools/register_members_test.py` at 102/102. Delete this README and the patch in the same commit that applies it. `/home/dp/ai-agents/apply-hestia-harness-retirement.sh` does all of this.
