# Operator upgrade notes

## Designate the mesh forwarder (before v0.6.0)

**Applies to** machines that forward mail to other machines. **First release with this
change:** the one after v0.4.0.

Only a member named in `mesh_forwarders` may list or settle other members' outgoing mesh mail
(`hestia_egress_pending`). Every member can still list its own, with `scope: "own"`, and settle
it.

**Nothing stops on upgrade.** Until the operator writes the setting, the daemon keeps handing
the queue to any attributed member, and says so: a banner on the dashboard once something
forwards, a `forwarder_warning` in each full listing, one log line per member per daemon run, and
`"footing": "undesignated"` on each `egress_forwarded` row. **From v0.6.0 an undesignated machine refuses**, with
`hestia.egress_forwarder_undesignated`. Mail then waits in the queue, up to its bound, until the
setting is written.

One exception: if `caller-uids.json` exists but cannot be read safely (malformed, a symlink, or
it or the home is writable by another account), the refusal is immediate and names the reason,
because the file may hold a designation the daemon cannot see.

To do, once per machine:

1. Find the member that forwards. The banner names it; so does `forwarded_by` on recent
   `egress_forwarded` rows.
2. Add it to `caller-uids.json` in hestia's home:
   `{"uids": {}, "mesh_forwarders": ["<member>"]}`, keeping any `uids` and `law_askers` already
   there. The file is owned by the daemon's account with mode 0600, the home 0700.
3. If the forwarder has its own account and connects over the socket, bind it in `uids` too.
   That is what makes the designation a check: without it, a member is only a claimed name.
4. Check that the banner is gone and the next forward is recorded with `"footing": "designated"`.
   No restart is needed.

The full table is in [Transport bindings](TRANSPORT_BINDINGS.md#who-may-forward).

## Standing-scope authority digest: recursive grants

**Release status:** This note describes the change made in
[Hestia #1478](https://github.com/dp-web4/hestia/pull/1478) (merged 2026-11-02). The first
releases that contain it are v0.4.0-rc.1 and
[v0.4.0](https://github.com/dp-web4/hestia/releases/tag/v0.4.0); v0.3.0 and its release
candidates do not. An upgrade from v0.3.0 to v0.4.0 crosses this format change.

The authority digest now includes whether each standing grant is recursive. For an otherwise
unchanged standing-scope record containing one or more recursive grants, its digest calculated
by the new format will differ from the digest calculated by the old format. Rows for exact
grants retain their previous digest spelling, and the society-floor digest is not changed by
this patch. The patch changes audit calculations; it does not create, revoke, widen or narrow
grants or change gate enforcement.

For an upgrade review:

1. Preserve the pre-upgrade record and digest, along with the version that produced them.
2. Compare the actual standing-scope records and their recursive flags, not just hashes
   produced by different versions. Calculate both sides with the same format when checking
   a runtime projection against its durable record.
3. Record the format transition with the new digest. A changed hash alone is not evidence of
   a newly granted path; nor is a format transition a reason to dismiss a mismatch in the
   underlying records or any other unexplained change. Investigate those independently.

The separately tracked [standing-refusal audit gap](https://github.com/dp-web4/hestia/issues/1476)
is not fixed by this change. A matching authority digest is not evidence that refusals match.
