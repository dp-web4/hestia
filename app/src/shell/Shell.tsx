import { useCallback, useEffect, useState } from "react";
import type { FormEvent } from "react";
import { APP_VERSION, blocksRoutes, compatTitle, sideLabel } from "../lib/compat";
import { openDashboard, setDaemonUrl, shellStatus, signIn, signOut } from "./api";
import type { ShellStatus } from "./api";

/**
 * The app's only screen of its own.
 *
 * 1. Which daemon, and is it a release this app can talk to.
 * 2. The identity vault: unlock it with the passphrase (first use imports
 *    ~/.hestia/operator.key into a new encrypted vault).
 * 3. Then the window shows that daemon's dashboard.
 *
 * The passphrase goes to the Rust side and nowhere else. No key and no session token ever
 * comes back to this page.
 */
export function Shell() {
  const [status, setStatus] = useState<ShellStatus | null>(null);
  const [urlDraft, setUrlDraft] = useState("");
  const [passphrase, setPassphrase] = useState("");
  const [otherVault, setOtherVault] = useState(false);
  const [vaultPath, setVaultPath] = useState("");
  const [acceptPlain, setAcceptPlain] = useState(false);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      const s = await shellStatus();
      setStatus(s);
      setUrlDraft((draft) => draft || s.daemon_url);
      setVaultPath((path) => path || s.operator.vault_path || "");
      return s;
    } catch (e) {
      setError(String(e));
      return null;
    }
  }, []);

  useEffect(() => {
    refresh();
  }, [refresh]);

  const run = async (label: string, work: () => Promise<void>) => {
    setBusy(label);
    setError(null);
    try {
      await work();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(null);
    }
  };

  const connect = (e: FormEvent) => {
    e.preventDefault();
    run("Connecting…", async () => {
      const saved = await setDaemonUrl(urlDraft);
      setUrlDraft(saved.daemon_url);
      setAcceptPlain(false);
      await refresh();
    });
  };

  const unlock = (e: FormEvent) => {
    e.preventDefault();
    run("Signing in…", async () => {
      await signIn(passphrase, otherVault ? vaultPath : undefined, acceptPlain);
      setPassphrase("");
      await refresh();
      await openDashboard(acceptPlain);
    });
  };

  const open = () => run("Opening the dashboard…", () => openDashboard(acceptPlain));

  const leave = () =>
    run("Signing out…", async () => {
      await signOut();
      await refresh();
    });

  const h = status?.handshake ?? null;
  const op = status?.operator ?? null;
  const exposed = status?.transport === "plain_http";
  const usable = !!h && (h.state === "compatible" || h.state === "skew") && (!exposed || acceptPlain);
  const canUnlock = !!op && (otherVault ? vaultPath.trim() !== "" : op.vault_exists || op.migration_available);

  return (
    <div className="shell">
      <header className="shell-brand">
        <img className="brand-mark" src="/brand/hestia-mark-white-64.png" alt="" />
        <span className="brand-text">Hestia</span>
        <span className="version">v{APP_VERSION}</span>
      </header>

      {error && (
        <div className="error-banner" role="alert">
          {error}
        </div>
      )}

      <section className="section">
        <h2>Daemon</h2>
        <form className="shell-row" onSubmit={connect}>
          <input
            className="shell-input"
            aria-label="Daemon address"
            value={urlDraft}
            onChange={(e) => setUrlDraft(e.target.value)}
            placeholder="http://127.0.0.1:7711"
            spellCheck={false}
            autoCapitalize="none"
          />
          <button className="btn" type="submit" disabled={!!busy || !urlDraft.trim()}>
            {status && urlDraft.trim().replace(/\/+$/, "") === status.daemon_url ? "Check again" : "Connect"}
          </button>
        </form>
        {!h && <p className="shell-note">Checking the daemon…</p>}
        {h && h.state === "unreachable" && (
          <div className="compat-banner compat-blocking shell-banner" role="alert" data-compat="unreachable">
            <strong>{compatTitle(h)}</strong>
            <span>{h.message}</span>
            <span>Nothing answered at {status?.daemon_url}. Start the daemon there, or enter its address above.</span>
          </div>
        )}
        {h && blocksRoutes(h) && (
          <div className="compat-banner compat-blocking shell-banner" role="alert" data-compat={h.state}>
            <strong>{compatTitle(h)}</strong>
            <span>{h.message}</span>
            <span className="compat-sides">
              daemon: {sideLabel(h.daemon_version, h.daemon_api_compat)}
              {h.daemon_build_id ? ` (build ${h.daemon_build_id})` : ""} — app:{" "}
              {sideLabel(h.app_version, h.app_api_compat)}
            </span>
          </div>
        )}
        {h && h.state === "skew" && (
          <div className="compat-banner compat-skew shell-banner" role="status" data-compat="skew">
            <strong>{compatTitle(h)}</strong>
            <span>{h.message}</span>
          </div>
        )}
        {h && h.state === "compatible" && (
          <p className="shell-note" data-compat="compatible">
            Connected: {sideLabel(h.daemon_version, h.daemon_api_compat)}
            {h.daemon_build_id ? ` (build ${h.daemon_build_id})` : ""}
          </p>
        )}
        {exposed && (
          <div className="compat-banner compat-skew shell-banner" role="alert" data-transport="plain_http">
            <strong>This connection is not encrypted</strong>
            <span>
              {status?.daemon_url} is on another machine and uses http. Anyone on the network between here and
              there could read your session and act as you on that daemon. Use an https address if the daemon has
              one.
            </span>
            <label className="shell-check">
              <input type="checkbox" checked={acceptPlain} onChange={(e) => setAcceptPlain(e.target.checked)} />
              I accept this for now (asked again each time the app starts)
            </label>
          </div>
        )}
      </section>

      <section className="section">
        <h2>Identity</h2>
        {op?.signed_in ? (
          <>
            <p className="shell-note">
              Unlocked as <code title={op.lct_id ?? ""}>{op.lct_id}</code>
            </p>
            <div className="shell-row">
              <button className="btn btn-primary" onClick={open} disabled={!!busy || !usable}>
                Open dashboard
              </button>
              <button className="btn" onClick={leave} disabled={!!busy}>
                Sign out
              </button>
            </div>
          </>
        ) : (
          <form onSubmit={unlock}>
            <div className="shell-row">
              <input
                className="shell-input"
                type="password"
                autoComplete="current-password"
                aria-label="Identity vault passphrase"
                placeholder="Identity vault passphrase"
                value={passphrase}
                onChange={(e) => setPassphrase(e.target.value)}
              />
              <button
                className="btn btn-primary"
                type="submit"
                disabled={!!busy || !usable || !passphrase || !canUnlock}
              >
                {op && !op.vault_exists && !otherVault ? "Import key and open dashboard" : "Unlock and open dashboard"}
              </button>
            </div>
            {op && !otherVault && op.vault_exists && (
              <p className="shell-note">
                Vault: <code>{op.vault_path}</code>
              </p>
            )}
            {op && !otherVault && !op.vault_exists && op.migration_available && (
              <p className="shell-note">
                No identity vault yet. The passphrase you choose here will encrypt a new one at{" "}
                <code>{op.vault_path}</code>, holding a copy of this machine's operator key (
                <code>~/.hestia/operator.key</code>, which is left as it is).
              </p>
            )}
            {op && !otherVault && !op.vault_exists && !op.migration_available && (
              <p className="shell-note" data-identity="none">
                No identity vault at <code>{op.vault_path}</code> and no operator key at{" "}
                <code>~/.hestia/operator.key</code> to import. Run the daemon's setup on this machine first, or
                open a vault file copied from a machine that has one. Creating a brand-new identity in the app is
                not available yet.
              </p>
            )}
            {otherVault && (
              <div className="shell-row">
                <input
                  className="shell-input"
                  aria-label="Identity vault file"
                  placeholder="/path/to/identity.vault"
                  value={vaultPath}
                  onChange={(e) => setVaultPath(e.target.value)}
                  spellCheck={false}
                  autoCapitalize="none"
                />
              </div>
            )}
            <button type="button" className="shell-link" onClick={() => setOtherVault((v) => !v)}>
              {otherVault ? "use the default vault" : "open another vault file…"}
            </button>
          </form>
        )}
        {busy && (
          <p className="shell-note" role="status">
            {busy}
          </p>
        )}
      </section>

      <p className="shell-foot">
        After sign-in this window shows the daemon's own dashboard. Your key stays in the encrypted vault; the
        dashboard is given a session, never the key.
      </p>
    </div>
  );
}
