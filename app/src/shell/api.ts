import { invoke } from "@tauri-apps/api/core";
import type { Handshake, OperatorStatus } from "../lib/types";

/**
 * Everything the app's own page can ask the Rust side for: five commands (the `local-shell`
 * permission in src-tauri/permissions/shell.toml). None of them returns a key or a session
 * token; the token only ever goes to the daemon's dashboard page, which asks for it itself.
 */
export interface ShellStatus {
  daemon_url: string;
  handshake: Handshake;
  operator: OperatorStatus;
  /** "plain_http": the daemon is on another machine and the connection is not encrypted. */
  transport: "private" | "plain_http";
}

export const shellStatus = () => invoke<ShellStatus>("shell_status");

export const setDaemonUrl = (url: string) => invoke<{ daemon_url: string }>("set_daemon_url", { url });

export const signIn = (passphrase: string, vaultPath?: string, acceptPlainHttp = false) =>
  invoke<OperatorStatus>("operator_sign_in", { passphrase, vaultPath: vaultPath ?? null, acceptPlainHttp });

export const signOut = () => invoke<OperatorStatus>("operator_sign_out");

/** Replace this page with the daemon's dashboard. Resolves just before the window navigates. */
export const openDashboard = (acceptPlainHttp = false) => invoke<void>("open_dashboard", { acceptPlainHttp });
