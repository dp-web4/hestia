# Screen descriptions

The daemon can describe each of its operator screens as data. A client that understands the
small vocabulary below can draw every screen, and perform every action on it, without knowing
anything about any particular screen. The Slint app (`app-slint/`) is such a client: it has a
sign-in view and one generic screen, and nothing else.

The web dashboard (`core/src/server/dashboard/index.html`) is unchanged and remains the
reference for what each screen shows. The descriptions are built from the same read routes the
dashboard calls, so the two cannot disagree about the data.

Source: `core/src/server/http/screens.rs`. Tracking issue: #1833.

## Routes

Both are `GET`, both sit behind the operator session check like every other `/api/*` route
(no session: `401`), and both are read-only.

| Route | Answer |
|---|---|
| `GET /api/screens` | the list of screens, and anything waiting on the operator |
| `GET /api/screens/:id` | one screen; query parameters are that screen's filters |

An unknown id answers `404` with the list of real ids.

The descriptions never contain a vault value or a seat's config values: the two routes that
reveal those (`GET /api/vault/:name`, `GET /api/config/seat/:id`) are not called.

## The list of screens

```json
{
  "vocabulary": 1,
  "screens": [
    {"id": "agents", "title": "Agents", "group": "", "order": 10},
    {"id": "govern.ledger", "title": "Ledger", "group": "Govern", "order": 40}
  ],
  "attention": [
    {"severity": "warning", "text": "2 escalation(s) waiting for a decision",
     "screen": "govern.ledger", "params": {"status": "open"}}
  ]
}
```

- `screens`: draw as navigation, sorted by `order`, grouped by `group` (empty: no group).
- `attention`: things waiting on the operator. Show them on every screen. `screen` and
  `params` say where to go to deal with one.

## One screen

```json
{
  "vocabulary": 1,
  "id": "govern.vault",
  "title": "Vault",
  "group": "Govern",
  "refresh_secs": 10,
  "blocks": [ ... ]
}
```

Draw `blocks` top to bottom. Re-read the screen every `refresh_secs` seconds and after every
action.

## Blocks

Every block has a `kind`. **A client that meets a kind it does not know must show a visible
"cannot draw this" notice in its place.** Skipping it would make a screen with a missing part
look like a screen with nothing there.

| `kind` | Fields | Meaning |
|---|---|---|
| `heading` | `text` | a title |
| `paragraph` | `text` | plain text; may contain line breaks |
| `notice` | `severity`, `text` | `severity` is `info`, `success`, `warning` or `error` |
| `key_values` | `title`, `items: [{key, value}]` | a short list of facts |
| `stats` | `items: [{label, value, tone}]` | a row of number cards |
| `choices` | `param`, `label`, `current`, `options: [{value, label}]`, `shared`? | a filter: choosing an option re-reads the screen with `?param=value`. With `shared: true` the client sends the choice with every screen from then on (the member filter) |
| `table` | `title`, `columns: [{title, weight}]`, `rows`, `empty`, `truncated`? | see below |
| `form` | `title`, `help`, `action` | an action with an explanation; draw the action's fields |
| `actions` | `actions: [action]` | a row of buttons |

`tone` (on stats and table rows) is `""`, `ok`, `warn`, `bad` or `dim`.

A table row is `{cells: [string], tone, detail, actions: [action]}`. `cells` has one entry per
column. `detail` is longer text for the row (may be empty, may contain line breaks). `weight`
is the column's relative width. `empty` is what to show when there are no rows. `truncated`,
when present, says rows were left out.

## Actions

An action is one request to a route the daemon already has. The description adds no way to
change anything that was not there before: the client sends the request, and the route applies
its usual checks.

```json
{
  "label": "Approve",
  "style": "primary",
  "method": "POST",
  "path": "/api/operator/gate-escalation",
  "body": {"id": "esc-7f3a", "approve": true, "reason": {"$field": "reason"}},
  "fields": [
    {"name": "reason", "label": "Reason", "type": "text", "required": true,
     "help": "Recorded with the act.", "default": "", "options": [], "must_equal": ""}
  ],
  "confirm": "",
  "success": "",
  "show": [],
  "refresh": "screen"
}
```

- `method` is `GET`, `POST`, `PUT` or `DELETE`. `path` is complete: ids from the row are
  already in it, percent-encoded. A client should refuse a `path` that does not start with
  `/api/`.
