import { describe, expect, it } from "vitest";
import { createMockIpc } from "./ipc-mock";
import type { ProgressEvent } from "./ipc-types";

describe("mock ipc", () => {
  it("inspects files and flags problems from the name", async () => {
    const ipc = createMockIpc(0);
    const [project, sidecar, other] = await ipc.inspectPaths(["/a/Intro.aep", "/a/._Intro.aep", "/a/notes.txt"]);
    expect(project.kind).toBe("project");
    expect(project.version?.name).toMatch(/^20\d\d$/);
    expect(project.problem).toBeUndefined();
    expect(sidecar).toMatchObject({ kind: "sidecar", problem: "sidecar" });
    expect(other.problem).toBe("not-ae-file");
  });

  it("gives the same answer for the same path", async () => {
    const ipc = createMockIpc(0);
    expect(await ipc.inspectPaths(["/a/Intro.aep"])).toEqual(await ipc.inspectPaths(["/a/Intro.aep"]));
  });

  it("lists targets newest first with experimental ones last", async () => {
    const targets = await createMockIpc(0).listTargets();
    expect(targets.map((t) => t.major)).toEqual([26, 25, 24, 23, 22]);
    expect(targets.at(-1)?.status).toBe("experimental");
  });

  it("blocks a target that is not older than the file", async () => {
    const ipc = createMockIpc(0);
    const [file] = await ipc.inspectPaths(["/a/Intro.aep"]);
    const report = await ipc.preflight(file.path, file.version!.major);
    expect(report.blocked).toBe(true);
    expect(report.notes[0].code).toBe("target-not-older");
  });

  it("emits queued, running and done events with an output path", async () => {
    const ipc = createMockIpc(0);
    const events: ProgressEvent[] = [];
    await ipc.onProgress((e) => events.push(e));
    await ipc.convert([{ id: "1", path: "/a/Intro.aep", target: 22 }], {
      location: "next-to-source",
      pattern: "{name}_AE{year}",
      onExists: "rename",
    }, ["/a/Intro.aep"]);
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(events.map((e) => e.state)).toEqual(["queued", "running", "done"]);
    expect(events[2].outputPath).toBe("/a/Intro_AE2022.aep");
  });

  it("stops starting files once cancelled", async () => {
    const ipc = createMockIpc(1);
    const events: ProgressEvent[] = [];
    await ipc.onProgress((e) => events.push(e));
    const jobs = ["/a/One.aep", "/a/Two.aep", "/a/Three.aep"].map((path, i) => ({ id: String(i), path, target: 22 }));
    await ipc.convert(jobs, { location: "next-to-source", pattern: "{name}_AE{year}", onExists: "rename" }, jobs.map((j) => j.path));
    await ipc.cancelConversion();
    await new Promise((r) => setTimeout(r, 20));
    const last = (id: string) => events.filter((e) => e.id === id).at(-1)?.state;
    expect(last("0")).toBe("done");
    expect([last("1"), last("2")]).toEqual(["cancelled", "cancelled"]);
  });

  it("fails files whose name asks for it", async () => {
    const ipc = createMockIpc(0);
    const events: ProgressEvent[] = [];
    await ipc.onProgress((e) => events.push(e));
    await ipc.convert([{ id: "1", path: "/a/fail.aep", target: 22 }], {
      location: { folder: "/out" },
      pattern: "",
      onExists: "skip",
    }, ["/a/fail.aep"]);
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(events.at(-1)).toMatchObject({ state: "failed", errorCode: "write-failed" });
  });
});

it("shows only applicable losses for the 2027 → 2024 demo", async () => {
  const report = await createMockIpc().preflight("/demo/Intro_v05.aep", 24);
  expect(report).toMatchObject({
    experimental: false, changeCount: 2,
    notes: [
      { code: "3d-material-removed", severity: "warn", params: { count: 36 } },
      { code: "newer-data-removed", severity: "change", params: { count: 2065 } },
    ],
  });
});

it("does not simulate removal of AE 26 data for a 25 → 24 conversion", async () => {
  const ipc = createMockIpc();
  const report = await ipc.preflight("/a/Outro.aep", 24);
  expect(report.changeCount).toBe(0);
  expect((await ipc.preflight("/demo/Intro_v05.aep", 26)).changeCount).toBeGreaterThan(0);
});
