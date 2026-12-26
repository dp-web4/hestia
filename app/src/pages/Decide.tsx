import { useCallback, useEffect, useState } from "react";
import { decideGateEscalation, getDashboard, operatorStatus, ruleScopeRequest } from "../lib/tauri";
import type { OperatorStatus, PendingEscalation, PendingRemedyRequest, PendingScopeRequest, WriteEffect } from "../lib/types";
import {
  DURATION_LABEL,
  SCOPE_ONCE_ONLY_WHY,
  scopeBreadthOptions,
  scopeDurations,
  scopeEnumerable,
  scopeOnceOnly,
  scopeRulingOpts,
  scopeAwaitsOperator,
  type ScopeDuration,
} from "../lib/scope";

/**
 * Decide — governance-surface escalations awaiting this operator.
 *
 * These arrive on every dashboard tick and were discarded before render until
 * now. Deciding here goes through `POST /api/operator/gate-escalation`, the
 * channel authenticated by a proved operator LCT, rather than the CLI path that
 * any member holding filesystem access to HESTIA_HOME can also drive.
 *
 * Two rules this view must not soften:
 *  - APPROVE needs a reason; DENY does not. Refusing is the default and costs
 *    nothing to explain. The form must not make denying feel like the act that
 *    needs defending.
 *  - When no operator is signed in the controls are ABSENT, not greyed. A
 *    disabled-looking button still says "this is yours to press"; it is not,
 *    because nothing here can be signed without the key.
 */

function age(secs: number): string {
  if (secs < 60) return `${secs}s`;
  if (secs < 3600) return `${Math.floor(secs / 60)}m`;
  return `${Math.floor(secs / 3600)}h ${Math.floor((secs % 3600) / 60)}m`;
}

function AskerAttribution({ basis }: { basis?: "session" | "asserted" | null }) {
  if (basis === "session") {
    return <span className="muted">(session-attributed; harness identity not independently observed)</span>;
  }
  if (basis === "asserted") {
    return <strong>(UNVERIFIED: caller-asserted; no live session attribution)</strong>;
  }
  return <strong>(UNVERIFIED: no asker attribution recorded)</strong>;
}

function EscalationCard({
  esc,
  signedIn,
  onDecided,
}: {
  esc: PendingEscalation;
  signedIn: boolean;
  onDecided: (id: string, result: string) => void;
}) {
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  const decide = async (approve: boolean) => {
    setBusy(true);
    setErr(null);
    try {
      const out = await decideGateEscalation(esc.id, approve, reason || null);
      if (out.outcome === "already_decided") {
        // Another view of this same engine got there first — the dashboard on
        // this machine, the CLI, or a peer. The operator's click did not fail;
        // the question was already answered. Say that, and re-read the queue.
        onDecided(esc.id, "already decided elsewhere");
      } else {
        onDecided(esc.id, approve ? "approved" : "denied");
      }
    } catch (e) {
      // The app's own refusal (an approve with no reason) and the daemon's are
      // shown the same way: the operator needs the sentence, not its origin.
      setErr(String(e));
      setBusy(false);
    }
  };

  return (
    <article className="section" data-escalation={esc.id}>
      <header className="page-header">
        <h2>
          {esc.tool_name} <span className="muted">· {esc.marker}</span>
        </h2>
        <span className="muted">{age(esc.secs_remaining)} left</span>
      </header>

      <dl className="kv">
        <dt>asked by</dt>
        <dd>
          {esc.claimed_by} <AskerAttribution basis={esc.asker_basis} />
          {esc.role ? ` · ${esc.role}` : ""}
        </dd>
        <dt>stated reason</dt>
        <dd>{esc.stated_reason || <span className="muted">— none given —</span>}</dd>
        {esc.stated_detail && (
          <>
            <dt>detail</dt>
            {/* In full: truncating here is how a write gets approved on its summary. */}
            <dd className="pre">{esc.stated_detail}</dd>
          </>
        )}
        <dt>bar</dt>
        <dd>
          {esc.bar}
          {esc.operator_alone_suffices ? (
            <span className="muted"> · your approval is sufficient</span>
          ) : (
            <strong>
              {" "}
              · your approval is NECESSARY, NOT SUFFICIENT
              {esc.still_needs?.length ? ` — still needs ${esc.still_needs.join(", ")}` : ""}
            </strong>
          )}
        </dd>
      </dl>

      {esc.write_effect && <WriteEffectView fx={esc.write_effect} />}

      {err && <div className="error-banner">{err}</div>}

      {signedIn ? (
        <div className="decide-actions">
          <label>
            reason <span className="muted">(required to approve)</span>
            <input
              type="text"
              value={reason}
              maxLength={512}
              onChange={(e) => setReason(e.target.value)}
              placeholder="why permitting this is right"
            />
          </label>
          <button disabled={busy} onClick={() => decide(true)}>
            Approve
          </button>
          <button disabled={busy} onClick={() => decide(false)}>
            Deny
          </button>
        </div>
      ) : (
        <p className="muted">
          Sign in as the operator to decide. Deciding proves an operator key; without it this
          escalation is only readable here.
        </p>
      )}
    </article>
  );
}

