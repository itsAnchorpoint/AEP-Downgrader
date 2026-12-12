import type { Ipc } from "./ipc";
import { version } from "../../package.json";
import type {
  AppInfo,
  FileInfo,
  FileKind,
  Job,
  Note,
  OutputOptions,
  Platform,
  Preflight,
  ProgressEvent,
  Problem,
  SystemInfo,
  TargetInfo,
  UpdateInfo,
} from "./ipc-types";
import { outputName } from "./pattern";

const DEMO_PATHS = [
  "/demo/Intro_v05.aep",
  "/demo/Lower_thirds.aep",
  "/demo/Glow_pack.ffx",
  "/demo/._Intro_v05.aep",
];
const MAJORS = [22, 23, 24, 25, 25, 26, 26, 27];
const PLATFORMS: Platform[] = ["windows", "mac-arm", "mac-intel"];
// The newest minor version of each After Effects release, so screenshots show versions that exist.
const LAST_MINOR: Record<number, number> = { 22: 6, 23: 6, 24: 6, 25: 6, 26: 2, 27: 0 };
const TARGETS: TargetInfo[] = [26, 25, 24, 23, 22].map((major) => ({
  major,
  name: String(2000 + major),
  status: major === 24 ? "verified" : "experimental", // as in aep_core::compat
}));

function hash(text: string): number {
  let h = 2166136261;
  for (const ch of text) h = Math.imul(h ^ ch.codePointAt(0)!, 16777619);
  return h >>> 0;
}

const baseName = (path: string) => path.split(/[\\/]/).pop() ?? path;

function kindOf(name: string): FileKind {
  if (name.startsWith("._")) return "sidecar";
  switch (name.split(".").pop()?.toLowerCase()) {
    case "aep":
      return "project";
    case "aet":
      return "template";
    case "ffx":
      return "preset";
    case "aepx":
      return "xml";
    default:
      return "unknown";
  }
}

function problemOf(name: string, kind: FileKind): Problem | undefined {
  const lower = name.toLowerCase();
  if (lower.includes("damaged")) return "damaged";
  if (lower.includes("truncated")) return "truncated";
  if (lower.includes("toonew")) return "too-new";
  if (kind === "sidecar") return "sidecar";
  if (kind === "xml") return "xml-project";
  if (kind === "unknown") return "not-ae-file";
  return undefined;
}

function describe(path: string): FileInfo {
  const name = baseName(path);
  const h = hash(name);
  const kind = kindOf(name);
  const problem = problemOf(name, kind);
  const info: FileInfo = { targets: [], id: String(hash(path)), path, name, size: 40_000 + (h % 60_000_000), kind };
  if (problem) return { ...info, problem };
  const major = MAJORS[h % MAJORS.length];
  return {
    ...info,
    release: String(2000 + major),
    targets: TARGETS.filter((t) => t.major < major).map((t) => t.major),
    version: kind === "preset" ? undefined : {
      major,
      minor: (h >>> 8) % ((LAST_MINOR[major] ?? 6) + 1),
      patch: 0,
      build: major === 27 ? 78 : 40 + ((h >>> 16) % 160), // 27.0 build 78 is the real After Effects 2027 release
      platform: PLATFORMS[(h >>> 4) % PLATFORMS.length],
      release: true,
      name: String(2000 + major),
    },
    format: { major: major + 71, minor: 0 },
  };
}

function preflightFor(path: string, target: number): Preflight {
  const info = describe(path);
  const year = String(2000 + target);
  const note = (severity: Note["severity"], code: string, params: Note["params"] = {}): Note => ({
    severity,
    code,
    params,
  });
  const experimental = TARGETS.find((t) => t.major === target)?.status === "experimental";
  const base = { target, experimental, changeCount: 0 };
  if (!info.release) return { ...base, blocked: true, notes: [note("block", "file-unreadable")] };
  if (!info.targets.includes(target)) {
    return { ...base, blocked: true, notes: [note("block", "target-not-older", { year, from: info.release })] };
  }

  const notes: Note[] = [];
  const major = Number(info.release) - 2000;
  if (major >= 26 && target < major) {
    if (info.kind !== "preset") notes.push(note("warn", "3d-material-removed", { count: 36 }));
    notes.push(note("change", "newer-data-removed", { count: info.kind === "preset" ? 4 : 2065 }));
  }
  if (major >= 24 && target <= 23 && info.kind !== "preset") {
    notes.push(note("warn", "shadow-color-removed", { count: 2 }));
  }
  return { target, experimental, blocked: false, changeCount: notes.length, notes };
}

