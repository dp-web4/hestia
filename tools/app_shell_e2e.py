#!/usr/bin/env python3
"""Drive the BUILT Hestia app in a real window against a real daemon, end to end.

What the unit tests cannot show is the whole thing working together in the system web view:
the app's page, the window navigating to the daemon's dashboard, the dashboard finding the
app, the app answering it across origins, and the way back. This does exactly what a person
would do, through WebDriver (tauri-driver + WebKitWebDriver), and checks what they would see:

  1. the app opens on its own screen; type the daemon address, Connect, see it is compatible;
  2. type a passphrase and press the button: the vault is created from the operator key,
     the daemon is signed in to, and the window shows the daemon's dashboard;
  3. the dashboard goes "live" (its gated API calls succeed) without ever showing its
     key-file sign-in, and no key is in the page's storage;
  4. from the dashboard page, the app's other commands (passphrase, change address, status)
     are refused, while the two bridge commands are the ones the page used;
  5. "sign out" returns to the app's screen, locked, and the dashboard can no longer be
     reached by navigating to it.

Run by .github/workflows/app-linux.yml. Needs: the app binary, a daemon on --daemon whose
operator key is at $HOME/.hestia/operator.key, tauri-driver on PATH, a display (xvfb-run).

    python3 tools/app_shell_e2e.py --app <path/to/hestia-app> --daemon http://127.0.0.1:7797

NEVER point it at a daemon you use: it signs in as the operator. It refuses port 7711.
"""
from __future__ import annotations

import argparse
import os
import subprocess
import sys
import time
import urllib.request

from selenium import webdriver
from selenium.webdriver.common.by import By
from selenium.webdriver.common.options import ArgOptions
from selenium.webdriver.support.ui import WebDriverWait

DRIVER = "http://127.0.0.1:4444"
PASSPHRASE = "e2e-only-passphrase"
STEP = [0]


def say(msg: str) -> None:
    STEP[0] += 1
    print(f"[{STEP[0]:02d}] {msg}", flush=True)


def wait_port(url: str, seconds: int) -> None:
    end = time.time() + seconds
    while time.time() < end:
        try:
            urllib.request.urlopen(url + "/status", timeout=2).read()
            return
        except Exception:
            time.sleep(0.5)
    raise SystemExit(f"tauri-driver did not answer at {url}")


def js(driver, script: str, *args):
    return driver.execute_script(script, *args)


