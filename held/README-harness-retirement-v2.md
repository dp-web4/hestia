# held/ — the second governed half of #1874 (harness retirement), NOT applied

Two patches. Each file name is its sha256, so `sha256sum held/<name>.patch` proves it. Both are
governance-closure writes, so the seat that wrote them did not apply them: landing them is the
operator's act. `/home/dp/ai-agents/apply-hestia-harness-retirement-v2.sh` does all of the steps below.

## 1. `4f291a604bdfee6341a058cb5cafe7c4eba4f3b0eaf18ac5679ac90fad37bbea.patch`: installer fix

`deploy/install-members.sh` (+12 −22). **This fixes a bug in 9f230e61** (the first held patch, applied
locally by dp and never pushed). That patch's retirement probe exited **1** for "retired", and Python
also exits 1 on any uncaught exception. In a tree where the probe could not load its reader
(`deploy/register-members.py`, absent from the installer tests' fixture repos), every member read as
retired and was skipped. Measured: `tools/installer_derives_target_test.py` and
`tools/installer_shared_engine_test.py` both went red on 9f230e61 (no `current-build.json`: nothing
was installed). The earlier README said both were green "on the committed tree", which was true only of
the tree before the patch: they were never run against the patched installer.

The fix:
- the probe is now `tools/registration_resolver.py --retired <expects.json>`. That is the installer's
  existing reader, which every fixture already copies. Its codes are 0 active, 10 retired, 11
  malformed;
- any other code is fatal, named the way the installer already names a resolver failure
  ("canonical registration resolver failed (rc=N)").

`retirement_of` moved into the resolver unchanged, with the ungoverned half committed beside this README.
`deploy/register-members.py` now imports it from there, so the installer and the registrar still share
one reader.

## 2. `2ec43f4d5a011f1aa4ad7cb5f63c062ee5232429bdd7a5efaa52c567e511323e.patch`: the declaration is closure

`plugins/_shared/hestia_governance_closure.py` gets one new `LITERAL_FLOOR` dir marker,
`("plugins", "*", "expects.json")`. `hestia_governance_closure_test.py` gets
`test_member_declaration_is_closure_1874`, which covers:
- Write, Edit, cp and redirect onto an `expects.json` are writes;
- `cat` is not a write;
- a sibling README is not a write.

dp's ruling on #1875, 2026-12-23: "the operator retires a gate, or agent on operator's behalf
(verifiably)". A `retired` block unwires a harness on every host at the next deploy, and the gate is
path-based, so the whole declaration becomes governed. A new member is unaffected in kind, because
its `plugins/<member>/hooks` already needed the operator. Reading a declaration stays a read.

Because the closure module is published ground truth, the script regenerates `hooks-gt/` after
applying the patch, with `tools/hooks_gt.py publish --emit-patch` and then `git apply`. It then checks
the result with `hooks_gt.py check`.

## What was verified, and what was not

Verified before the patches were cut:
- `git apply --check` passes for both patches on this branch.
- `bash -n` passes on the staged patched installer, a scratch copy under a neutral name with nothing
  written under `deploy/`.
- With the test modules pointed at that staged installer (their `SCRIPT` and `INSTALL_MEMBERS` set by
  a scratch runner), these pass:
  - `installer_derives_target_test` 25/25, including `test_resolver_crash_is_fatal_not_an_empty_registration`;
  - `installer_shared_engine_test` 10/10;
  - `register_members_test` 102/102.
- The patched installer's added lines are byte-identical to the patch's `+` lines.
- On the committed tree: `registration_resolver_test` passes, with new `RetiredCliTests` covering the
  codes being distinct from a crash, malformed, unparseable, and live gemini reading retired.
  `register_members_test` is 102/102, and `gate_preflight_test` passes with its fixture now copying
  the resolver.

NOT verified:
- the closure patch's effect on the rest of the suite. A staged copy of the gate module would have to
  carry another name, so the script instead runs the FULL discovered suite after applying, and pushes
  only if it is green;
- the regenerated `hooks-gt/` tree. The script makes it and checks it.

Delete this README and both patches in the commit that applies them.
