import { create } from "zustand";
import i18n from "./i18n";
import { appendEntry, entryFor, type LogEntry, type LogLevel, type LogParams } from "./lib/activity-log";
import { formatBytes, versionNumber } from "./lib/format";
import { ipc } from "./lib/ipc";
import { compareVersions, hasChangesSince } from "./lib/changelog";
import type { AppInfo, FileInfo, InstallKind, OutputOptions, Preflight, ProgressEvent, TargetInfo } from "./lib/ipc-types";
import { releaseUrl } from "./lib/links";
import {
  defaultSettings,
  loadMemory,
  loadSettings,
  saveMemory,
  saveSettings,
  setSettingsFile,
  type Settings,
} from "./lib/settings";
import changelog from "./content/whatsnew.en.md?raw";

export type Phase = "queue" | "converting" | "done";
export type UpdateStatus = "none" | "available" | "downloading" | "installing" | "installed" | "failed";

export interface UpdateState {
  status: UpdateStatus;
  version: string;
  /** Release notes (Markdown) from the update feed. */
  notes: string | null;
  date: string | null;
  installKind: InstallKind;
  /** Download progress 0..1, or null while the size is unknown. */
  progress: number | null;
  bannerDismissed: boolean;
}

/** "update": notes of the available update. "history": the bundled notes (content/whatsnew.*.md). */
export type WhatsNewView = "update" | "history";

const DAY_MS = 24 * 60 * 60 * 1000;

export type Check =
  | { status: "pending"; target: number }
  | { status: "failed"; target: number }
  | (Preflight & { status: "ready" | "blocked" });

interface AppState {
  settings: Settings;
  view: "main" | "settings";
  phase: Phase;
  files: FileInfo[];
  inspections: number;
  targets: TargetInfo[];
  target: number | null;
  targetChosen: boolean;
  reports: Record<string, Check>;
  expandedId: string | null;
  jobIds: string[];
  progress: Record<string, ProgressEvent>;
  dragging: boolean;
  supportDismissed: boolean;
  whatsNewOpen: boolean;
  /** Stop was pressed; the batch is finishing the files that are converting. */
  cancelling: boolean;
  whatsNewView: WhatsNewView;
  /** In the history view, show only versions newer than this (after an update); null shows all. */
  whatsNewSince: string | null;
  appInfo: AppInfo | null;
  update: UpdateState;
  /** A check started from Settings is running. */
  updateChecking: boolean;
  /** Result of the last check started from Settings, for the line under the button. */
  updateCheckResult: "up-to-date" | "found" | "failed" | null;
  /** What the app did in this session, oldest first, capped at LOG_CAP. Never leaves memory except via the copied report. */
  log: LogEntry[];
  logOpen: boolean;
  /** The entry the log panel should scroll to and highlight, set by a row's "Details" button. */
  logFocusId: number | null;
  /** Bumped on every "Details" click so the panel scrolls again to the same entry. */
  logFocusTick: number;
  /** Put full paths into the copied report. Never saved: off on every launch. */
  includePaths: boolean;

  init(): Promise<void>;
  addPaths(paths: string[]): Promise<void>;
  browse(): Promise<void>;
  removeFile(id: string): void;
  clearFiles(): void;
  setTarget(target: number): Promise<void>;
  toggleExpanded(id: string): void;
  convert(): Promise<void>;
  /** Stop after the files converting now. */
  cancelConvert(): Promise<void>;
  handleProgress(event: ProgressEvent): void;
  reset(): void;
  /** After a run: back to the queue with the same files, to convert them to another version. */
  backToQueue(): void;
  setDragging(dragging: boolean): void;
  updateSettings(patch: Partial<Settings>): void;
  chooseFolder(): Promise<void>;
  setView(view: "main" | "settings"): void;
  dismissSupport(): void;
  setWhatsNewOpen(open: boolean, view?: WhatsNewView): void;
  /** `manual`: started by the user from Settings, so the result is shown there. */
  checkUpdate(manual?: boolean): Promise<void>;
  installUpdate(): Promise<void>;
  restartApp(): Promise<void>;
  dismissUpdateBanner(): void;
  setLogOpen(open: boolean): void;
  showLogFor(ref: string): void;
  setIncludePaths(include: boolean): void;
}

