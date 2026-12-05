import { describe, expect, it, vi } from "vitest";

import {
  daemonFailingMessage,
  desktopConnectUrl,
  detectDaemonFailing,
  resolveDesktopConnection,
  type DesktopConnectionProbes,
  type DetectedServeState,
} from "./desktopServe";

vi.mock("./platform", () => ({ isTauri: true }));
const invokeMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (cmd: string) => invokeMock(cmd) }));

const daemon = (overrides: Partial<DetectedServeState> = {}): DetectedServeState => ({
  pid: 1234,
  port: 7420,
  exposure: "local",
  base_url: "http://127.0.0.1:7420/token",
  token: "token",
  started_at: 0,
  ...overrides,
});

const probes = (overrides: Partial<DesktopConnectionProbes> = {}): DesktopConnectionProbes => ({
  detect: vi.fn(async () => null),
  binaryAvailable: vi.fn(async () => false),
  start: vi.fn(async () => {}),
  poll: vi.fn(async () => null),
  ...overrides,
});

describe("desktop launch connection", () => {
  it("connects to a running daemon without waiting for a click", async () => {
    const found = daemon();
    const plan = await resolveDesktopConnection(probes({ detect: vi.fn(async () => found) }));
    expect(plan).toEqual({ kind: "connect", state: found, started: false });
  });

  it("starts a daemon itself when none is running", async () => {
    const started = daemon({ pid: 4321 });
    const start = vi.fn(async () => {});
    const plan = await resolveDesktopConnection(
      probes({ binaryAvailable: vi.fn(async () => true), start, poll: vi.fn(async () => started) }),
    );
    expect(start).toHaveBeenCalledOnce();
    expect(plan).toEqual({ kind: "connect", state: started, started: true });
  });

  it("does not auto-connect LAN, which needs its certificate trusted first", async () => {
    const lan = daemon({ exposure: "lan" });
    const plan = await resolveDesktopConnection(probes({ detect: vi.fn(async () => lan) }));
    expect(plan).toEqual({ kind: "confirm-lan", state: lan });
  });

  it("falls back to manual entry when there is no forge binary to start", async () => {
    const start = vi.fn(async () => {});
    const plan = await resolveDesktopConnection(probes({ start }));
    expect(start).not.toHaveBeenCalled();
    expect(plan).toEqual({ kind: "manual", reason: "no-binary" });
  });

  it("reports a spawn failure instead of pretending it started", async () => {
    const plan = await resolveDesktopConnection(
      probes({
        binaryAvailable: vi.fn(async () => true),
        start: vi.fn(async () => {
          throw new Error("forge vanished from PATH");
        }),
      }),
    );
    expect(plan).toEqual({
      kind: "manual",
      reason: "start-failed",
      message: "forge vanished from PATH",
    });
  });

  it("reports a daemon that never came up", async () => {
    const plan = await resolveDesktopConnection(
      probes({ binaryAvailable: vi.fn(async () => true) }),
    );
    expect(plan).toEqual({ kind: "manual", reason: "start-timeout" });
  });

  it("connects to a lan daemon through its certificate fingerprint", async () => {
    const fp = `sha256:${"ab".repeat(32)}`;
    const found = daemon({ exposure: "lan", base_url: "https://192.168.1.20:7420/tok", token: "tok", fingerprint: fp });
    const plan = await resolveDesktopConnection(probes({ detect: vi.fn(async () => found) }));
    expect(plan).toEqual({ kind: "connect", state: found, started: false });
    expect(desktopConnectUrl(found)).toContain(`fp=${fp}`);
  });

  it("keeps the hint for a lan daemon whose certificate could not be read", async () => {
    const found = daemon({ exposure: "lan", fingerprint: null });
    const plan = await resolveDesktopConnection(probes({ detect: vi.fn(async () => found) }));
    expect(plan).toEqual({ kind: "confirm-lan", state: found });
  });
});

describe("daemon failing notice", () => {
  it("names the failure count, exit code, last error and the doctor remedy", () => {
    const text = daemonFailingMessage({ last: 1, failures: 3, exit_code: 78, error: "schema too new" });
    expect(text).toContain("3 failed starts");
    expect(text).toContain("exit 78");
    expect(text).toContain("schema too new");
    expect(text).toContain("forge doctor");
  });

  it("survives a single failure with no exit code and an empty error", () => {
    const text = daemonFailingMessage({ last: 1, failures: 1, error: " " });
    expect(text).toContain("1 failed start,");
    expect(text).not.toContain("exit");
    expect(text).toContain("last error: unknown");
  });
});

describe("detectDaemonFailing", () => {
  it("rejects on an invoke error so the banner keeps its last state", async () => {
    invokeMock.mockRejectedValueOnce(new Error("ipc hiccup"));
    await expect(detectDaemonFailing()).rejects.toThrow("ipc hiccup");
  });

  it("answers null when the daemon is healthy", async () => {
    invokeMock.mockResolvedValueOnce(null);
    await expect(detectDaemonFailing()).resolves.toBeNull();
  });
});
