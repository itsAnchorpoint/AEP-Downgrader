// The core in WebAssembly (crates/aep-wasm): identify a file from its first 64 KiB, in this page.
// The file is read by the browser and never sent anywhere.

export interface Inspection {
  kind: "project" | "preset" | "xml" | "sidecar" | "unknown";
  problem: string | null;
  version: { major: number; minor: number; patch: number; build: number; platform: string; release: boolean; name: string | null } | null;
  format: { major: number; minor: number } | null;
  release: string | null;
  targets: { major: number; name: string | null; status: "verified" | "experimental" }[];
}

interface Exports {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  inspect(ptr: number, len: number): void;
  preflight(ptr: number, len: number, target: number): void;
  result_ptr(): number;
  result_len(): number;
}

const PREFIX = 64 * 1024;
let core: Promise<Exports> | null = null;

export class CoreUnavailable extends Error {}

function load(): Promise<Exports> {
  core ??= (async () => {
    const response = await fetch("/wasm/aep.wasm", { cache: "no-cache" });
    if (!response.ok) throw new Error(`core: ${response.status}`);
    const { instance } = await WebAssembly.instantiate(await response.arrayBuffer(), {});
    return instance.exports as unknown as Exports;
  })().catch((cause) => {
    // Share an in-flight load, but let the next file retry a failed fetch or instantiation.
    core = null;
    throw new CoreUnavailable("Browser check unavailable", { cause });
  });
  return core;
}

export interface Report {
  target: number;
  blocked: boolean;
  experimental: boolean;
  changeCount: number;
  notes: { severity: "info" | "warn" | "change" | "block"; code: string; params: { count?: number; names?: string[]; year?: string } }[];
}

// File read errors are handled by the caller. A broken or stale module is a browser error instead.
function query(wasm: Exports, bytes: ArrayBuffer): Inspection;
function query(wasm: Exports, bytes: ArrayBuffer, target: number): Report;
function query(wasm: Exports, bytes: ArrayBuffer, target?: number): Inspection | Report {
  try {
    const ptr = wasm.alloc(bytes.byteLength);
    new Uint8Array(wasm.memory.buffer, ptr, bytes.byteLength).set(new Uint8Array(bytes));
    if (target === undefined) wasm.inspect(ptr, bytes.byteLength);
    else wasm.preflight(ptr, bytes.byteLength, target);
    const out = new Uint8Array(wasm.memory.buffer, wasm.result_ptr(), wasm.result_len());
    const result = JSON.parse(new TextDecoder().decode(out));
    if (target === undefined ? !Array.isArray(result.targets) : !Number.isInteger(result.changeCount)) {
      throw new Error("Incompatible core");
    }
    return result;
  } catch (cause) {
    core = null;
    throw new CoreUnavailable("Browser check unavailable", { cause });
  }
}

export async function inspectFile(file: File): Promise<Inspection> {
  const [wasm, bytes] = await Promise.all([load(), file.slice(0, PREFIX).arrayBuffer()]);
  return query(wasm, bytes);
}

// Share the bytes across target changes. A failed read can be retried.
const whole = new WeakMap<File, Promise<ArrayBuffer>>();

export async function reportFile(file: File, target: number, isCurrent: () => boolean): Promise<Report | null> {
  if (!whole.has(file)) {
    whole.set(file, file.arrayBuffer().catch((error) => {
      whole.delete(file);
      throw error;
    }));
  }
  const [wasm, bytes] = await Promise.all([load(), whole.get(file)!]);
  if (!isCurrent()) return null;
  return query(wasm, bytes, target);
}
