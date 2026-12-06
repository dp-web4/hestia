#!/usr/bin/env python3
# hestia-gt-sha256: 810a6efc81314955499bf6513d21b5efa386eb0a1ca119fadaa68d6348d7cdfe  (published ground truth; manifest: hooks-gt)
"""Deliver a governance disposition to the asker's LIVE session, on the seat's own hook stream.

dp, 2026-09-02: "regardless of window, the mechanism is supposed to notify the asker of the
disposition the moment it takes place."  PRD_DISPOSITION_DELIVERY R4, claude-code's port.

WHAT THIS IS NOT.  It is not a gate: it decides nothing, refuses nothing, and cannot block a
tool call.  It renders one line the DAEMON composed, on the one channel this harness reads
mid-turn (`hookSpecificOutput.additionalContext`, accepted on PreToolUse, PostToolUse and
UserPromptSubmit).  SHIM_LEDGER class: refusal-channel.  Every ruling and every horizon input is
the daemon's, carried in the lane line.  This reader composes no legal judgment: for a claim
instruction it compares the current time with the recorded horizon, extended to the daemon's
`expires_at + 600` outer cap only for a `decided_at`-basis row whose exact re-issue can still
observe it (#366), then renders only to the addressed session or agent (#1780).

IT IS ALSO NOT PROOF OF RECEIPT.  Rendering is availability, not an acknowledgement: nothing
here is witnessed, so no clock may start from it.  The ACK that makes receipt a fact is the
next slice (#845 R5/R8).  Until it exists, "delivered" in this file means "put in front of the
model", and the daemon's horizon stays anchored where it always was.

WHY A FILE AND NOT A POLL.  A poll costs a round trip on a daemon that serializes every member,
and `mark_observed` starts the asker's claim fuse: a hook that polled on every call would light
the fuse before the model could read the answer (#732).  Reading a file consumes nothing and
burns nothing.

THE CURSOR IS PER SESSION, AND THAT IS THE WHOLE CORRECTION (#851).  The first cut kept one
cursor per SEAT and advanced it over lines addressed to other sessions, which meant a co-seat
session -- one of the mesh wakes that exist BECAUSE delivery is broken -- silently destroyed a
ruling it rendered to nobody.  Measured: 48 claude-seat wakes on 2026-09-02, and for 48.4% of
that span a fresh co-seat session starts within one claim window.  `tools/disposition_deliver_
bystander_probe.py` runs the sequence (bystander first, asker second) and the fix on the same
sequence.  One cursor per (seat, session): a session advances only its own, so no session can
consume another's mail, and no read is destructive to anyone else.

A SESSION'S FIRST SIGHT READS THE WHOLE LANE BUT DELIVERS ONLY WHAT NAMES IT.  Two failures
sit on either side of this rule.  Start a first-sight cursor at offset 0 and deliver
everything, and each new session inherits the backlog of every unaddressed line ever written.
Start it at end-of-lane instead, and an asker whose ruling landed before its first hook event
never learns of it -- measured against the bystander probe, which writes the ruling first and
fires afterwards: every arm read `delivered=False`.  So first sight scans from the start and
renders lines whose `for_session` IS this session, or whose concrete `for_agent` is this agent
when no session address exists.  An unaddressed line is NEVER delivered, before or after first
sight: lane timing cannot prove who asked (#1780).  A claimable approval also requires an
applicable live horizon.  A `decided_at`-basis row with integer `expires_at` remains deliverable
until `expires_at + 600` because its exact re-issue can still observe an unspent grant (#366);
with a non-integer `expires_at` it falls back to its recorded horizon.  An `observed_at`-basis row
also uses its recorded horizon.  A row past the applicable horizon or without one is skipped.

A SUBAGENT SHARES ITS PARENT'S SESSION ID, SO THE CURSOR IS PER (SESSION, AGENT).  Measured on
Claude Code 2.1.290, 2026-10-06, with a hook that dumped its raw input: a subagent's PreToolUse
and PostToolUse carry the PARENT's `session_id` and `transcript_path`, plus `agent_id` and
`agent_type`, which the parent's own events do not carry; additionalContext returned on the
subagent's PreToolUse reached the subagent and not the parent; UserPromptSubmit fired only for
the parent's prompt. The gate sends `session_id` as `host_session_id`, so the daemon addresses a
subagent's escalation to the PARENT's session. With one cursor per session_id, a background
subagent's ruling was consumed by whichever of the two fired first -- usually the parent, which
keeps making calls while the subagent runs -- and the asker never saw it: #851's defect between
two agents of one session (escalation c96eb3d5, 2026-10-06, relayed by hand through the parent).
So an event that carries `agent_id` keeps its OWN cursor (the parent's cursor key is unchanged),
and no agent's read is destructive to another's. Addressing then has two strengths:
  - a row with a `for_agent` key (the daemon recording the asker's agent id at open; the proposed
    daemon slice) is rendered only to the agent it names, `null` naming the parent;
  - a row WITHOUT the key (today's daemon) names the session and not the agent, so every agent of
    that session is shown it once, on its own cursor, with one line of channel framing that says
    exactly that, so a parent does not take a subagent's grant for its own.

FAILURE POSTURE.  Silence.  Any error -- no lane, unreadable cursor, malformed line, missing
field -- exits 0 with no output.  A delivery mechanism that could break a session would be
worse than the manual relay it replaces, and this hook holds no verdict to fail closed over.
"""
from __future__ import annotations