- `body` is sent as JSON, as written, except that each `{"$field": "<name>"}` is replaced by
  what the operator entered for that field. `null` means no body. A placeholder may carry:
  - `"key": "<member>"`: the field's value is an object (a `select` option); use this member;
  - `"as": "slug"`: the typed text lowercased, every run of other characters as one dash
    (`"No curl"` becomes `no-curl`); `"prefix"` is put in front of the result;
  - `"or": <value>`: what to send when the field was left empty, instead of `null`;
  - `"nested": true`: the field's value (a `select` option that is a piece of body) is itself
    filled, so one field can choose a shape and another supply its content.

  A client that meets an `as` it does not know must refuse the action.
- `fields` are the inputs to ask for. `type` is one of:

  | `type` | Input | Value sent |
  |---|---|---|
  | `text` | one line | string, trimmed; empty and not required: `null` |
  | `secret` | one line, hidden | string, exactly as typed |
  | `number` | one line | number; empty and not required: `null` |
  | `bool` | a tick box | `true` or `false` |
  | `select` | one of `options` | the chosen option's `value` (text, or an object picked from with `key`) |
  | `list` | one line, comma separated | array of strings; empty: `[]` |
  | `map` | several lines of `KEY=VALUE` | object of strings; empty: `{}` |

  `required` fields must be filled before the request is sent. A field named `reason` with
  `required: true` is how an action says it needs a typed reason. `default` is the starting
  value (`"true"` or `"false"` for a `bool`, an option's `value` for a `select`).
  `must_equal`, when not empty, is text the operator must type exactly (for example the name
  of the thing being deleted); such a field is usually not used in the body.
  A client that meets a `type` it does not know must refuse the action and say so.
- `confirm`, when not empty, is text to show and have accepted before sending.
- `style` is `primary`, `normal` or `danger`.
- `success`, when not empty, replaces the default "done" message. `show` lists keys of the
  route's answer worth showing after success (for example the hash of the record it wrote).
- `refresh`: what to re-read afterwards. Always `"screen"` today.
- `ask`, when present, is a list of questions put **after the operator presses send and
  before anything is sent**, each `{when, text}`. Every question asked must be answered yes;
  a no drops the action. `when` is `{}` (always), `{"changed": F}` (the field's value differs
  from what it was when the dialog opened), `{"empty": F}`, or `{"field": F, "one_of": [...]}`.
  `F` names a field, or `name.KEY` for one entry of a `map` field. A client that meets a
  condition it does not know must refuse the action.
- `follow_up`, when present, is a list of `{status, has, text, resend}`: when the route
  answers with that HTTP status and its answer has a member named `has` (present and not
  null, false, zero or empty text), the client puts `text` as a question; on yes it sends the same
  request again with the members of `resend` added to the body. Each follow-up is used at
  most once per use of the action. This is how "the daemon refused, with a reason the
  operator may override" is described: the first request never carries the override.
- Question texts (`ask` and `follow_up`) may contain `{field:F}` (what the operator
  entered), `{was:F}` (what the field held when the dialog opened, after any `prefill`) and
  `{answer:KEY}` (a member of the daemon's answer, in a follow-up). Each may end `|fallback`,
  used when the value is empty: `{was:env.HESTIA_ROLE|member}`. Other braces are plain text.
- `each`, when present, is `{items: [...]}`: the request is sent once per item, in order,
  with `{item}` in `path` replaced by the item (percent-encoded) and the same body. Every
  item is attempted; follow-ups do not apply, so nothing is overridden; the client then
  reports how many were done and, for each that was not, the daemon's `error`.
- `prefill`, when present, is `{path, fields: {<field name>: <JSON pointer>}}`: an editor that
  starts from current values. When the operator opens it (not before), the client sends
  `GET path` to the daemon and fills each named field from the answer. If that read fails the
  editor must not open: saving defaults over real values would replace them. This is how a
  seat's config is edited. Its values are revealed only by `GET /api/config/seat/:id`, a read
  the daemon records; the description never contains them and never makes that read. The
  client makes it, by that route, when the operator asks, exactly as the dashboard does.

Answers follow the routes' existing meanings: `2xx` done; `202` recorded but waiting for more
operator signatures; `409` already settled or changed by someone else (re-read, do not present
it as the operator's mistake); anything else is a refusal whose `error` field says why.

Some bodies carry what the operator was looking at, so a change made elsewhere in the meantime
is refused instead of silently overwritten. Examples: a standing-grant edit carries
`expected_generation` and `expected_existing`; a gate ratification carries `expected` (the
file hashes the description saw). A client does nothing special for these: they are part of
`body`.

## The version field

`vocabulary` is the version of this document's vocabulary (block kinds, field types, action
properties). It is the constant `hestia_wire::SCREEN_VOCABULARY`, compiled by both the daemon
and the app.

- A new screen, column, row action or filter does **not** change it: those are data.
- A new block kind, field type or action property **does**.

History: 1 was the first vocabulary. 2 added `shared` on a `choices` block, the `map` field
type, object-valued `select` options with `key`, `as` / `prefix` / `or` on a placeholder, and
`prefill` on an action. 3 added questions on an action: `ask`, `follow_up` and `each`, the
`{field:..}` / `{was:..}` / `{answer:..}` forms in their texts, and `nested` on a placeholder.

A client compares it with the version it was built for. If the daemon's is higher, the client
says that this daemon describes screens in a newer format, and marks what it cannot draw.

## Example: the vault screen

```json
{
  "vocabulary": 1,
  "id": "govern.vault",
  "title": "Vault",
  "group": "Govern",
  "refresh_secs": 10,
  "blocks": [
    {"kind": "heading", "text": "Vault"},
    {"kind": "table",
     "title": "Entries (values are never shown)",
     "columns": [
       {"title": "Name", "weight": 5}, {"title": "Who may read", "weight": 5},
       {"title": "Scope", "weight": 3}, {"title": "Tags", "weight": 3},
       {"title": "Rotated", "weight": 4}],
     "empty": "The vault is empty.",
     "rows": [
       {"cells": ["github-pat", "codex", "", "ci", "2026-12-01 09:30 UTC"],
        "tone": "", "detail": "",
        "actions": [
          {"label": "Delete", "style": "danger", "method": "DELETE",
           "path": "/api/vault/github-pat", "body": null,
           "fields": [{"name": "confirm_name", "label": "Type the name to confirm",
                       "type": "text", "required": true, "help": "", "default": "",
                       "options": [], "must_equal": "github-pat"}],
           "confirm": "Delete 'github-pat' from the vault? Its value cannot be recovered.",
           "success": "", "show": [], "refresh": "screen"}]}]},
    {"kind": "form",
     "title": "Add a credential",
     "help": "With no allowed consumers, ANY member can read the entry. Lists are comma separated.",
     "action": {
       "label": "Add", "style": "primary", "method": "POST", "path": "/api/vault",
       "body": {"name": {"$field": "name"}, "value": {"$field": "value"},
                "allowed_consumers": {"$field": "allowed_consumers"},
                "scope": {"$field": "scope"}, "tags": {"$field": "tags"}},
       "fields": [
         {"name": "name", "label": "Name", "type": "text", "required": true, "help": "",
          "default": "", "options": [], "must_equal": ""},
         {"name": "value", "label": "Value", "type": "secret", "required": true,
          "help": "Sent to the daemon once and never shown again.",
          "default": "", "options": [], "must_equal": ""},
         {"name": "allowed_consumers", "label": "Who may read", "type": "list",
          "required": false, "help": "Member ids. Empty means anyone.",
          "default": "", "options": [], "must_equal": ""}],
       "confirm": "", "success": "", "show": [], "refresh": "screen"}}
  ]
}
```

## Which screens are described

| Screen id | Dashboard view | Built from | Actions offered |
|---|---|---|---|
| `agents` | agents | `GET /api/dashboard`, `/api/failures`, `/api/ui/member-aliases`, `/api/trust/derivation` | bypass / restore a member's gate, retire, reinstate, connect, unwire, set / clear a display name |
| `hubs` | hubs | `GET /api/hub/status`, `/memberships`, `/topics`, `/urls` | join, withdraw, make active, add / remove a hub, open a topic, reply |
| `channels` | channels | `GET /api/channel/binding`, `/outbox` | mark an outbox message answered |
| `devices` | devices | `GET /api/dashboard` | none: "not yet implemented" and the stored record, as on the dashboard |
| `deployment` | the header's update controls | `GET /api/dashboard` | one update control (check, update, retry, or none, as the dashboard would show); scheduled auto-update on / off |
| `govern.ledger` | govern, ledger; the pending banners | `GET /api/governance/ledger` | approve / deny an escalation; approve once, for now, standing (each with the reach: the path, the path and below, or a directory above), or refuse a scope request |
| `govern.grants` | govern, grants | `GET /api/dashboard` | grant a path, make standing, widen / narrow, edit, move, copy to another member, revoke; add to / remove from the floor |
| `govern.delegations` | agents, delegations panel | `GET /api/agents/:id/delegations` | delegate roles / actions, revoke |
| `govern.acts` | govern, acts | (forms), `GET /api/chain` | adjudicate, alias, amnesty |
| `govern.policy` | govern, policy | `GET /api/policy`, `GET /api/dashboard` | change the society preset, or one member's when a member is chosen; set / disable / revert a rule; add / remove a custom rule; give / revoke a member preset |
| `govern.config` | govern, runtime config | `GET /api/config/seat` | inspect and edit a seat or the shared set (the values are read by the recorded route when the editor opens), configure a new seat |
| `govern.vault` | govern, vault | `GET /api/vault` | add, delete |
| `govern.gates` | govern, gates | `GET /api/gates/verify` | ratify one, ratify all, forget |
| `govern.discover` | govern, discover | `GET /api/agents`, `GET /api/dashboard` | register a found harness; retire a recorded member nothing accounts for; retire all that never acted |

The member selector above the dashboard's views is the `member` filter (a `shared` choices
block) on agents, ledger, grants, delegations and policy.

## Keeping up with the dashboard

`core/src/server/http/screens/more.rs` has a test that reads the dashboard page and fails
when the page and the descriptions drift:

- every view in the page's navigation (`data-view`, `data-gov`) must be a described screen;
- every `/api/...` path the page uses must be in a table there (`DASHBOARD_ROUTES`) that says
  how the descriptions carry it: a read handler a screen is built from, a described action,
  or a reason it is not a screen. The table is kept by hand; the test extracts the paths
  from the page by pattern and checks both directions, and checks that what each line points
  at is really in the descriptions' source.

So a route or view added to the dashboard turns the daemon's tests red until it is described
or explained. What the test cannot see: a new button that reuses a route the page already
calls, with a different body. That is caught by review, not by the test.

## Where a description differs from the dashboard

In what is asked of the operator and what is sent to the daemon: nowhere. The cases that used
to differ are described the dashboard's way:

- **Retiring a member that acted recently**: the first request carries no override; the
  daemon's refusal (with its count of recent acts, or its reason for not being able to count)
  becomes a second question in the dashboard's words (`follow_up`), and only a yes sends
  again with `confirm_active`.
- **Retiring every member that never acted, at once** (discover): one reason and one evidence
  pointer, then the same retire route once per id, never with an override (`each`), as the
  dashboard loops over it; the result lists what the daemon refused.
- **Changing a seat's capacity role**: the dashboard's question, "Change capacity role for X
  from A to B?", asked only when the edit changes `HESTIA_ROLE` (`ask` with
  `{"changed": "env.HESTIA_ROLE"}`). The role it was comes from the values the editor opened
  with, which the client read by the recorded route; the description itself still carries
  no values.
