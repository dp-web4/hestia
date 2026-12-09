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
| `choices` | `param`, `label`, `current`, `options: [{value, label}]` | a filter: choosing an option re-reads the screen with `?param=value` |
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
  what the operator entered for that field. `null` means no body.
- `fields` are the inputs to ask for. `type` is one of:

  | `type` | Input | Value sent |
  |---|---|---|
  | `text` | one line | string, trimmed; empty and not required: `null` |
  | `secret` | one line, hidden | string, exactly as typed |
  | `number` | one line | number; empty and not required: `null` |
  | `bool` | a tick box | `true` or `false` |
  | `select` | one of `options` | the chosen option's `value` |
  | `list` | one line, comma separated | array of strings; empty: `[]` |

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
| `agents` | agents | `GET /api/dashboard` | bypass / restore a member's gate, retire, reinstate |
| `hubs` | hubs | `GET /api/hub/status`, `/memberships`, `/topics`, `/urls` | join, withdraw, make active, add / remove a hub, open a topic, reply |
| `channels` | channels | `GET /api/channel/binding`, `/outbox` | mark an outbox message answered |
| `govern.ledger` | govern, ledger | `GET /api/governance/ledger` | approve / deny an escalation; approve once, for now, standing, or refuse a scope request |
| `govern.grants` | govern, grants | `GET /api/dashboard` | grant a path, make standing, widen / narrow, edit, move, revoke; add to / remove from the floor |
| `govern.acts` | govern, acts | (forms), `GET /api/chain` | adjudicate, alias, amnesty |
| `govern.policy` | govern, policy | `GET /api/policy`, `GET /api/dashboard` | change preset, set / disable / revert a rule, remove a custom rule, give / revoke a member preset |
| `govern.config` | govern, runtime config | `GET /api/config/seat` | none (read-only) |
| `govern.vault` | govern, vault | `GET /api/vault` | add, delete |
| `govern.gates` | govern, gates | `GET /api/gates/verify` | ratify one, ratify all, forget |
| `govern.discover` | govern, discover | `GET /api/agents` | register a found harness |

Not described yet:

- **devices**: the dashboard itself shows "not yet implemented".
- **Picking one member to scope a whole screen.** The dashboard has a member selector above
  the govern views; the descriptions show all members in one table with a member column.
- **Adding a custom policy rule** and **editing a seat's runtime config.** Both need the
  client to assemble a structured document; the screens say so and point to the dashboard.
- **Scope-request breadth.** The dashboard's pending-request dialog can grant a parent path or
  a whole subtree; the ledger screen offers the exact path asked for (once, for now, or
  standing).
- **Delegations, display names for members, grant duplication, the trust-derivation detail
  and the deployment update controls.**
- On `govern.acts`, the table of latest chain entries is an addition: the dashboard shows its
  recent activity on the agents view only.