import hashlib
import json
import os
import sys
import time

PLUGIN_ID = os.environ.get("HESTIA_PLUGIN_ID") or "claude-code"
HESTIA_HOME = os.environ.get("HESTIA_HOME") or os.path.expanduser("~/.hestia")
LANE = os.path.join(HESTIA_HOME, "dispositions", PLUGIN_ID + ".jsonl")
STATE_DIR = os.environ.get("HESTIA_SEAT_STATE") or os.path.expanduser("~/.hestia-claude")
CURSOR_DIR = os.path.join(STATE_DIR, "disposition-cursors")
MAX_RENDER = 4000            # one delivery is a paragraph, never a transcript
MAX_LINES = 20               # a backlog is delivered; a runaway lane is not a context bomb
CURSOR_TTL_SECS = 7 * 86400  # a cursor outlives its session by a week, then it is litter


def cursor_path(session_id: str, agent_id: str = "") -> str:
    """One cursor per (seat, session), named by a HASH of the full session identity.

    The first cut sanitised the id into a filename (`[^A-Za-z0-9_.-]` -> `_`, cut at 120), which
    is lossy: `a/b` and `a_b` shared one cursor, and so did any two ids agreeing on their first
    120 characters -- one session's read then advanced another's position, the #851 failure by a
    different road (GPT review of f5baa33). A digest cannot select a path outside this dir and
    cannot collide two sessions; #1148's prompt watch keys its state the same way."""
    if not session_id:
        return os.path.join(CURSOR_DIR, "no-session.json")
    if agent_id:
        # A subagent: same session_id as its parent, so its own key. NUL-separated, so no
        # (session, agent) pair can spell another pair or a bare parent session.
        key = (session_id + "\0agent\0" + agent_id).encode("utf-8")
        return os.path.join(CURSOR_DIR, "a-" + hashlib.sha256(key).hexdigest() + ".json")
    return os.path.join(CURSOR_DIR, "s-" + hashlib.sha256(session_id.encode("utf-8")).hexdigest() + ".json")


def reap_cursors(now: float) -> None:
    """Sessions end without saying so, and their cursors would accumulate forever."""
    try:
        for name in os.listdir(CURSOR_DIR):
            p = os.path.join(CURSOR_DIR, name)
            try:
                if now - os.stat(p).st_mtime > CURSOR_TTL_SECS:
                    os.remove(p)
            except OSError:
                pass
    except OSError:
        pass


def read_cursor(path: str) -> dict:
    try:
        with open(path, "r", encoding="utf-8") as fh:
            c = json.load(fh)
        return c if isinstance(c, dict) else {}
    except Exception:
        return {}


