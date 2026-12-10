#!/usr/bin/env node
// Runs the dashboard's real sign-in code (sliced from index.html) in two worlds:
//
//   an ordinary browser   nothing changes: a 401 opens the key-file overlay, and the page
//                         never looks for an app to ask;
//   inside the Hestia app the page asks the app for a session with ONE call that carries no
//                         arguments, never opens the overlay, never calls the challenge or
//                         session routes itself, and never touches localStorage (where the
//                         browser flow keeps the raw key).
//
// The app side of the same contract is tested in app/src-tauri (shell.rs and
// tests/shell_bridge.rs). Usage: node tools/dashboard_shell_bridge_test.mjs
import { readFileSync } from 'node:fs';

const html = readFileSync(new URL('../core/src/server/dashboard/index.html', import.meta.url), 'utf8');
const from = html.indexOf('  const auth = (() => {');
const to = html.indexOf('  const apiFetch = auth.apiFetch;', from);
if (from < 0 || to < 0) {
  console.error('dashboard_shell_bridge_test: cannot find the sign-in block; the layout moved and this check is blind');
  process.exit(1);
}
const code = html.slice(from, to);

function storage() {
  const m = new Map();
  const log = [];
  return {
    log, m,
    getItem: (k) => { log.push(['get', k]); return m.has(k) ? m.get(k) : null; },
    setItem: (k, v) => { log.push(['set', k]); m.set(k, String(v)); },
    removeItem: (k) => { log.push(['remove', k]); m.delete(k); },
  };
}

// One page load. `shellGlobals` is what the app would have put on `window`; `respond(path,
// bearer)` is the daemon.
function world({ shellGlobals = {}, respond }) {
  const fetched = [];
  const overlays = [];
  const leave = { hidden: true, onclick: null };
  const session = storage();
  const local = storage();
  const el = () => ({ style: {}, files: [], value: '', onclick: null, focus() {}, remove() {} });
  const document = {
    body: { appendChild: (o) => overlays.push(o) },
    createElement: () => ({ ...el(), querySelector: () => el() }),
    getElementById: (id) => (id === 'shell-leave' ? leave : null),
  };
  const window = { isSecureContext: true, ...shellGlobals };
  const fetch = async (path, opts = {}) => {
    const bearer = (opts.headers && opts.headers.authorization) || null;
    fetched.push([path, bearer]);
    const status = respond(path, bearer);
    return { status, ok: status >= 200 && status < 300, json: async () => ({}) };
  };
  const auth = new Function('window', 'document', 'sessionStorage', 'localStorage', 'fetch', 'crypto',
    `${code}\n  return auth;`)(window, document, session, local, fetch, { subtle: {} });
  return { auth, fetched, overlays, leave, session, local };
}

const tick = () => new Promise((r) => setTimeout(r, 20));
let fails = 0;
const check = (name, ok, detail = '') => {
  if (!ok) { fails += 1; console.error(`FAIL ${name}${detail ? `: ${detail}` : ''}`); }
};

// The app, as the page sees it: a flag plus Tauri's invoke.
function app(answers) {
  const calls = [];
  const globals = {
    __HESTIA_SHELL__: true,
    __TAURI_INTERNALS__: {
      invoke: (...args) => {
        calls.push(args);
        const a = answers.shift();
        return a instanceof Error ? Promise.reject(a) : Promise.resolve(a);
      },
    },
  };
  return { calls, globals };
}
const needs = (good) => (path, bearer) => (bearer === `Bearer ${good}` ? 200 : 401);

// 1. Ordinary browser: the overlay opens, exactly as before.
{
  const w = world({ respond: () => 401 });
  w.auth.apiFetch('/api/dashboard');
  await tick();
  check('browser: a 401 opens the key-file overlay', w.overlays.length === 1);
  check('browser: the sign-out-to-app button stays hidden', w.leave.hidden === true && w.leave.onclick === null);
}

// 2. Half the signals is not the app: the flag without Tauri, or Tauri without the flag.
for (const [name, g] of [
  ['flag only', { __HESTIA_SHELL__: true }],
  ['some other Tauri wrapper', { __TAURI_INTERNALS__: { invoke: () => { throw new Error('must not be called'); } } }],
]) {
  const w = world({ shellGlobals: g, respond: () => 401 });
  w.auth.apiFetch('/api/dashboard');
  await tick();
  check(`browser (${name}): still the overlay`, w.overlays.length === 1 && w.leave.hidden === true);
}

