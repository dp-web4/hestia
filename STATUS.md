# Hestia Status

## Public evidence · 2026-12-27

Reviewed [source f5d535a8b](https://github.com/dp-web4/hestia/tree/f5d535a8bdc9157a7367f0f8883419e640ce7a17). Hestia governs participating local agents. A1 provides cooperative checks and attributable records within a shared user domain. Check the relying party’s assurance requirement separately.

| Question | Evidence and limit |
| --- | --- |
| What shipped? | [v0.4.0, December 12 UTC](https://github.com/dp-web4/hestia/releases/tag/v0.4.0) covers the daemon, desktop builds and Android. The tag’s [VERSION](https://github.com/dp-web4/hestia/blob/v0.4.0/VERSION) and [Web4 pin](https://github.com/dp-web4/hestia/blob/v0.4.0/web4.pin) identify that build. Later changes on main require separate verification. |
| What was exercised? | The [app report](app/README.md) separates Linux CI from hands-on use and lists platform gaps. A build alone establishes neither successful installation nor daily use. |
| Which adapters are declared? | [Gemini CLI](plugins/gemini/expects.json) records retirement on December 23 and names [Antigravity](plugins/antigravity/README.md). [#1875](https://github.com/dp-web4/hestia/pull/1875) merged the retirement support. [#1874](https://github.com/dp-web4/hestia/issues/1874) tracks rollout. Verify each host before claiming migration. |
| What is still in progress? | [Pi](plugins/pi/expects.json) has adapter source on main. Its declaration alone cannot establish certification, active hooks or deployment. |

For a host claim, identify the installed revision, member registration and a recent outcome for that path. A recorded action and a policy decision answer different questions.

## Earlier snapshots

**November readiness and August maturity.** This file is a deliberately plain-text entry point for human and automated due-diligence readers. Dated capability evidence (a snapshot pinned to a source commit and measured-at time, not live state) and open work are indexed in [`docs/PRD_READINESS.md`](docs/PRD_READINESS.md); detailed historical maturity remains in the README's [Honest status](README.md#honest-status) section and in `docs/STATUS_AUDIT_2026-08-08.md`. This page adds a dated, reproducible activity statement that does not depend on GitHub's dynamically rendered counters.

Machine-facing repository discovery starts at [`AGENTS.md`](AGENTS.md); participant-side evaluation is deliberately separated from operator-facing product framing.

Current assurance ceiling remains **A1**: cooperative, same-UID governance that is tamper-evident and accountability-oriented, not a claim of adversary-proof enforcement. The repository documents known bypasses explicitly in `docs/GATE_BYPASS_CATALOG.md`.

Historical focus at the September activity snapshot: disposition delivery and escalation lifecycle coherence; Hub membership/public-governance surfaces for the AIC demonstration; contextual law, role authority, and adjudication; continued evidence-driven gate and fleet hardening.

<!-- activity-snapshot:begin -->
## Generated repository activity snapshot

**Generated:** 2026-09-03T05:15:00+00:00 (2026-09-02 America/Los_Angeles)

| Repository | Default-branch HEAD | HEAD commit time | Reachable commits |
|---|---|---|---:|
| **Hestia** | `25a736538c93` | `2026-09-03T04:59:06Z` | 1,514 |
| **Web4** | `53086c9f008d` | `2026-09-03T05:11:18Z` | 2,247 |

**Combined reachable default-branch history (Hestia + Web4): 3,761 commits.**

Method for the seeded lifetime counts: identify each repository's earliest reachable commit, compare it with the current default-branch HEAD, and include the root commit. The refresh tool uses the equivalent local-Git calculation `git rev-list --count <default-branch>` and also emits 7-day and 30-day windows when refreshed from full-history checkouts. HEAD SHA and commit time make every snapshot independently checkable.

Counts are evidence of repository activity, not a quality metric. `dp-web4/4-hub` is intentionally excluded because it is a filtered mirror of `dp-web4/web4`; including it would double-count upstream work.
<!-- activity-snapshot:end -->

## Retrieval note

A server-side or AI retrieval layer may cache GitHub's rendered repository page independently from repository file contents. If a UI-level commit counter disagrees with this dated snapshot, verify the named HEADs and derive counts from Git history rather than treating the rendered counter as authoritative.

The generator is `tools/update_activity_snapshot.py`.