def write_cursor(path: str, offset: int, inode: int, boundary: int = 0) -> None:
    """Best effort, atomic. A lost cursor re-delivers to ONE session; a corrupt one is ignored.

    `boundary` remains in the cursor JSON for compatibility with existing state files. Since
    #1780 it is not a delivery-eligibility signal: only an explicit session or agent address is."""
    try:
        os.makedirs(CURSOR_DIR, exist_ok=True)
        tmp = path + ".tmp"
        with open(tmp, "w", encoding="utf-8") as fh:
            json.dump({"offset": offset, "inode": inode, "boundary": boundary}, fh)
        os.replace(tmp, path)
    except Exception:
        pass


def unread_records(lane: str, cursor: dict):
    """([(line, start, end)], inode, boundary, offset, first_sight) for THIS session.

    Each COMPLETE unread line comes with its start and end byte offsets, so the caller can advance
    exactly as far as it processed. A session with no cursor reads the lane from the start, which
    lets a ruling that landed before its first hook event still reach its explicit addressee.

    `boundary` is still recorded for cursor-format compatibility, but no unaddressed row becomes
    eligible by being newer than it (#1780). Keying on the inode as well as the offset makes a
    rotated or truncated lane start over."""
    try:
        st = os.stat(lane)
    except OSError:
        return [], None, 0, 0, False
    first_sight = "offset" not in cursor or cursor.get("inode") != st.st_ino
    offset = 0 if first_sight else (cursor.get("offset") or 0)
    if offset > st.st_size:                     # truncated under us: start over
        offset, first_sight = 0, True
    boundary = st.st_size if first_sight else int(cursor.get("boundary") or 0)
    if offset == st.st_size:
        return [], st.st_ino, boundary, offset, first_sight
    try:
        with open(lane, "rb") as fh:
            fh.seek(offset)
            payload = fh.read()
    except OSError:
        return [], st.st_ino, boundary, offset, first_sight
    out, pos = [], offset
    for chunk in payload.split(b"\n")[:-1]:    # the last piece has no newline: not yet complete
        start = pos
        pos += len(chunk) + 1
        text = chunk.decode("utf-8", "replace")
        if text.strip():
            out.append((text, start, pos))
    return out, st.st_ino, boundary, offset, first_sight


def select(records, session_id: str, boundary: float = 0, agent_id: str = "", framed=None, now=None):
    """(texts to render, offset to advance to) -- addressing FIRST, then the bound.

    The first cut sliced `lines[-MAX_LINES:]` BEFORE filtering on `for_session`, while the cursor
    advanced to the end of the whole lane: an approval for the asker followed by 20 rows for a
    sibling was sliced away and the cursor moved past it, so it was never rendered, on that call
    or any later one (GPT review of f5baa33). Now every record is judged in order; a record not
    ours is processed (the cursor may pass it); a record that IS ours is rendered until the bound
    is reached, and the first one past the bound stops the pass WITHOUT advancing over it, so the
    next hook event renders it. Oldest first: a backlog drains in order across events, and no
    addressed ruling is ever passed without being shown.

    `records` are (line, start, end). A row must name this session, or name a concrete agent when
    no session address exists. An unaddressed row is never rendered: its position relative to the
    legacy cursor `boundary` cannot turn an unknown asker into this one (#1780). The parameter
    remains for compatibility with existing callers and cursor files.

    Agent addressing (a subagent shares its parent's session_id): a row carrying a `for_agent` KEY
    names one agent of the session, `null`/"" being the parent, and is ours only when it equals
    this event's `agent_id`. No daemon writer emits that key yet; this is defence for the proposed
    writer and for non-daemon rows. A row naming the session without that key cannot say which agent
    asked; it is shown to each agent of the session once, and its index is added to `framed`
    (when a list is passed) so the caller can say so.

    Claimability is judged at render time too. An approved row with `claimable` absent is legacy
    evidence without a live-grant assertion, so it is not an instruction. A claimable row requires
    a finite-in-practice daemon u64 horizon later than now. A `decided_at`-basis row with integer
    `expires_at` uses the daemon's `expires_at + 600` outer cap because its exact re-issue can
    observe a never-observed, unspent grant after the frozen decision horizon (#366); with a
    non-integer `expires_at`, it falls back to its recorded horizon. An observed row also keeps
    its recorded horizon. Rows past the applicable horizon or without a valid one are skipped.
    Rows already marked non-claimable carry the daemon's own safe terminal text and remain
    deliverable."""
    if now is None:
        now = time.time()
    out, advance = [], None
    for raw, start, end in records:
        try:
            row = json.loads(raw)
        except Exception:
            advance = end
            continue
        if not isinstance(row, dict):
            advance = end
            continue
        decision = row.get("decision")
        claimable = row.get("claimable")
        reissue_observation = False
        if claimable is not False and (decision == "approved" or claimable is True):
            horizon = row.get("pre_migration_horizon")
            if row.get("pre_migration_horizon_basis") == "decided_at":
                expires_at = row.get("expires_at")
                if (type(expires_at) is int and type(horizon) in (int, float)
                        and 0 <= horizon < 2**64):
                    outer_horizon = expires_at + 600
                    reissue_observation = (type(horizon) in (int, float)
                                           and horizon <= now < outer_horizon)
                    horizon = outer_horizon
            live_horizon = type(horizon) in (int, float) and now < horizon < 2**64
            if claimable is not True or not live_horizon:
                advance = end
                continue
        want = row.get("for_session")
        text = row.get("render")
        agent_known = "for_agent" in row
        agent_ok = (not agent_known) or ((row.get("for_agent") or "") == (agent_id or ""))
        named = bool(want and session_id and want == session_id and agent_ok)
        agent_named = bool(agent_known and not want and row.get("for_agent") and agent_ok)
        ours = named or agent_named
        if ours and isinstance(text, str) and text.strip():
            if len(out) >= MAX_LINES:
                break         # the bound: this record waits for the next event, unpassed
            if reissue_observation:
                text = ("[the decision-anchored horizon below has passed; this is a historical "
                        "projection, so its unspent and deadline claims may be stale. Verify with "
                        "hestia_my_approvals before re-issuing; a never-observed grant can still "
                        "be observed by an exact re-issue before its outer cap (#366)] " + text)
            if named and not agent_known and framed is not None:
                framed.append(len(out))
            out.append(text.strip()[:MAX_RENDER])
        advance = end
    return out, advance