- **Society preset**: the dashboard's "This loosens every member. Continue?" question, asked
  only when the chosen preset is looser than the one in force.
- **Adding a vault entry nobody is named to read**: the dashboard's "ANY member could read
  it. Add it anyway?" question, asked only when the reader list is empty.
- **Custom rule**: one form with a "matches" choice, as on the dashboard.
- **Granting ahead of a member's first connect**: offered only after the daemon refuses an
  unknown member id, as on the dashboard (`follow_up`).
- **Update / check**: one control, whichever the dashboard would show for what the deploy
  supervisor last reported.

A second test (`DASHBOARD_QUESTIONS` in `screens/more.rs`) keeps this true: every `confirm(`
and `prompt(` call in the dashboard page (41 today) must be matched by a line of a hand-kept
table that names the text in the descriptions asking the same thing.

What remains, each for a reason that holds for the dashboard too:

- **Sign-in** (`/api/operator/challenge`, `/api/operator/session`) is not a described screen.
  A description can only be read with a session, so whatever draws descriptions must sign in
  first, by itself. The dashboard's own sign-in is likewise page code that runs before any
  data route answers.
- **Devices** shows "Not yet implemented" and the stored record, because that is the
  dashboard's devices view (`renderDevices`, `core/src/server/dashboard/index.html` line
  4770): the daemon has no device-management routes for either to call.
- **How it is drawn** is the client's: where the dashboard puts successive browser prompts
  (a reason, then an evidence pointer), the client shows the same inputs in one dialog; a
  reason that the dashboard asks for only in some cases (a loosening, a widening) is a field
  that is always there and that the daemon requires in exactly those cases. Nothing more is
  sent and nothing is skipped.
- **The dashboard's waiting states** ("checking…", "updating…" in the moment between a click
  and the daemon's next report) live in the browser's memory. A description reflects what
  the daemon reports, so the same state appears on the next read.

One addition: on `govern.acts`, a table of the latest chain entries, which this work was
asked to include; the dashboard shows recent activity on its agents view only.