const initialState = {
  settings: defaultSettings(),
  view: "main" as const,
  phase: "queue" as Phase,
  files: [] as FileInfo[],
  inspections: 0,
  targets: [] as TargetInfo[],
  target: null as number | null,
  targetChosen: false,
  reports: {} as Record<string, Check>,
  expandedId: null as string | null,
  jobIds: [] as string[],
  progress: {} as Record<string, ProgressEvent>,
  dragging: false,
  supportDismissed: false,
  whatsNewOpen: false,
  cancelling: false,
  whatsNewView: "history" as WhatsNewView,
  whatsNewSince: null as string | null,
  appInfo: null as AppInfo | null,
  update: {
    status: "none",
    version: "",
    notes: null,
    date: null,
    installKind: "installer",
    progress: null,
    bannerDismissed: false,
  } as UpdateState,
  updateChecking: false,
  updateCheckResult: null as "up-to-date" | "found" | "failed" | null,
  log: [] as LogEntry[],
  logOpen: false,
  logFocusId: null as number | null,
  logFocusTick: 0,
  includePaths: false,
};

let initialized = false;
let nextLogId = 1;
const TERMINAL = new Set<ProgressEvent["state"]>(["done", "failed", "skipped", "cancelled"]);

export function isConvertible(file: FileInfo, reports: Record<string, Check>): boolean {
  return !file.problem && reports[file.id]?.status === "ready";
}

export function updateBusy({ update }: AppState): boolean {
  return ["downloading", "installing", "installed"].includes(update.status);
}

/** One gate for the button, keyboard shortcut and store action. Blocked rows are excluded jobs. */
export function canConvert(state: AppState): boolean {
  const { phase, view, whatsNewOpen, files, inspections, reports, target } = state;
  if (phase !== "queue" || view !== "main" || whatsNewOpen || target === null || inspections || updateBusy(state)) {
    return false;
  }
  return files.some((f) => isConvertible(f, reports)) && files.every((f) => {
    const check = reports[f.id];
    return f.problem || (check?.target === target && (check.status === "ready" || check.status === "blocked"));
  });
}

export function availableTargets(targets: TargetInfo[], files: FileInfo[]): TargetInfo[] {
  return targets.filter((t) => files.some((f) => !f.problem && f.targets.includes(t.major)));
}

/** The core returns targets newest first. */
export function pickTarget(targets: TargetInfo[], files: FileInfo[]): number | null {
  const available = availableTargets(targets, files);
  return (available.find((t) => t.status === "verified") ?? available[0])?.major ?? null;
}

function normalizeSettings(settings: Settings): Settings {
  return settings.location === "folder" && !settings.folder ? { ...settings, location: "next-to-source" } : settings;
}

const errorText = (error: unknown) => (error instanceof Error ? error.message : String(error)).slice(0, 300);
const NOTHING_TO_DO = ["not-a-downgrade", "target-not-older"];
const nothingToDo = (report: Preflight) => report.notes.some((n) => NOTHING_TO_DO.includes(n.code));
/** Problems that are the file's own damage rather than "not what this app converts". */
const BROKEN: FileInfo["problem"][] = ["truncated", "damaged", "too-new", "unreadable"];

/** `name=value` technical text for the log: what was detected in a file. */
function fileDetail(file: FileInfo): string {
  const parts: string[] = [`kind=${file.kind}`];
  if (file.version) {
    const v = file.version;
    parts.push(`ae=${versionNumber(v)}${v.release ? "" : "-beta"}`, `build=${v.build}`, `platform=${v.platform}`);
  }
  if (file.format) parts.push(`format=${file.format.major}.${file.format.minor}`);
  if (file.problem) parts.push(`problem=${file.problem}`);
  parts.push(`size=${formatBytes(file.size)}`);
  return parts.join(" ");
}