def deliverable(lines, session_id: str, first_sight: bool = False):
    """The lines addressed to THIS asker, rendered by the daemon -- the same judgement as `select`,
    over a plain list (kept for callers and the review's composed case). `first_sight` remains for
    compatibility; it no longer makes an unaddressed row eligible."""
    boundary = float("inf") if first_sight else 0
    return select([(ln, i, i + 1) for i, ln in enumerate(lines)], session_id, boundary)[0]


def main() -> int:
    try:
        event = json.loads(sys.stdin.read() or "{}")
    except Exception:
        return 0
    hook_event = event.get("hook_event_name") or "PreToolUse"
    session_id = event.get("session_id") or ""
    agent_id = event.get("agent_id") or ""
    path = cursor_path(session_id, agent_id)
    reap_cursors(time.time())
    records, inode, boundary, offset, first_sight = unread_records(LANE, read_cursor(path))
    if inode is None:
        return 0
    framed: list = []
    texts, advance = select(records, session_id, boundary, agent_id, framed)
    if advance is not None or first_sight:
        # This session's own position only, and only as far as it PROCESSED: an addressed
        # ruling held back by the bound is not passed (GPT, f5baa33). No other session's
        # delivery is affected, which is the property #851 falsified in the first cut. On first
        # sight the cursor is recorded even when nothing was rendered, so an unchanged lane is
        # not rescanned on every event; its legacy boundary grants no delivery eligibility.
        write_cursor(path, advance if advance is not None else offset, inode, boundary)
    if not texts:
        return 0
    for i in framed:
        # Channel framing, not law: the address on this row is a session, and a session can hold
        # a parent and its subagents. Say that, so whoever did NOT open it does not spend it.
        texts[i] = ("[addressed to this session, not to one agent of it: if you did not open this "
                    "escalation, it is not yours to re-issue] " + texts[i])
    body = ("hestia: governance disposition (the daemon ruled; this is the ruling, not a gate)\n\n"
            + "\n\n".join(texts))
    print(json.dumps({"hookSpecificOutput": {
        "hookEventName": hook_event,
        "additionalContext": body,
    }}))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception:
        sys.exit(0)
