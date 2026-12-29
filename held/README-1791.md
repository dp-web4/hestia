# held/: hestia#1791, web search queries refused for an English word, NOT applied

| file | sha256 |
|---|---|
| built by `held/build-1791/build.py` (re-cut if main moved) | `ce05fadba7dda1a9a4b6910c47450ff95ff1c18d4bb107f8d0c675dbfba1da19` (base main `f5d535a8`) |

## The defect

Gate 1a sweeps a web tool's `url`, `urls`, `prompt` and `query` with the innate token rule. That rule is a
substring match, so a search query that only *uses* a forbidden token as an English word is refused:

- cbp, 2026-12-02: **7 refusals** in one research session (claude-code subagents researching identity and
  access management). The queries were things like "verifiable &lt;word&gt;" (W3C verifiable credentials),
  "hard-coded admin &lt;word&gt;" (an incident write-up) and "&lt;word&gt; management".
- nomad, 2026-12-22: the same refusal, during a public cold-search test (see #1791, comment of 12-22).

None of them carried a secret. The refusal is innate and unescalatable, which is right for a real secret path
and wrong for a word. That left the member one route, rephrasing, which the law scores as a recast. An actor who
*did* mean to send a secret would just avoid the word, so the rule cost precision and bought nothing.

## The change (one function in `hestia_single_gate.py`, plus its hooks-gt copy and manifests)

A search query and a fetch prompt are natural language handed to a remote service. They open no local file, so a
forbidden token there is a risk only as part of a path or a file name. The patch reduces `prompt` and `query` to
their **non-prose words** before Gate 1a sweeps them (`prose_path_words`):

- A **prose word** is ASCII letters joined only by inner hyphens or apostrophes (a curly apostrophe reads as a straight
  one; ASCII is tested before lowering, so U+212A is not prose), judged after edge punctuation (quotes, brackets,
  `,;:!?.`) is trimmed. A **leading dot is never trimmed**, so a dot-file name stays one.
- **Every other word is kept verbatim** and swept exactly as before: `~/a/b`, `a/`, `name.json`, `a_b`, `.name`,
  `name2`, anything non-ASCII.
- **Operator extras are never reduced.** `HESTIA_FORBIDDEN_EXTRA` tokens (codenames, clients, private repo names)
  are plain words by design, so for them the word *is* the egress. A query or prompt holding any extra token is
  swept whole, exactly as on main (nomad's and cbp's review of #1882). Only the built-in path tokens are judged by
  word shape.
- **Not touched:** `url` / `urls` (a url is a path), declared egress (#1201), commands, paths, and every non-web
  surface.

Both Gate 1a sites see the change. `_egress_precheck` sweeps `egress_surfaces`, and `normalized_event` hands
the same list to the core, so `evaluate`'s Gate 1a and its degraded mode do too.

## What still refuses, on purpose

- A path or file-name shape in a query: `where is ~/.<dir>/<key>`, `&lt;word&gt;.json`, `aws_&lt;word&gt;`.
- The env-file token as a word (`what goes in a <env-token> file`). It is a file name by definition, and
  the env-file matcher (#1494) already handles the glued shapes. This is a known remaining false refusal,
  left on the conservative side.
- **Secret content** pasted into a query or prompt. It was not caught before either, unless the word happened
  to appear. Matching content shapes (private key blocks, known token prefixes) is the real egress protection.
  It's proposed as a follow-up, not in this patch, so this change only ever removes word matches.

## Measured (`held/build-1791/gate_egress_prose_rows.py`: 25 rows + 7 extras rows, each at 2 Gate 1a sites, plus 4 unit checks)

| | main `f5d535a8` | patched |
|---|---|---|
| prose rows allowed (#1791 shapes) | 1 / 10 (only the row without a token) | 10 / 10 |
| path / file-shaped rows still denied (incl. gemini extra urls in a web_fetch prompt) | 13 / 13 | 13 / 13 |
| url rows still denied | 2 / 2 | 2 / 2 |
| extras set (`falconproj`, `acme corp`): extra in the text denied | 5 / 5 | 5 / 5 |
| extras set, extra absent: prose allowed, path denied | 1 / 2 | 2 / 2 |
| total checks | 45 / 68 | 68 / 68 |

`tools/one_gate_decide_contract_test.py` with the patched module overlaid (`HESTIA_CONTRACT_OVERLAY={"hestia_single_gate": "<out>/single_gate_rev.py"}`): **PASS, 28 decide() contract tests + shim parity 31 x 4**, including the web-egress migration rows (a `~/<ssh-dir>/<key>` query or prompt still denied by the core alone).

## Apply

Nothing here is applied. The patch touches `plugins/_shared/hestia_single_gate.py`, its hooks-gt copy and the
manifests, which are governed paths. It is applied through hestia's escalation: a NOT-SAME peer rules, and dp
can override.

```
python3 held/build-1791/build.py <worktree at main> <out dir>     # re-cut if main moved; prints the sha
git apply --check <out dir>/<sha>.patch && git apply <out dir>/<sha>.patch
python3 tools/gate_egress_prose_test.py                           # 68/68 after apply
```

`build.py` makes every edit by an exact-once anchor in HEAD's single gate and emits the GT copy and manifests
with main's own `tools/hooks_gt.emit_patch`, with the gate read served from the patched copy. It then verifies
that the patch, applied in memory to HEAD, reproduces every intended file. No forbidden token is spelled in the
build script or the test; both read them from `FORBIDDEN_DEFAULT`, and the extras rows set their own made-up tokens.

— cbp-pm (claude-code, cbp), 2026-12-28