function outputPath(job: Job, options: OutputOptions): string {
  const dir =
    options.location === "next-to-source"
      ? job.path.slice(0, Math.max(job.path.lastIndexOf("/"), 0))
      : options.location.folder;
  return `${dir}/${outputName(options.pattern, baseName(job.path), 2000 + job.target)}`;
}

const MOCK_UPDATE: UpdateInfo = {
  version: "2.1.0",
  // The same shape as the real feed: English, the language marker, then Russian (see release-notes.mjs --app).
  notes:
    "### Added\n\n- Presets (`.ffx`) can be converted.\n\n### Fixed\n\n- Copies keep the color settings of sources.\n\n<!-- lang:ru -->\n\n" +
    "### Добавлено\n\n- Пресеты (`.ffx`) можно конвертировать.\n\n### Исправлено\n\n- Копии сохраняют цветовые настройки исходников.\n",
  date: "2026-12-01",
  installKind: "installer",
};

/** `stepMs` is how long one file "converts". Tests pass 0 or fake timers. */
export function createMockIpc(stepMs = 700): Ipc {
  const listeners = new Set<(event: ProgressEvent) => void>();
  const emit = (event: ProgressEvent) => listeners.forEach((l) => l(event));
  const wait = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

  let cancelled = false;
  async function run(jobs: Job[], options: OutputOptions) {
    cancelled = false;
    for (const job of jobs) {
      if (cancelled) {
        emit({ id: job.id, state: "cancelled" });
        continue;
      }
      emit({ id: job.id, state: "running" });
      await wait(stepMs);
      if (job.path.toLowerCase().includes("fail")) {
        emit({ id: job.id, state: "failed", errorCode: "write-failed" });
      } else {
        emit({ id: job.id, state: "done", outputPath: outputPath(job, options) });
      }
    }
  }

  return {
    inspectPaths: async (paths) => paths.map(describe),
    listTargets: async () => TARGETS,
    preflight: async (path, target) => preflightFor(path, target),
    async convert(jobs, options) {
      jobs.forEach((job) => emit({ id: job.id, state: "queued" }));
      void run(jobs, options);
    },
    cancelConversion: async () => {
      cancelled = true;
    },
    revealInFolder: async () => {},
    async onProgress(handler) {
      listeners.add(handler);
      return () => listeners.delete(handler);
    },
    pickFiles: async () => DEMO_PATHS,
    pickFolder: async () => "/demo/Converted",
    async onFileDrop(handlers) {
      // Browsers hide real paths, so dropped files become demo paths by name.
      const over = (e: DragEvent) => {
        e.preventDefault();
        handlers.hover(true);
      };
      const leave = () => handlers.hover(false);
      const drop = (e: DragEvent) => {
        e.preventDefault();
        handlers.hover(false);
        const names = Array.from(e.dataTransfer?.files ?? [], (f) => `/dropped/${f.name}`);
        if (names.length) handlers.drop(names);
      };
      window.addEventListener("dragover", over);
      window.addEventListener("dragleave", leave);
      window.addEventListener("drop", drop);
      return () => {
        window.removeEventListener("dragover", over);
        window.removeEventListener("dragleave", leave);
        window.removeEventListener("drop", drop);
      };
    },
    openUrl: async (url) => {
      window.open(url, "_blank", "noopener,noreferrer");
    },
    systemInfo: async (): Promise<SystemInfo> => {
      const ua = typeof navigator === "undefined" ? "" : navigator.userAgent;
      const os = /Windows/.test(ua) ? "windows" : /Mac/.test(ua) ? "macos" : /Linux/.test(ua) ? "linux" : "unknown";
      return { os, arch: /arm64|aarch64/i.test(ua) ? "aarch64" : /x86_64|x64|Win64|amd64/i.test(ua) ? "x86_64" : "unknown" };
    },
    appInfo: async (): Promise<AppInfo> => ({ version, installKind: "installer", settingsFile: "settings.json" }),
    // Only dev builds pretend that an update exists.
    checkUpdate: async () => {
      await wait(300);
      return import.meta.env.DEV ? MOCK_UPDATE : null;
    },
    async installUpdate(onEvent) {
      const total = 6_000_000;
      onEvent({ event: "started", data: { total } });
      for (let received = 0; received < total; received += 600_000) {
        await wait(stepMs / 5);
        onEvent({ event: "progress", data: { received } });
      }
      onEvent({ event: "finished" });
      await wait(stepMs);
    },
    restartApp: async () => window.location.reload(),
  };
}