/**
 * A scope request: a member ASKING for reach, not a refused act. Kept visually
 * distinct from an escalation because the two are opposite questions — "should
 * this act that was stopped go ahead?" versus "should this member be able to
 * reach this path at all?".
 *
 * The daemon's rules, not softened here: a GRANT needs a reason and a REFUSAL
 * does not ("refusing is the safe direction and must never carry more friction
 * than approving"). But the asker reads whatever the ruler writes — a being that
 * receives a bare "no" tends to appeal it — so the reason field is offered on
 * both sides and says who will read it. Invited, never required, on refusal.
 */
function ScopeRequestCard({
  req,
  signedIn,
  onDecided,
}: {
  req: PendingScopeRequest;
  signedIn: boolean;
  onDecided: (id: string, result: string) => void;
}) {
  const [reason, setReason] = useState("");
  // DURATION and BREADTH, chosen at decide time (spec decide-scope-request, 2026-10-05).
  const durations = scopeDurations(req);
  // #1287 part 2: the card offers exactly what the decide endpoint accepts. An act the gate
  // could not enumerate accepts "this act once" and a refusal — nothing else is rendered.
  const onceOnly = scopeOnceOnly(req);
  const [duration, setDuration] = useState<ScopeDuration>(
    durations.includes("session") ? "session" : (durations[0] ?? "once"),
  );
  const breadths = scopeBreadthOptions(req.path, !!req.subtree);
  const [breadthIdx, setBreadthIdx] = useState(0);
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const fromGate = req.origin === "gate_deny";
  // A peer-routed request: the operator's controls are an OVERRIDE (dp, 2026-10-05).
  const override = !scopeAwaitsOperator(req);

  const rule = async (granted: boolean) => {
    setBusy(true);
    setErr(null);
    try {
      // A refusal carries no duration and no breadth (a standing refusal is not a thing).
      const out = await ruleScopeRequest(
        req.request_id,
        granted,
        reason || null,
        scopeRulingOpts(req, granted, onceOnly ? "once" : duration, breadths[breadthIdx]),
      );
      if (out.outcome === "already_decided") {
        onDecided(req.request_id, "already ruled elsewhere");
      } else {
        onDecided(req.request_id, granted ? "granted" : "refused");
      }
    } catch (e) {
      setErr(String(e));
      setBusy(false);
    }
  };

  return (
    <article className="section scope-request" data-scope-request={req.request_id}>
      <header className="page-header">
        <h2>
          reach requested <span className="muted">· {req.path}</span>
        </h2>
        <span className="muted">{age(req.secs_remaining)} left</span>
      </header>

      <dl className="kv">
        <dt>asked by</dt>
        <dd>
          {req.claimed_by} <AskerAttribution basis={req.asker_basis} />
          {req.role ? ` · ${req.role}` : ""}
        </dd>
        <dt>path</dt>
        {/* One root path. The member may ask for its subtree; the ruler honors or narrows that.
            An act the gate could not enumerate names no path (dp, 2026-10-10). */}
        {!scopeEnumerable(req) ? (
          <dd data-scope-once-only>
            no path: the gate cannot enumerate what this act reaches — approve it once, as
            written, or refuse
          </dd>
        ) : (
          <dd className="pre">{req.path}</dd>
        )}
        {fromGate ? (
          <>
            {/* The act is the gate's record of what was refused. Since 2026-11-05 only a member's
                deliberate escalation opens one, with its own reason; older rows were opened by
                the gate and carry none. */}
            {req.member_reason && (
              <>
                <dt>member's reason</dt>
                <dd data-scope-member-reason>{req.member_reason}</dd>
              </>
            )}
            <dt>refused act</dt>
            <dd className="pre" data-scope-act>
              {req.act}
              <div className="muted">
                {req.rule} · {req.tool} ·{" "}
                {req.member_reason
                  ? "escalated by the member from a gate refusal"
                  : "opened by the gate; the member stated no reason"}
                {(req.reissues ?? 0) > 0 ? ` · re-issued ${req.reissues}×` : ""}
              </div>
            </dd>
            {req.subtree && (
              <>
                <dt>reach</dt>
                <dd>a glob over this directory — only a recursive grant covers it</dd>
              </>
            )}
            <dt>decided by</dt>
            <dd data-scope-route>
              {override
                ? `a NOT-SAME peer — invited: ${(req.invited_peers ?? []).join(", ")} · the controls below are your OVERRIDE`
                : "no NOT-SAME peer can clear this (unproven asker, or no admissible peer) — it is yours to decide"}
            </dd>
          </>
        ) : (
          <>
            <dt>their reason</dt>
            {/* Whole: truncating the asker's words is how a request gets ruled on its summary. */}
            <dd className="pre">{req.reason || <span className="muted">— none given —</span>}</dd>
            {req.recursive && (
              <>
                <dt>reach</dt>
                <dd>member asks for this path and below</dd>
              </>
            )}
          </>
        )}
      </dl>

      {err && <div className="error-banner">{err}</div>}

      {signedIn && onceOnly && (
        <p className="muted" data-scope-once-why>
          {SCOPE_ONCE_ONLY_WHY}
        </p>
      )}

      {signedIn ? (
        <div className="decide-actions">
          <label>
            reason{" "}
            <span className="muted">
              (required to grant — and {req.claimed_by} reads whatever you write, refusals included)
            </span>
            <input
              type="text"
              value={reason}
              maxLength={512}
              onChange={(e) => setReason(e.target.value)}
              placeholder="what they should know about this ruling"
            />
          </label>
          {!onceOnly && (
            <>
              <label>
                duration{" "}
                <select
                  aria-label="duration"
                  value={duration}
                  onChange={(e) => setDuration(e.target.value as ScopeDuration)}
                >
                  {durations.map((d) => (
                    <option key={d} value={d}>
                      {DURATION_LABEL[d]}
                    </option>
                  ))}
                </select>
              </label>
              <label>
                reach{" "}
                {/* Each option IS the path the grant will reach from. A one-time approval has none. */}
                <select
                  aria-label="reach"
                  value={breadthIdx}
                  disabled={duration === "once"}
                  onChange={(e) => setBreadthIdx(Number(e.target.value))}
                >
                  {breadths.map((b, i) => (
                    <option key={b.label} value={i}>
                      {b.label}
                    </option>
                  ))}
                </select>
              </label>
            </>
          )}
          {/* Only a ruling the decide endpoint accepts is rendered (#1287 part 2). */}
          {durations.length > 0 && (
            <button disabled={busy} onClick={() => rule(true)}>
              {override ? `Override: ${onceOnly ? "approve once" : "grant"}` : onceOnly ? "Approve once" : "Grant"}
            </button>
          )}
          <button disabled={busy} onClick={() => rule(false)}>
            {override ? "Override: refuse" : "Refuse"}
          </button>
        </div>
      ) : (
        <p className="muted">
          Sign in as the operator to rule. Without the operator key this request is only readable
          here.
        </p>
      )}
    </article>
  );
}

