import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ipc } from "./lib/ipc";
import type { FileInfo, Preflight } from "./lib/ipc-types";
import { initialState, pickTarget, useAppStore } from "./store";

const state = useAppStore.getState;
const source = "/demo/Intro_v05.aep";
const old = "/demo/Lower_thirds.aep";
const ok = (target: number): Preflight => ({
  target, blocked: false, experimental: target !== 24, changeCount: 0, notes: [],
});
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => { resolve = done; });
  return { promise, resolve };
}

beforeEach(async () => {
  useAppStore.setState({ ...initialState, targets: await ipc.listTargets() });
  vi.spyOn(ipc, "convert").mockResolvedValue(undefined);
});
afterEach(() => { vi.restoreAllMocks(); });

describe("queue snapshots", () => {
  it.each([[27, 24], [26, 24], [25, 24], [24, 23], [23, 22], [22, null]])(
    "chooses a compatible target for AE %s", async (major, expected) => {
      const [input] = await ipc.inspectPaths([source]);
      const targets = state().targets.map((t) => t.major).filter((n) => n < major!);
      expect(pickTarget(state().targets, [{ ...input, targets }])).toBe(expected);
    },
  );

  it("uses the union in a mixed queue and drops an unavailable choice after removal", async () => {
    await state().addPaths([source, old]);
    expect(state().target).toBe(24);
    await state().setTarget(25);
    expect(state().target).toBe(25);
    state().removeFile(state().files[0].id);
    expect(state().target).toBe(22);
    await state().setTarget(26);
    expect(state().target).toBe(22);
    state().clearFiles();
    expect(state().target).toBeNull();
  });

  it("passes all originals including ineligible and rejected files to the writer", async () => {
    const paths = [source, old, "/demo/Damaged.aep"];
    await state().addPaths(paths);
    await state().convert();
    expect(ipc.convert).toHaveBeenCalledWith(
      [expect.objectContaining({ path: source, target: 24 })], expect.anything(), paths,
    );
  });

  it("deduplicates within and across overlapping inspections", async () => {
    await Promise.all([state().addPaths([source, source]), state().addPaths([source])]);
    expect(state().files.map((f) => f.path)).toEqual([source]);
  });

  it("protects new originals even while their folder is being inspected", async () => {
    await state().addPaths([source]);
    state().updateSettings({ onExists: "overwrite" });
    const path = "/demo/Intro_v05_AE2024.aep";
    const [existing] = await ipc.inspectPaths([old]);
    const incoming = deferred<FileInfo[]>();
    vi.spyOn(ipc, "inspectPaths").mockReturnValueOnce(incoming.promise);
    const add = state().addPaths(["/demo"]);
    await state().convert();
    expect(ipc.convert).not.toHaveBeenCalled();
    incoming.resolve([{ ...existing, path }]);
    await add;
    await state().convert();
    expect(ipc.convert).toHaveBeenCalledWith(expect.anything(), expect.anything(), [source, path]);
  });

  it("clearing invalidates old inspections without unlocking a newer inspection", async () => {
    const incoming = await ipc.inspectPaths([old]);
    const stale = deferred<FileInfo[]>();
    const current = deferred<FileInfo[]>();
    vi.spyOn(ipc, "inspectPaths").mockReturnValueOnce(stale.promise);
    const first = state().addPaths([old]);
    state().clearFiles();
    await state().addPaths([source]);
    vi.mocked(ipc.inspectPaths).mockReturnValueOnce(current.promise);
    const second = state().addPaths(["/folder"]);
    stale.resolve(incoming);
    await first;
    expect(state().files.map((f) => f.path)).toEqual([source]);
    await state().convert();
    expect(ipc.convert).not.toHaveBeenCalled();
    current.resolve([]);
    await second;
    await state().convert();
    expect(ipc.convert).toHaveBeenCalledTimes(1);
  });

  it("ignores a file dialog result that arrives after the batch started", async () => {
    await state().addPaths([source]);
    const late = deferred<string[]>();
    vi.spyOn(ipc, "pickFiles").mockReturnValue(late.promise);
    const browse = state().browse();
    await state().convert();
    late.resolve([old]);
    await browse;
    expect(state().files.map((f) => f.path)).toEqual([source]);
  });

  it("does not start while even one report is pending or failed, and allows retry", async () => {
    const slow = deferred<Preflight>();
    const check = vi.spyOn(ipc, "preflight").mockReturnValueOnce(slow.promise);
    const add = state().addPaths([source, "/demo/Glow_pack.ffx"]);
    await vi.waitFor(() => expect(check).toHaveBeenCalledTimes(2));
    await state().convert();
    expect(ipc.convert).not.toHaveBeenCalled();
    const [a, b] = state().files;
    expect(state().reports[a.id].status).toBe("pending");
    expect(state().reports[b.id].status).toBe("ready");
    slow.resolve(ok(24));
    await add;
    check.mockRejectedValueOnce(new Error("IPC failed"));
    await state().setTarget(23);
    await state().convert();
    expect(state().reports[a.id].status).toBe("failed");
    expect(ipc.convert).not.toHaveBeenCalled();
    await state().setTarget(23);
    await state().convert();
    expect(ipc.convert).toHaveBeenCalledTimes(1);
  });

  it("rejects a stale answer even if the same target was reselected", async () => {
    await state().addPaths([source]);
    const slow = deferred<Preflight>();
    vi.spyOn(ipc, "preflight").mockReturnValueOnce(slow.promise);
    const first = state().setTarget(23);
    await state().setTarget(22);
    await state().setTarget(23);
    slow.resolve({ ...ok(23), blocked: true });
    await first;
    expect(state().reports[state().files[0].id]).toMatchObject({ target: 23, blocked: false });
  });

  it("caps IPC across generations and skips obsolete work before starting it", async () => {
    const slow = deferred<Preflight>();
    const check = vi.spyOn(ipc, "preflight").mockImplementation(async (_, target) =>
      target === 24 ? slow.promise : ok(target));
    const add = state().addPaths(Array.from({ length: 80 }, (_, i) => "/"+i+source));
    await vi.waitFor(() => expect(check).toHaveBeenCalled());
    const newer = state().setTarget(23);
    const inFlight = check.mock.calls.length;
    slow.resolve(ok(24));
    await Promise.all([add, newer]);
    expect(inFlight).toBe(4);
    expect(check.mock.calls.filter(([, t]) => t === 24)).toHaveLength(4);
    expect(Object.values(state().reports).filter((r) => r.target === 23)).toHaveLength(80);
  });

  it("keeps checking updates but cannot install or restart mid-write", async () => {
    await state().addPaths([source]);
    await state().convert();
    const install = vi.spyOn(ipc, "installUpdate").mockResolvedValue(undefined);
    const restart = vi.spyOn(ipc, "restartApp").mockResolvedValue(undefined);
    await state().checkUpdate(true);
    expect(state().update.status).toBe("available");
    await state().installUpdate();
    await state().restartApp();
    expect(install).not.toHaveBeenCalled();
    expect(restart).not.toHaveBeenCalled();
  });

  it.each(["downloading", "installing", "installed"] as const)("blocks conversion while update is %s", async (status) => {
    await state().addPaths([source]);
    useAppStore.setState({ update: { ...state().update, status } });
    await state().convert();
    expect(ipc.convert).not.toHaveBeenCalled();
  });

  it("never persists an empty folder mode", async () => {
    state().updateSettings({ location: "folder", folder: null });
    expect(state().settings.location).toBe("next-to-source");
  });
});

describe("update lifecycle", () => {
  it.each(["installed", "failed"])("ignores delayed download events once %s", async (status) => {
    useAppStore.setState({ update: { ...state().update, status: "available", version: "2.1.0" } });
    const install = vi.spyOn(ipc, "installUpdate").mockImplementation(async () => {
      if (status === "failed") throw new Error("failed");
    });
    await state().installUpdate();
    const [notify] = install.mock.calls[0];
    notify({ event: "finished" });
    expect(state().update.status).toBe(status);
  });

  it("clears an obsolete offer after a later check returns no update", async () => {
    useAppStore.setState({ update: { ...state().update, status: "available", version: "2.1.0" } });
    vi.spyOn(ipc, "checkUpdate").mockResolvedValue(null);
    await state().checkUpdate(true);
    expect(state().update.status).toBe("none");
    expect(state().updateCheckResult).toBe("up-to-date");
  });
});
