# Hestia and AWS Greenlight: governing agents, and governing teams

**Status:** comparison note, 2026-12-01. It rests on AWS's public product page and user guide as read on that date, while Greenlight was in preview, and on this repository's own [status](../STATUS.md). Nobody here has run Greenlight. AWS's product will change; re-check before relying on any detail below.

## Short version

AWS Greenlight and Hestia agree on the starting point: an agent cannot be governed by instructions it may choose to ignore. Rules have to be explicit and enforced outside the agent's own reasoning.

They aim at different things.

- **Greenlight constrains agents.** It drafts policies, checks them with automated reasoning, and enforces them on tool calls at an AWS gateway or sandbox.
- **Hestia governs a team.** People, agents and mixed teams work under one set of rules, with the same roles, the same delegated authority, the same escalation paths and the same record.

An organization already has rules, roles, supervisors, escalation and audit. It should not need a second constitution because some of its workers are software.

## What AWS built

From AWS's documentation:

- **Authoring.** Greenlight drafts rules from your documented procedures and from calls your agent has already made. Nothing changes until a person approves a policy set.
- **Policy language.** Dogwood, an open source language that extends Cedar.
- **Verification.** Validation, simulation against recorded calls, whole-policy analysis, property checks "for every possible call", and generated test cases.
- **Enforcement.** At an Amazon Bedrock AgentCore gateway or in a Strands Box. Greenlight itself need not be online for enforcement.
- **Where it runs.** Inside a coding agent: Kiro, Claude Code or Codex.

AWS also publishes the limits of its analysis plainly, which is worth copying.

## Where AWS is ahead

- **Formal verification of policy.** Greenlight reasons about combinations of rules that tests miss. Hestia has self-tests, differential tests and a published [bypass catalog](GATE_BYPASS_CATALOG.md); it has no equivalent proofs.
- **Enforcement outside the agent's process.** A correctly configured gateway or sandbox contains an agent that does not cooperate. Hestia's current assurance grade is **A1**: cooperative, same-user, tamper-evident and not adversary-proof. Closing that gap is active work (see below).
- **Drafting policy from existing material.** Hestia's law is written by its operators today.
- **Reach.** AWS can deliver this through services many organizations already use.

## What differs

| Question | AWS Greenlight | Hestia |
|---|---|---|
| Who is governed? | Agents, on behalf of one operator | Agents today, under law that names roles; people hold roles in the same law |
| What is a rule about? | Which tool calls are allowed, given the session's call history | Who is acting, in what role, under whose delegated authority, on what, under which law |
| What happens on refusal? | A person reviews and revises the policy | The refusal states its reason and a way forward; the agent can escalate or appeal |
| Who can rule on an escalation? | A person | A person, a peer, or a reviewer designated for the purpose, each within authority the law gives them |
| Which agents? | Kiro, Claude Code, Codex | One common gate across Claude Code, Codex and Kimi daily, with Gemini on the same code path. Antigravity (Google's agy) is onboarding: its CLI file reads, writes and edits are not yet path-governed, pending [#1770](https://github.com/dp-web4/hestia/pull/1770) |
| What is recorded? | Decision logs and dashboards in AWS | A witness chain of acts, refusals, escalations and rulings, kept by a separate daemon process that today runs under the same operating-system user as the agent: tamper-evident, not adversary-proof |
| Where does it run? | AWS gateway or sandbox | On the operator's own machines; nothing runs on our servers. A hub, when one is used, is hosted wherever the operator chooses |
| Identity | AWS credentials and IAM, left unchanged | Each member's own identity, with scoped delegation and revocation |

## One set of rules for people and agents

This is the difference that matters most to an organization.

**Roles, not species.** Law in Hestia is written against roles and delegated authority. An approver, a reviewer and a member are positions that a person or an agent can hold, and the law gives a role the same meaning whoever holds it. That is the governance model, and it is shared semantics, not enforcement parity: the gate enforces the law on agents' acts today and does not gate a person's own acts (see the list below).

**Escalation is part of the work.** An agent that is refused is told why and what would be allowed. It can ask for an exception, and the request goes to someone structurally other than itself: the operator, an eligible peer, or a designated reviewer. Asking is recorded conduct that can change the rule. A reviewer weighs context and rules within the authority it was given, while the gate keeps enforcing the boundary. Judgment is distributed without handing out unlimited authority.

**One record.** Acts, refusals, escalations and rulings land in one witnessed history, whoever made them.

**What runs, and what does not yet.** The honest boundary, as of this note:

- **Running daily:** the gate on agents' acts across Claude Code, Codex and Kimi, with Gemini on the same code path; refusals with reasons; escalation to the operator and to peers; appeals; the witness chain.
- **Onboarding:** Antigravity (Google's agy). Its shell commands are governed; its CLI file reads, writes and edits reach the gate without a path and are not yet judged, pending [#1770](https://github.com/dp-web4/hestia/pull/1770).
- **In development:** separate operating-system accounts for agents, so that enforcement rests on the operating system's own permissions and not only on the agent's cooperation ([plan, #1773](https://github.com/dp-web4/hestia/issues/1773)).
- **In development:** capturing an organization's written rulebook and compiling it into gate rules (the [Lawbook IR](PRD_LAWBOOK_IR.md) draft).
- **Not shipped:** gating a person's own acts through the same tools. Today people take part as role holders, approvers and operators. The gate checks agents.

## Working together

Greenlight and Hestia can sit in the same deployment. An organization could use AWS's gateway to enforce verified policy on tool calls, and Hestia for identity, delegated authority, escalation and the record that spans its people and its agents. Using Dogwood as a verification backend for the parts of Hestia's law that fit it is under evaluation, and unbuilt.

## Sources

- [AWS Greenlight product page](https://aws.amazon.com/greenlight/)
- [What is AWS Greenlight for Agents?](https://docs.aws.amazon.com/greenlight/latest/userguide/what-is-greenlight.html)
- [Limitations of AWS Greenlight for Agents](https://docs.aws.amazon.com/greenlight/latest/userguide/limitations.html)
- This repository: [STATUS](../STATUS.md), [gate bypass catalog](GATE_BYPASS_CATALOG.md), [escalation authority matrix](PRD_ESCALATION_AUTHORITY_MATRIX.md), [adjudicator ladder](PRD_ADJUDICATOR_LADDER.md), [Lawbook IR](PRD_LAWBOOK_IR.md)

The Web4 repository carries a companion note on the open-standard side of the same comparison: [Web4 and AWS Greenlight](https://github.com/dp-web4/web4/blob/main/docs/position/WEB4_AND_AWS_GREENLIGHT_2026-12-01.md).