export function Decide() {
  const [pending, setPending] = useState<PendingEscalation[] | null>(null);
  const [scopeReqs, setScopeReqs] = useState<PendingScopeRequest[] | null>(null);
  const [remedies, setRemedies] = useState<PendingRemedyRequest[]>([]);
  const [status, setStatus] = useState<OperatorStatus | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [decided, setDecided] = useState<Record<string, string>>({});

  const refresh = useCallback(async () => {
    try {
      const [snap, st] = await Promise.all([getDashboard(), operatorStatus()]);
      // The daemon drops expired entries before sending, so anything here is
      // decidable right now.
      setPending(snap.pending_escalations ?? []);
      setScopeReqs(snap.pending_scope_requests ?? []);
      setRemedies(snap.pending_remedy_requests ?? []);
      setStatus(st);
      setError(null);
    } catch (e) {
      // A failed look is reported as a failed look. Rendering an empty queue
      // here would say "nothing is waiting", which is the inversion this
      // surface exists to prevent.
      setError(String(e));
      setPending(null);
      setScopeReqs(null);
    }
  }, []);

  useEffect(() => {
    refresh();
    const t = setInterval(refresh, 10_000);
    // The dashboard and the CLI act on the same engine, so this window can be
    // stale the moment it loses focus. Re-read on focus as well as on the tick:
    // a queue that offers a button for something already decided teaches the
    // operator that the button lies, and switching windows is exactly when that
    // happens.
    const onFocus = () => refresh();
    window.addEventListener("focus", onFocus);
    return () => {
      clearInterval(t);
      window.removeEventListener("focus", onFocus);
    };
  }, [refresh]);

  return (
    <div className="page">
      <header className="page-header">
        <h1>Decide</h1>
        {status?.signed_in ? (
          <span className="muted">operator {status.lct_id?.slice(0, 16)}…</span>
        ) : (
          <span className="muted">signed out</span>
        )}
      </header>

      <p className="muted">
        One engine, several views: this app, the daemon's own dashboard on this machine, and the
        CLI all act on the same queue. The daemon decides, and a decision is single-shot — if one
        is settled in another window it leaves here on the next read.
      </p>

      {error && <div className="error-banner">could not read the queue: {error}</div>}

      {pending === null && !error && <p className="muted">loading…</p>}

      {pending !== null &&
        scopeReqs !== null &&
        pending.length === 0 &&
        scopeReqs.length === 0 &&
        remedies.length === 0 && <p className="muted">Nothing is waiting on you.</p>}

      {remedies.length > 0 && <h2 className="queue-heading">Remedy needed</h2>}
      {remedies.map((r) => (
        <article className="section" key={r.key}>
          <p>
            <strong>{r.remedy}</strong>
          </p>
          {r.mode === "health" ? (
            // Not a floor: a probe that stopped answering, or remedy history the daemon could not
            // rebuild. No reading, no bound, no promise that a reading will close it (kimi-code
            // on #1551).
            <p className="muted">
              Hestia health ({r.resource_id}/{r.floor_id}): {r.measures}. Open since{" "}
              {new Date(r.opened_at * 1000).toLocaleString()}. It clears when the daemon sees the
              condition end.
            </p>
          ) : (
            <p className="muted">
              {r.measures} is {r.reading === null ? "unknown" : r.reading.toLocaleString()},{" "}
              {r.min !== null ? `below ${r.min.toLocaleString()}` : `above ${(r.max ?? 0).toLocaleString()}`}{" "}
              ({r.resource_id}/{r.floor_id}, {r.mode}). {r.acts_met} act{r.acts_met === 1 ? "" : "s"} met
              it since {new Date(r.opened_at * 1000).toLocaleString()}; last: {r.last_member}. It closes
              by itself when a later reading recovers.
            </p>
          )}
        </article>
      ))}

      {pending && pending.length > 0 && <h2 className="queue-heading">Stopped acts</h2>}
      {pending?.map((esc) => (
        <div key={esc.id}>
          {decided[esc.id] ? (
            <article className="section">
              <p>
                {esc.tool_name} — <strong>{decided[esc.id]}</strong>. It leaves this queue on the
                next tick.
              </p>
            </article>
          ) : (
            <EscalationCard
              esc={esc}
              signedIn={!!status?.signed_in}
              onDecided={(id, result) => {
                setDecided((d) => ({ ...d, [id]: result }));
                // Whatever happened, the engine is now the only thing that knows
                // the queue. Ask it rather than mutating a local copy.
                refresh();
              }}
            />
          )}
        </div>
      ))}

      {scopeReqs && scopeReqs.length > 0 && <h2 className="queue-heading">Reach requested</h2>}
      {scopeReqs?.map((req) => (
        <div key={req.request_id}>
          {decided[req.request_id] ? (
            <article className="section">
              <p>
                {req.path} — <strong>{decided[req.request_id]}</strong>. It leaves this queue on the
                next tick.
              </p>
            </article>
          ) : (
            <ScopeRequestCard
              req={req}
              signedIn={!!status?.signed_in}
              onDecided={(id, result) => {
                setDecided((d) => ({ ...d, [id]: result }));
                refresh();
              }}
            />
          )}
        </div>
      ))}
    </div>
  );
}