/** `notes=shadow-color-removed:2,plugins-kept:1`: every note code with its count. */
function notesDetail(report: Preflight): string {
  const list = report.notes.map((n) => `${n.code}:${typeof n.params.count === "number" ? n.params.count : 1}`);
  return `target=${report.target} notes=${list.join(",") || "none"}`;
}

export function outputOptions(settings: Settings): OutputOptions {
  return {
    location:
      settings.location === "folder" && settings.folder ? { folder: settings.folder } : "next-to-source",
    pattern: settings.pattern,
    onExists: settings.onExists,
  };
}

export const useAppStore = create<AppState>((set, get) => {
  let queueGeneration = 0;
  let activeChecks = 0;
  const waiting: (() => void)[] = [];

  // The limit spans overlapping additions and target changes, including obsolete in-flight IPC.
  async function checkFile(file: FileInfo, request: Check) {
    if (activeChecks < 4) activeChecks++;
    else await new Promise<void>((resume) => waiting.push(resume));
    const { target } = request;
    // Each pending object identifies one generation, even for A → B → A or remove/re-add.
    const current = () => get().reports[file.id] === request;
    try {
      if (!current()) return;
      const params = { file: file.path, year: yearOf(target) };
      let report: Preflight;
      try {
        report = await ipc.preflight(file.path, target);
        if (report.target !== target) throw new Error("Unexpected preflight target");
      } catch (error) {
        if (!current()) return;
        set((s) => ({ reports: { ...s.reports, [file.id]: { target, status: "failed" } } }));
        record("error", "reportFailed", params, errorText(error), file.id);
        return;
      }
      if (!current()) return;
      const check: Check = { ...report, status: report.blocked ? "blocked" : "ready" };
      set((s) => ({ reports: { ...s.reports, [file.id]: check } }));
      if (nothingToDo(report)) record("info", "reportNothingToDo", params, notesDetail(report), file.id);
      else if (report.blocked) record("warning", "reportBlocked", params, notesDetail(report), file.id);
      else if (report.notes.length === 0) record("info", "reportClean", params, notesDetail(report), file.id);
      else {
        const level = report.notes.some((n) => n.severity === "warn") ? "warning" : "info";
        record(level, "reportNotes", { ...params, count: report.notes.length }, notesDetail(report), file.id);
      }
    } finally {
      const next = waiting.shift();
      if (next) next();
      else activeChecks--;
    }
  }

  /** Publish the queue and pending checks together. Keep unaffected reports on additions/removals. */
  async function syncQueue(files: FileInfo[], selected?: number) {
    const before = get();
    const choice = selected ?? (before.targetChosen ? before.target : null);
    const targetChosen = choice !== null && files.some((f) => !f.problem && f.targets.includes(choice));
    const target = targetChosen ? choice : pickTarget(before.targets, files);
    const reports: Record<string, Check> = {};
    const pending: FileInfo[] = [];
    if (target !== null) {
      for (const file of files) {
        if (file.problem) continue;
        const previous = before.reports[file.id];
        if (previous?.target === target && !(selected !== undefined && previous.status === "failed")) {
          reports[file.id] = previous;
        } else {
          reports[file.id] = { target, status: "pending" };
          pending.push(file);
        }
      }
    }
    const expandedId = files.some((f) => f.id === before.expandedId) ? before.expandedId : null;
    set({ files, target, targetChosen, reports, expandedId });
    if (target !== null && (selected !== undefined || target !== before.target)) {
      const source = selected === undefined ? "auto" : "user";
      record("info", "targetChosen", { year: yearOf(target) }, `target=${target} source=${source}`);
    }
    await Promise.all(pending.map((file) => checkFile(file, reports[file.id])));
  }

  /** Adds one entry to the activity log. `coalesce` replaces a directly preceding entry of the same key. */
  function record(
    level: LogLevel,
    key: string,
    params: LogParams = {},
    detail?: string,
    ref?: string,
    coalesce = false,
  ) {
    const entry: LogEntry = { id: nextLogId++, time: Date.now(), level, key, params, detail, ref };
    set((s) => {
      const base = coalesce && s.log.at(-1)?.key === key ? s.log.slice(0, -1) : s.log;
      return { log: appendEntry(base, entry) };
    });
  }
  const yearOf = (target: number | null) => get().targets.find((x) => x.major === target)?.name ?? String(target);

  return {
    ...initialState,

    async init() {
      if (initialized) return; // React StrictMode runs effects twice in dev
      initialized = true;
      const appInfo = await ipc.appInfo();
      setSettingsFile(appInfo.settingsFile);
      const saved = await loadSettings();
      const settings = normalizeSettings({ ...defaultSettings(), ...saved });
      await i18n.changeLanguage(settings.language);
      set({ settings, appInfo });
      await ipc.onProgress((event) => get().handleProgress(event));
      set({ targets: await ipc.listTargets() });
      if (get().files.length) void syncQueue(get().files);

      // First launch after an update: show what changed since the version that ran before.
      const memory = await loadMemory();
      const before = memory.lastSeenVersion;
      if (before && compareVersions(appInfo.version, before) > 0 && hasChangesSince(changelog, before)) {
        set({ whatsNewOpen: true, whatsNewView: "history", whatsNewSince: before });
      }
      if (before !== appInfo.version) await saveMemory({ ...memory, lastSeenVersion: appInfo.version });

      // At most one automatic check a day: at launch, and again if the app stays open.
      const due = () => get().settings.autoUpdates && get().update.status === "none";
      if (due() && Date.now() - (memory.lastUpdateCheck ?? 0) >= DAY_MS) await get().checkUpdate();
      setInterval(() => {
        if (due()) void get().checkUpdate();
      }, DAY_MS);
    },

    async addPaths(paths) {
      if (get().phase !== "queue" || paths.length === 0) return;
      const generation = queueGeneration;
      // A folder still being expanded could contain the destination of an already-ready job.
      set((s) => ({ inspections: s.inspections + 1 }));
      try {
        let inspected: FileInfo[];
        try {
          inspected = await ipc.inspectPaths(paths);
        } catch (error) {
          if (generation === queueGeneration) record("error", "inspectFailed", { count: paths.length }, errorText(error));
          return;
        }
        if (generation !== queueGeneration || get().phase !== "queue") return;
        const known = new Set(get().files.map((f) => f.path));
        const fresh = inspected.filter((file) => {
          if (known.has(file.path)) return false;
          known.add(file.path);
          return true;
        });
        if (fresh.length === 0) return;
        for (const f of fresh) {
          if (f.problem) {
            const level = BROKEN.includes(f.problem) ? "error" : "warning";
            record(level, "fileRejected", { file: f.path, problem: f.problem }, fileDetail(f), f.id);
          } else {
            record("info", "fileAdded", { file: f.path }, fileDetail(f), f.id);
          }
        }
        set({ view: "main" });
        return syncQueue([...get().files, ...fresh]);
      } finally {
        if (generation === queueGeneration) set((s) => ({ inspections: s.inspections - 1 }));
      }
    },

    async browse() {
      const generation = queueGeneration;
      const paths = await ipc.pickFiles();
      if (generation === queueGeneration) await get().addPaths(paths);
    },

    removeFile(id) {
      if (get().phase !== "queue") return;
      void syncQueue(get().files.filter((f) => f.id !== id));
    },

    clearFiles() {
      if (get().phase !== "queue") return;
      queueGeneration++;
      set({ files: [], inspections: 0, target: null, targetChosen: false, reports: {}, expandedId: null });
    },

    async setTarget(target) {
      const { phase, files, targets } = get();
      if (phase !== "queue" || !availableTargets(targets, files).some((t) => t.major === target)) return;
      await syncQueue(files, target);
    },

    toggleExpanded(id) {
      set((s) => ({ expandedId: s.expandedId === id ? null : id }));
    },

    async convert() {
      const { files, reports, target, settings } = get();
      const ready = files.filter((f) => isConvertible(f, reports));
      if (target === null || !canConvert(get())) return;
      queueGeneration++;
      for (const f of files.filter((x) => !ready.includes(x))) {
        const report = reports[f.id];
        if (!f.problem && report?.status === "blocked" && nothingToDo(report)) record("info", "jobNothingToDo", { file: f.path }, undefined, f.id);
        else {
          const why = f.problem ? `problem=${f.problem}` : report?.status === "blocked" ? notesDetail(report) : "no report";
          record("warning", "jobNotConverted", { file: f.path }, why, f.id);
        }
      }
      record(
        "info",
        "convertStarted",
        { count: ready.length, year: yearOf(target) },
        `target=${target} pattern=${settings.pattern} on-exists=${settings.onExists} location=${
          settings.location === "folder" && settings.folder ? "folder" : "next-to-source"
        }`,
      );
      const ids = ready.map((f) => f.id);
      set({
        phase: "converting",
        jobIds: ids,
        expandedId: null,
        progress: Object.fromEntries(ids.map((id) => [id, { id, state: "queued" as const }])),
      });
      try {
        await ipc.convert(
          ready.map((f) => ({ id: f.id, path: f.path, target })),
          outputOptions(settings),
          files.map((file) => file.path),
        );
      } catch (error) {
        // The backend refused the whole batch: show every file as failed.
        record("error", "convertRefused", {}, errorText(error));
        ids.forEach((id) => get().handleProgress({ id, state: "failed", errorCode: "unknown" }));
      }
    },

    handleProgress(event) {
      const { jobIds } = get();
      if (!jobIds.includes(event.id)) return;
      const before = get().progress[event.id]?.state;
      const progress = { ...get().progress, [event.id]: event };
      const finished = jobIds.every((id) => TERMINAL.has(progress[id]?.state));
      const file = get().files.find((f) => f.id === event.id);
      if (file && TERMINAL.has(event.state) && before !== event.state) {
        if (event.state === "done") {
          record("info", "jobDone", { file: file.path, output: event.outputPath ?? "" }, undefined, file.id);
        } else if (event.state === "failed") {
          const code = event.errorCode ?? "unknown";
          record("error", "jobFailed", { file: file.path, error: code }, `code=${code}`, file.id);
        } else if (event.state === "cancelled") {
          record("info", "jobCancelled", { file: file.path }, undefined, file.id);
        } else {
          record("warning", "jobSkipped", { file: file.path }, undefined, file.id);
        }
      }
      if (finished && get().phase !== "done") {
        const states = jobIds.map((id) => progress[id]?.state);
        const count = (state: string) => states.filter((x) => x === state).length;
        record("info", "batchFinished", {
          done: count("done"),
          failed: count("failed"),
          skipped: count("skipped") + count("cancelled"),
        });
      }
      set({ progress, phase: finished ? "done" : "converting", ...(finished ? { cancelling: false } : {}) });
    },

    reset() {
      if (get().phase === "converting") return;
      queueGeneration++;
      const { phase, files, target, reports, expandedId, jobIds, progress } = initialState;
      // Only the batch starts over. The activity log, settings and update state belong to the session.
      set({ phase, files, inspections: 0, target, targetChosen: false, reports, expandedId, jobIds, progress, view: "main", dragging: false });
    },

    async cancelConvert() {
      if (get().phase !== "converting" || get().cancelling) return;
      set({ cancelling: true });
      record("info", "batchCancelled", {});
      await ipc.cancelConversion();
    },

    backToQueue() {
      if (get().phase !== "done") return;
      const { jobIds, progress, expandedId } = initialState;
      set({ phase: "queue", jobIds, progress, expandedId, view: "main" });
    },

    setDragging: (dragging) => set({ dragging }),

    updateSettings(patch) {
      const before = get().settings;
      const settings = normalizeSettings({ ...before, ...patch });
      set({ settings });
      if (patch.folder !== undefined && patch.folder !== before.folder && patch.folder) {
        record("info", "settingFolder", { folder: patch.folder });
      } else if (settings.location !== before.location) {
        record("info", "settingLocation", { mode: settings.location });
      }
      if (patch.pattern !== undefined && patch.pattern !== before.pattern) {
        // Typing changes it on every key: keep one entry.
        record("info", "settingPattern", { pattern: patch.pattern }, undefined, undefined, true);
      }
      if (patch.onExists && patch.onExists !== before.onExists) {
        record("info", "settingOnExists", { mode: patch.onExists });
      }
      if (patch.language) void i18n.changeLanguage(patch.language);
      void saveSettings(settings);
    },

    async chooseFolder() {
      const folder = await ipc.pickFolder();
      if (folder) get().updateSettings({ folder, location: "folder" });
    },

    setView: (view) => set({ view }),
    dismissSupport: () => set({ supportDismissed: true }),
    setWhatsNewOpen(open, view) {
      if (!open) return set({ whatsNewOpen: false });
      const hasUpdate = get().update.status !== "none";
      set({ whatsNewOpen: true, whatsNewView: view ?? (hasUpdate ? "update" : "history"), whatsNewSince: null });
    },

    async checkUpdate(manual = false) {
      const busy = updateBusy(get());
      if (busy || get().updateChecking) return;
      set({ updateChecking: true, ...(manual ? { updateCheckResult: null } : {}) });
      try {
        const found = await ipc.checkUpdate();
        void loadMemory().then((memory) => saveMemory({ ...memory, lastUpdateCheck: Date.now() }));
        if (found) {
          set({
            update: {
              status: "available",
              version: found.version,
              notes: found.notes,
              date: found.date,
              installKind: found.installKind,
              progress: null,
              bannerDismissed: false,
            },
          });
          record("info", "updateAvailable", { version: found.version }, `install=${found.installKind}`);
        } else {
          set({ update: initialState.update });
          record("info", "updateUpToDate");
        }
        if (manual) set({ updateCheckResult: found ? "found" : "up-to-date" });
      } catch (error) {
        record("warning", "updateCheckFailed", {}, errorText(error));
        if (manual) set({ updateCheckResult: "failed" });
      } finally {
        set({ updateChecking: false });
      }
    },

    async installUpdate() {
      if (get().phase === "converting" || get().updateChecking) return;
      const { status, version, installKind } = get().update;
      // Installs the app cannot update itself, and failed installs, get the release page.
      if (installKind === "manual" || status === "failed") {
        await ipc.openUrl(releaseUrl(version));
        return;
      }
      if (status !== "available") return;
      set((s) => ({ update: { ...s.update, status: "downloading", progress: null, bannerDismissed: false } }));
      let total: number | null = null;
      let listening = true;
      try {
        await ipc.installUpdate((event) => {
          // Channel callbacks can arrive after this attempt has already settled.
          if (!listening) return;
          if (event.event === "started") total = event.data.total;
          else if (event.event === "progress" && total) {
            const progress = Math.min(1, event.data.received / total);
            set((s) => ({ update: { ...s.update, progress } }));
          } else if (event.event === "finished") {
            set((s) => ({ update: { ...s.update, status: "installing", progress: 1 } }));
          }
        });
        set((s) => ({ update: { ...s.update, status: "installed", bannerDismissed: false } }));
        record("info", "updateInstalled", { version });
      } catch (error) {
        set((s) => ({ update: { ...s.update, status: "failed", bannerDismissed: false } }));
        record("error", "updateInstallFailed", { version }, errorText(error));
      } finally {
        listening = false;
      }
    },

    async restartApp() {
      if (get().phase !== "converting" && get().update.status === "installed") await ipc.restartApp();
    },

    dismissUpdateBanner() {
      if (!updateBusy(get())) set((s) => ({ update: { ...s.update, bannerDismissed: true } }));
    },

    setLogOpen: (open) => set({ logOpen: open, ...(open ? {} : { logFocusId: null }) }),
    showLogFor(ref) {
      set((s) => ({ logOpen: true, logFocusId: entryFor(s.log, ref)?.id ?? null, logFocusTick: s.logFocusTick + 1 }));
    },
    setIncludePaths: (includePaths) => set({ includePaths }),
  };
});

export { initialState };
