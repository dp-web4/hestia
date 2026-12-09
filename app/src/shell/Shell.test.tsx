import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { Handshake, OperatorStatus } from "../lib/types";
import type { ShellStatus } from "./api";

const api = vi.hoisted(() => ({
  shellStatus: vi.fn(),
  setDaemonUrl: vi.fn(),
  signIn: vi.fn(),
  signOut: vi.fn(),
  openDashboard: vi.fn(),
}));
vi.mock("./api", () => api);

const { Shell } = await import("./Shell");

const handshake = (over: Partial<Handshake> = {}): Handshake => ({
  state: "compatible",
  app_version: "0.4.0",
  app_api_compat: 1,
  daemon_version: "0.4.0",
  daemon_build_id: "v0.4.0",
  daemon_api_compat: 1,
  message: "hestia 0.4.0 (build v0.4.0)",
  ...over,
});
const operator = (over: Partial<OperatorStatus> = {}): OperatorStatus => ({
  signed_in: false,
  lct_id: null,
  vault_path: "/home/u/.local/share/com.web4.hestia/identity.vault",
  vault_exists: true,
  migration_available: false,
  ...over,
});
const status = (h: Partial<Handshake> = {}, o: Partial<OperatorStatus> = {}): ShellStatus => ({
  daemon_url: "http://127.0.0.1:7711",
  handshake: handshake(h),
  operator: operator(o),
  transport: "private",
});

beforeEach(() => {
  for (const f of Object.values(api)) f.mockReset();
  api.openDashboard.mockResolvedValue(undefined);
});
afterEach(cleanup);

const unlockButton = () => screen.getByRole("button", { name: /open dashboard$/i }) as HTMLButtonElement;

describe("the app's one screen", () => {
  it("names an incompatible daemon and will not sign in to it", async () => {
    api.shellStatus.mockResolvedValue(
      status({
        state: "incompatible",
        daemon_api_compat: 2,
        message: "incompatible daemon: it serves operator API v2; this app speaks v1.",
      }),
    );
    render(<Shell />);
    expect(await screen.findByText("Incompatible daemon")).toBeTruthy();
    expect(screen.getByText(/it serves operator API v2/)).toBeTruthy();
    fireEvent.change(screen.getByLabelText("Identity vault passphrase"), { target: { value: "pw" } });
    expect(unlockButton().disabled).toBe(true);
    expect(api.signIn).not.toHaveBeenCalled();
  });

  it("says when nothing answers at the address", async () => {
    api.shellStatus.mockResolvedValue(status({ state: "unreachable", message: "daemon unreachable: refused" }));
    render(<Shell />);
    expect(await screen.findByText("Daemon unreachable")).toBeTruthy();
    expect(unlockButton().disabled).toBe(true);
  });

  it("unlocks with the passphrase, then opens the dashboard", async () => {
    api.shellStatus.mockResolvedValue(status());
    api.signIn.mockResolvedValue(operator({ signed_in: true, lct_id: "lct:web4:x" }));
    render(<Shell />);
    await screen.findByText(/^Connected:/);
    fireEvent.change(screen.getByLabelText("Identity vault passphrase"), { target: { value: "correct horse" } });
    fireEvent.click(unlockButton());
    await waitFor(() => expect(api.openDashboard).toHaveBeenCalledTimes(1));
    expect(api.signIn).toHaveBeenCalledWith("correct horse", undefined, false);
    expect(api.openDashboard).toHaveBeenCalledWith(false);
    // The passphrase does not linger in the page once it has been handed over.
    expect((screen.queryByLabelText("Identity vault passphrase") as HTMLInputElement | null)?.value ?? "").toBe("");
  });

  it("warns about plain http to another machine and waits for the person to accept it", async () => {
    api.shellStatus.mockResolvedValue({ ...status(), daemon_url: "http://sprout.local:7711", transport: "plain_http" });
    api.signIn.mockResolvedValue(operator({ signed_in: true, lct_id: "lct:web4:x" }));
    render(<Shell />);
    expect(await screen.findByText("This connection is not encrypted")).toBeTruthy();
    fireEvent.change(screen.getByLabelText("Identity vault passphrase"), { target: { value: "pw" } });
    expect(unlockButton().disabled).toBe(true);
    fireEvent.click(screen.getByRole("checkbox"));
    expect(unlockButton().disabled).toBe(false);
    fireEvent.click(unlockButton());
    await waitFor(() => expect(api.openDashboard).toHaveBeenCalledWith(true));
    expect(api.signIn).toHaveBeenCalledWith("pw", undefined, true);
  });

  it("shows a refused sign-in and does not open the dashboard", async () => {
    api.shellStatus.mockResolvedValue(status());
    api.signIn.mockRejectedValue("identity vault authentication failed");
    render(<Shell />);
    await screen.findByText(/^Connected:/);
    fireEvent.change(screen.getByLabelText("Identity vault passphrase"), { target: { value: "wrong" } });
    fireEvent.click(unlockButton());
    expect(await screen.findByText("identity vault authentication failed")).toBeTruthy();
    expect(api.openDashboard).not.toHaveBeenCalled();
  });

  it("with no vault and no key to import, says so instead of offering a button that cannot work", async () => {
    api.shellStatus.mockResolvedValue(status({}, { vault_exists: false, migration_available: false }));
    render(<Shell />);
    expect(await screen.findByText(/Creating a brand-new identity in the app is not available yet/)).toBeTruthy();
    fireEvent.change(screen.getByLabelText("Identity vault passphrase"), { target: { value: "pw" } });
    expect(unlockButton().disabled).toBe(true);
  });

  it("saves a new daemon address and re-checks it", async () => {
    api.shellStatus.mockResolvedValue(status());
    api.setDaemonUrl.mockResolvedValue({ daemon_url: "http://sprout.local:7711" });
    render(<Shell />);
    await screen.findByText(/^Connected:/);
    fireEvent.change(screen.getByLabelText("Daemon address"), { target: { value: "http://sprout.local:7711/" } });
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    await waitFor(() => expect(api.setDaemonUrl).toHaveBeenCalledWith("http://sprout.local:7711/"));
    await waitFor(() => expect(api.shellStatus).toHaveBeenCalledTimes(2));
  });

  it("when already unlocked, offers the dashboard and sign-out, and no passphrase box", async () => {
    api.shellStatus.mockResolvedValue(status({}, { signed_in: true, lct_id: "lct:web4:mb32:babc" }));
    api.signOut.mockResolvedValue(operator());
    render(<Shell />);
    fireEvent.click(await screen.findByRole("button", { name: "Open dashboard" }));
    await waitFor(() => expect(api.openDashboard).toHaveBeenCalledTimes(1));
    expect(screen.queryByLabelText("Identity vault passphrase")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
    await waitFor(() => expect(api.signOut).toHaveBeenCalledTimes(1));
  });
});