/**
 * What the act would DO, as the daemon measured it -- spec `decide-escalation` obligations.
 * A decider identifies the BYTES here (the sha the approval binds), not a path that sibling
 * files may share (#648: a truncated `git apply .../witness-` matched four patches).
 */
export function WriteEffectView({ fx }: { fx: WriteEffect }) {
  const sha = (fx.payload_sha256 || "").slice(0, 12);
  const lines = Array.isArray(fx.diff) ? fx.diff : [];
  const text =
    lines.length > 0 ? (
      <details>
        <summary>
          {fx.kind === "patch" ? "patch text" : "diff"} (
          {fx.diff_truncated
            ? `first ${lines.length} lines — TRUNCATED, open the file for the rest`
            : `${lines.length} lines`}
          )
        </summary>
        <pre className="pre">{lines.join("\n")}</pre>
      </details>
    ) : null;

  if (fx.kind === "patch") {
    if (fx.patch_readable === false) {
      return (
        <div className="write-effect" data-effect="patch-unreadable">
          <span className="muted">
            {fx.note} ({fx.patch_path})
          </span>
        </div>
      );
    }
    const gaps = fx.incomplete ?? [];
    if (fx.patch_read === false) {
      // Over the measurement cap: NOT read. No counts -- "+0 −0 across 0 file(s)" would be a
      // claim about bytes nobody looked at.
      return (
        <div className="write-effect" data-effect="patch-unread">
          <strong>
            NOT READ — {gaps.join("; ") || fx.payload_unbound_reason} ({fx.patch_path})
          </strong>
        </div>
      );
    }
    return (
      <div className="write-effect" data-effect="patch">
        <div>
          patch +{fx.added_lines ?? 0} −{fx.removed_lines ?? 0} across {fx.file_count ?? 0} file(s)
          {sha ? (
            <> — approval binds sha {sha}</>
          ) : (
            <strong> — {fx.payload_unbound_reason || "the approval does not bind these bytes"}</strong>
          )}
        </div>
        {fx.summary_complete === false && (
          <div className="write-effect-incomplete">
            <strong>INCOMPLETE summary — not the whole patch:</strong>{" "}
            {gaps.join("; ") || "unrepresented content"}
          </div>
        )}
        <ul className="patch-files">
          {(fx.files ?? []).map((f, i) => (
            <li key={`${i}:${f.path}`}>
              {f.path} +{f.added} −{f.removed}
              {f.created ? " (new)" : ""}
              {f.deleted ? " (deleted)" : ""}
              {f.renamed_from ? ` (renamed from ${f.renamed_from})` : ""}
              {f.copied_from ? ` (copied from ${f.copied_from})` : ""}
              {f.old_mode && f.new_mode
                ? ` (mode ${f.old_mode} → ${f.new_mode})`
                : f.new_mode
                  ? ` (mode ${f.new_mode})`
                  : ""}
              {f.binary ? " (BINARY — not counted)" : ""}
            </li>
          ))}
        </ul>
        {text}
      </div>
    );
  }
  if (fx.source_readable === false || fx.source_read === false) {
    return (
      <div className="write-effect" data-effect="copy-unreadable">
        <span className="muted">
          {fx.note} ({fx.source})
        </span>
      </div>
    );
  }
  return (
    <div className="write-effect" data-effect="copy">
      <div>
        {fx.compared_against && fx.enforcing_read === false ? (
          <>
            {fx.source_lines ?? 0} lines, sha {sha} —{" "}
            <span className="muted">{fx.note || "the enforcing copy could not be read; no diff"}</span>
          </>
        ) : fx.compared_against ? (
          fx.identical_to_enforcing ? (
            <>no change vs the enforcing copy — {fx.source_lines} lines, sha {sha}</>
          ) : (
            <>
              +{fx.added_lines ?? 0} −{fx.removed_lines ?? 0} vs the copy now ENFORCING — sha {sha}
            </>
          )
        ) : (
          <>
            {fx.source_lines ?? 0} lines, sha {sha} —{" "}
            <span className="muted">{fx.note || "no enforcing copy to compare"}</span>
          </>
        )}
      </div>
      {text}
    </div>
  );
}