// 3. Inside the app: one argument-free call, then the request goes out with that session.
{
  const a = app(['tok-1']);
  const w = world({ shellGlobals: a.globals, respond: needs('tok-1') });
  const res = await w.auth.apiFetch('/api/dashboard');
  check('app: the request succeeds with the session the app returned', res.status === 200);
  check('app: asked the app exactly once, by name, with no arguments',
    a.calls.length === 1 && a.calls[0].length === 1 && a.calls[0][0] === 'dashboard_session',
    JSON.stringify(a.calls));
  check('app: no overlay', w.overlays.length === 0);
  check('app: the page never calls the challenge or session routes itself',
    !w.fetched.some(([p]) => p.startsWith('/api/operator/')), JSON.stringify(w.fetched));
  check('app: localStorage (where a browser keeps the raw key) is never touched', w.local.log.length === 0,
    JSON.stringify(w.local.log));
  check('app: the hub card can read the session where it always did',
    w.session.m.get('hestia_op_token') === 'tok-1');
  check('app: the sign-out-to-app button is shown', w.leave.hidden === false && typeof w.leave.onclick === 'function');
}

// 4. A token saved by an earlier load (a reload inside the app, or a load after the menu's
//    Sign out) is never reused: the app is the only source of a session, so the first call
//    goes without one and the app is asked. This world is built by hand with a saved token.
{
  const a = app(['tok-2']);
  const fetched = [];
  const session = storage();
  session.m.set('hestia_op_token', 'stale');
  const auth = new Function('window', 'document', 'sessionStorage', 'localStorage', 'fetch', 'crypto',
    `${code}\n  return auth;`)(
    { isSecureContext: true, ...a.globals },
    { body: { appendChild() { check('app: stale session opens no overlay', false); } }, createElement: () => ({}), getElementById: () => null },
    session, storage(),
    async (path, opts = {}) => {
      const bearer = (opts.headers && opts.headers.authorization) || null;
      fetched.push(bearer);
      const status = bearer === 'Bearer tok-2' ? 200 : 401;
      return { status, ok: status === 200, json: async () => ({}) };
    }, { subtle: {} });
  const res = await auth.apiFetch('/api/dashboard');
  check('app: a token saved by an earlier load is never reused',
    res.status === 200 && !fetched.includes('Bearer stale') && fetched[0] === null
      && fetched[1] === 'Bearer tok-2' && a.calls.length === 1,
    JSON.stringify({ fetched, calls: a.calls }));
  check('app: after the load, the saved session is the one the app gave',
    session.m.get('hestia_op_token') === 'tok-2', JSON.stringify([...session.m]));
}

// 5. Many requests refused at once ask the app once.
{
  const a = app(['tok-3']);
  const w = world({ shellGlobals: a.globals, respond: needs('tok-3') });
  const all = await Promise.all([1, 2, 3, 4].map((i) => w.auth.apiFetch(`/api/x${i}`)));
  check('app: four concurrent refusals make one call to the app',
    a.calls.length === 1 && all.every((r) => r.status === 200), JSON.stringify(a.calls));
}

// 6. The app refuses (vault locked, daemon changed): the caller gets the app's sentence, and
//    the page does not fall back to asking for a key.
{
  const a = app([new Error('not signed in')]);
  const w = world({ shellGlobals: a.globals, respond: () => 401 });
  let said = null;
  try { await w.auth.apiFetch('/api/dashboard'); } catch (e) { said = String(e.message || e); }
  check('app: a refusal by the app reaches the caller', said === 'not signed in', String(said));
  check('app: a refusal by the app never opens the key overlay', w.overlays.length === 0);
}

// 7. A non-string answer is not a session.
{
  const a = app([{ token: 'x' }]);
  const w = world({ shellGlobals: a.globals, respond: () => 401 });
  let threw = false;
  try { await w.auth.apiFetch('/api/dashboard'); } catch { threw = true; }
  check('app: an answer that is not a string is refused', threw && !w.session.m.has('hestia_op_token'));
}

// 8. Sign out: drop the session here, then one argument-free call to the app.
{
  const a = app(['tok-4', null]);
  const w = world({ shellGlobals: a.globals, respond: needs('tok-4') });
  await w.auth.apiFetch('/api/dashboard');
  w.leave.onclick();
  await tick();
  check('app: sign out forgets the session in the page', !w.session.m.has('hestia_op_token'));
  check('app: sign out is one argument-free call',
    a.calls.length === 2 && a.calls[1].length === 1 && a.calls[1][0] === 'dashboard_leave', JSON.stringify(a.calls));
}

// 9. The whole page names exactly two app commands, and carries the marker the app requires.
{
  const named = new Set([...html.matchAll(/shell\('([a-z_]+)'\)/g)].map((m) => m[1]));
  check('page: the only app commands it names are dashboard_session and dashboard_leave',
    named.size === 2 && named.has('dashboard_session') && named.has('dashboard_leave'), [...named].join(','));
  check('page: __TAURI_INTERNALS__ is used nowhere outside the guarded bridge',
    html.split('__TAURI_INTERNALS__').length - 1 === 3);
  check('page: carries the marker the app looks for before showing it',
    html.includes('<meta name="hestia-shell-bridge" content="1" />'));
}

console.log(`dashboard shell bridge: ${fails ? 'FAILED' : 'PASS'} (${fails} failure(s))`);
process.exit(fails ? 1 : 0);
