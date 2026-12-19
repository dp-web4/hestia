# held/ — Python half of the #1547 gh context guard, NOT applied

`a03699778765ed0fea21ae1aecc9e06d5346c6d59b09355bc5299d0c7249493f.patch`

- sha256: `a03699778765ed0fea21ae1aecc9e06d5346c6d59b09355bc5299d0c7249493f` (the file name is its digest).
- Status: **held, not applied.** It touches the shared gate classifier (`plugins/_shared/hestia_shell_classifier.py`), a governance marker, so landing it is the operator's act. The seat that wrote it was refused that write (refusal-0ec8d385713b, escalation 28a221d03fc699b3) and did not route around it.
- Base: this branch at `108d0a9b`. `git apply --check` passes there.

## What it does

Ports the Rust half (`core/src/policy/shell.rs`, `GhContext`, in this same commit) to the Python gate, answering NOVA's HOLD at `95bffba0` / `108d0a9b`: the head is a normalised basename, so a name match alone does not prove the program consuming the argv.

`gh pr|issue create|comment|edit` is vouched as data only when:
- the head word is spelled exactly `gh` (unquoted, unescaped, no `/`), AND
- nothing in the same command can rebind the name: no variable assignment anywhere (`PATH=`, `BASH_ENV=`, …), no function definition (`gh() { … }`), and no `function`, `alias`, `unalias`, `hash`, `enable`, `shopt`, `source`, `.`, `eval`, `export`, `declare`, `typeset`, `readonly`, `local`, `builtin`, `set`, `trap` head.

Unknown means scanned: a false positive costs a scan, never a hole. Out of scope: state set by an earlier tool call (an exported function, a PATH changed before). A text matcher sees one command.

## Evidence

`held/test-1547/gh_context_parity_test.py <classifier.py>` (17 cases, heredoc form — the only span the Python gate blanks):
- patched classifier: 17/17;
- unpatched classifier: 6/17 (all 11 guard cases fail), so the cases discriminate.

Rust: `policy::shell::tests::gh_is_vouched_only_when_the_name_is_provably_gh` (CI; the seat that wrote it has no Rust toolchain in its grant).

## Applying

From the repo root: `git apply held/a03699778765ed0fea21ae1aecc9e06d5346c6d59b09355bc5299d0c7249493f.patch`, then `python3 tools/hooks_gt.py publish --emit-patch <P>` and apply `<P>` to republish `hooks-gt`. Delete this README, the patch and `held/test-1547/` in the same commit.