def invoke_from_page(driver, cmd: str, args: dict | None = None) -> dict:
    """Call an app command from whatever page the window shows; {ok, value|error}."""
    return driver.execute_async_script(
        """
        const [cmd, args, done] = arguments;
        const t = window.__TAURI_INTERNALS__;
        if (!t || typeof t.invoke !== 'function') { done({ok: false, error: 'no invoke on this page'}); return; }
        t.invoke(cmd, args || {}).then(
          (v) => done({ok: true, value: (typeof v === 'string' ? '<string of ' + v.length + '>' : v)}),
          (e) => done({ok: false, error: String(e)}));
        """,
        cmd, args or {})


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--app", required=True)
    ap.add_argument("--daemon", required=True)
    ap.add_argument("--shots", default=".")
    a = ap.parse_args()
    daemon = a.daemon.rstrip("/")
    if daemon.endswith(":7711"):
        raise SystemExit("refused: port 7711 is the live daemon's; use an isolated daemon")
    key = os.path.join(os.environ["HOME"], ".hestia", "operator.key")
    if not os.path.exists(key):
        raise SystemExit(f"no operator key at {key}: the app would have nothing to import")

    log = open(os.path.join(a.shots, "tauri-driver.log"), "w")
    td = subprocess.Popen(["tauri-driver"], stdout=log, stderr=subprocess.STDOUT)
    driver = None
    try:
        wait_port(DRIVER, 30)
        opts = ArgOptions()
        opts.set_capability("browserName", "wry")
        opts.set_capability("tauri:options", {"application": os.path.abspath(a.app)})
        driver = webdriver.Remote(command_executor=DRIVER, options=opts)
        driver.set_script_timeout(30)
        wait = WebDriverWait(driver, 60)

        def shot(name: str) -> None:
            try:
                driver.save_screenshot(os.path.join(a.shots, name + ".png"))
            except Exception as e:  # a screenshot is evidence, never the test
                print(f"   (no screenshot {name}: {e})")

        # ---- 1. the app's own screen ----
        address = wait.until(lambda d: d.find_element(By.CSS_SELECTOR, 'input[aria-label="Daemon address"]'))
        home = driver.current_url
        say(f"app opened on its own page: {home}")
        assert not home.startswith("http://127.0.0.1"), home
        assert js(driver, "return window.__HESTIA_SHELL__ === true"), "the app did not set its flag"
        refused = invoke_from_page(driver, "dashboard_session")
        assert not refused["ok"], f"the app's own page could call the dashboard bridge: {refused}"
        say(f"the app's own page cannot call the dashboard bridge: {refused['error'][:90]}")

        js(driver, """
          const el = arguments[0];
          const set = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set;
          set.call(el, arguments[1]);
          el.dispatchEvent(new Event('input', {bubbles: true}));
        """, address, daemon)
        js(driver, "arguments[0].closest('form').querySelector('button[type=submit]').click()", address)
        wait.until(lambda d: d.find_elements(By.CSS_SELECTOR, '[data-compat="compatible"], [data-compat="skew"]'))
        say("daemon address saved; the app reports: "
            + driver.find_element(By.CSS_SELECTOR, '[data-compat]').text.replace("\n", " ")[:120])
        shot("1-app-screen")

        # ---- 2. unlock, which opens the dashboard ----
        pw = driver.find_element(By.CSS_SELECTOR, 'input[type="password"]')
        button = js(driver, "return arguments[0].closest('form').querySelector('button[type=submit]')", pw)
        say(f"sign-in button reads: {button.text!r}")
        assert "open dashboard" in button.text.lower(), button.text
        pw.send_keys(PASSPHRASE)
        wait.until(lambda d: button.is_enabled())
        button.click()
        try:
            wait.until(lambda d: d.current_url.startswith(daemon + "/"))
        except Exception:
            shot("2-FAILED-to-open-dashboard")
            errs = [e.text for e in driver.find_elements(By.CSS_SELECTOR, '[role="alert"]')]
            raise SystemExit(f"the window never reached the dashboard; it shows {driver.current_url}; alerts: {errs}")
        say(f"the window now shows the daemon's dashboard: {driver.current_url}")

        # ---- 3. the dashboard is signed in by the app, with no key in the page ----
        try:
            wait.until(lambda d: d.find_element(By.ID, "live-status").text.strip() == "live")
        except Exception:
            shot("3-FAILED-not-live")
            raise SystemExit("the dashboard never went live; header says: "
                             + repr(driver.find_element(By.ID, "live-status").text)
                             + "; key overlay present: "
                             + str(bool(driver.find_elements(By.ID, "op-cred-go"))))
        say("dashboard header reads 'live': its gated API calls are succeeding")
        assert not driver.find_elements(By.ID, "op-cred-go"), "the key-file sign-in overlay was shown inside the app"
        page = js(driver, """
          return {
            flag: window.__HESTIA_SHELL__ === true,
            token: (sessionStorage.getItem('hestia_op_token') || '').length,
            savedKey: localStorage.getItem('hestia_op_cred'),
            localKeys: Object.keys(localStorage),
            leaveShown: !document.getElementById('shell-leave').hidden,
            title: document.title,
          };""")
        say(f"page state: {page}")
        assert page["flag"] and page["token"] > 0 and page["leaveShown"], page
        assert page["savedKey"] is None, "a key was stored in the page"
        gated = driver.execute_async_script("""
          const done = arguments[arguments.length - 1];
          fetch('/api/agents', {headers: {authorization: 'Bearer ' + sessionStorage.getItem('hestia_op_token')}})
            .then((r) => done(r.status), (e) => done(String(e)));""")
        assert gated == 200, f"the session the app handed over did not open /api/agents: {gated}"
        say("the session the app handed over opens a gated route (GET /api/agents -> 200)")
        shot("3-dashboard-live")

        # ---- 4. what the dashboard page may and may not ask the app for ----
        for cmd, args in [
            ("operator_sign_in", {"passphrase": "x", "vaultPath": None, "acceptPlainHttp": True}),
            ("set_daemon_url", {"url": "http://127.0.0.1:1"}),
            ("shell_status", {}),
            ("open_dashboard", {"acceptPlainHttp": True}),
            ("operator_sign_out", {}),
            ("vault_list", {}),
        ]:
            r = invoke_from_page(driver, cmd, args)
            assert not r["ok"], f"the dashboard page was allowed to call {cmd}: {r}"
            say(f"dashboard page -> {cmd}: refused ({r['error'][:70]})")
        again = invoke_from_page(driver, "dashboard_session")
        assert again["ok"], f"the dashboard page could not ask for a session: {again}"
        say(f"dashboard page -> dashboard_session: answered ({again['value']})")

        # ---- 5. sign out: back to the app, locked, dashboard unreachable ----
        js(driver, "document.getElementById('shell-leave').click()")
        wait.until(lambda d: not d.current_url.startswith(daemon))
        wait.until(lambda d: d.find_elements(By.CSS_SELECTOR, 'input[type="password"]'))
        say(f"sign out returned the window to the app's page, locked: {driver.current_url}")
        # The window refuses this navigation, so the page never "finishes loading": without a
        # short limit WebDriver waits out its five-minute default before giving up.
        driver.set_page_load_timeout(15)
        try:
            driver.get(daemon + "/")
        except Exception as e:
            print(f"   (navigating to the dashboard while locked did not load: {type(e).__name__})")
        time.sleep(2)
        assert not driver.current_url.startswith(daemon), (
            f"the dashboard was reachable after sign-out: {driver.current_url}")
        say(f"while locked, the window will not go to the dashboard (still at {driver.current_url})")
        shot("5-signed-out")
        print("app shell end to end: PASS")
        return 0
    finally:
        if driver is not None:
            try:
                driver.quit()
            except Exception:
                pass
        td.terminate()
        log.close()


if __name__ == "__main__":
    sys.exit(main())
