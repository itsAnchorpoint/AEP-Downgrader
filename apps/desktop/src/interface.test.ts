import { createElement, act, type ComponentType } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import i18n from "./i18n";
import { initialState, useAppStore } from "./store";
import { ipc } from "./lib/ipc";
import { Queue } from "./components/Queue";
import { Done } from "./components/Done";
import { Settings } from "./components/Settings";
import App from "./App";
import report from "../../../tests/fixtures/TEST24-x.23.json";
import type { Preflight } from "./lib/ipc-types";

const state = useAppStore.getState;
let host: HTMLDivElement;
let root: Root;
const render = (component: ComponentType) => act(() => root.render(createElement(component)));
beforeEach(async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("scrollTo", vi.fn());
  vi.stubGlobal("matchMedia", () => ({ matches: false, addEventListener() {}, removeEventListener() {} }));
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await i18n.changeLanguage("en");
  useAppStore.setState({ ...initialState, targets: await ipc.listTargets(), init: async () => {} });
});
afterEach(() => {
  act(() => root.unmount());
  host.remove();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it("renders the Rust fixture in Russian and counts the loss again on completion", async () => {
  await i18n.changeLanguage("ru");
  vi.spyOn(ipc, "preflight").mockResolvedValue(report as Preflight);
  vi.spyOn(ipc, "convert").mockResolvedValue(undefined);
  await state().addPaths(["/a/Lower.aep"]);
  await state().setTarget(23);
  const { id } = state().files[0];
  state().toggleExpanded(id);
  await render(Queue);
  expect(host.textContent).toContain("Изменений: 1");
  expect(host.textContent).toContain("Shadow Color");
  expect(host.textContent).not.toContain("слоёв");
  expect(host.textContent).not.toContain("Потерь не выявлено");
  await act(async () => {
    await state().convert();
    state().handleProgress({ id, state: "done", outputPath: "/out/result.aep" });
  });
  await render(Done);
  expect(host.textContent).toContain(i18n.t("done.changes", { count: 1 }));
  expect(host.querySelector('[title="/out/result.aep"]')).not.toBeNull();
});

it("skips disabled targets with the arrow keys", async () => {
  await state().addPaths(["/a/Lower.aep"]);
  await render(Queue);
  const radio = (n: number) => host.querySelector<HTMLButtonElement>('[data-major="'+n+'"]')!;
  expect(radio(24).disabled).toBe(true);
  await act(async () => {
    radio(23).dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true }));
  });
  expect(document.activeElement).toBe(radio(22));
  expect(state().target).toBe(22);
});

it("does not send main shortcuts through the What's New modal", async () => {
  const convert = vi.spyOn(ipc, "convert").mockResolvedValue(undefined);
  const pick = vi.spyOn(ipc, "pickFiles").mockResolvedValue([]);
  await state().addPaths(["/demo/Intro_v05.aep"]);
  state().setWhatsNewOpen(true);
  await render(App);
  await act(async () => {
    for (const key of ["o", "Enter"]) window.dispatchEvent(new KeyboardEvent("keydown", { key, ctrlKey: true }));
  });
  expect(pick).not.toHaveBeenCalled();
  expect(convert).not.toHaveBeenCalled();
});

it("only selects a folder when the dialog returns one", async () => {
  vi.spyOn(ipc, "pickFolder").mockResolvedValue(null);
  await render(Settings);
  const custom = [...host.querySelectorAll("button")].find((b) => b.textContent === "Custom folder")!;
  await act(async () => custom.click());
  expect(ipc.pickFolder).toHaveBeenCalledTimes(1);
  expect(state().settings.location).toBe("next-to-source");
});

it.each(["rename", "overwrite", "skip"] as const)("describes same-name behavior for %s", async (onExists) => {
  state().updateSettings({ pattern: "{name}", onExists });
  await render(Settings);
  expect(host.textContent).toContain(i18n.t("settings.patternSame."+onExists));
});

it("keeps the restart action visible and disables rechecks after installation", async () => {
  useAppStore.setState({ update: { ...state().update, status: "installed" }, view: "settings" });
  await render(App);
  const buttons = [...host.querySelectorAll("button")];
  expect(buttons.some((b) => b.textContent === "Restart")).toBe(true);
  expect(buttons.some((b) => b.title === "Dismiss update notice")).toBe(false);
  expect(buttons.find((b) => b.textContent === "Check now")?.disabled).toBe(true);
  await act(async () => state().dismissUpdateBanner());
  expect(state().update.bannerDismissed).toBe(false);
});

it("keeps following the end when the log rotates at 500 entries", async () => {
  const log = Array.from({ length: 500 }, (_, id) => ({
    id: id + 1, level: "info" as const, params: {}, key: "updateUpToDate", time: 0,
  }));
  useAppStore.setState({ log, logOpen: true });
  await render(App);
  const box = host.querySelector<HTMLElement>('[role="region"][tabindex="0"]')!;
  Object.defineProperty(box, "scrollHeight", { value: 30000 });
  await act(async () => useAppStore.setState({ log: [...log.slice(1), { ...log[0], id: 501 }] }));
  expect(box.scrollTop).toBe(30000);
});

it("does not jump back to an old Details entry once the reader scrolls to the end", async () => {
  const item = { id: 501, level: "info" as const, params: {}, key: "updateUpToDate", time: 0, ref: "file" };
  useAppStore.setState({ log: [item] });
  state().showLogFor("file");
  await render(App);
  const box = host.querySelector<HTMLElement>('[role="region"][tabindex="0"]')!;
  Object.defineProperty(box, "scrollHeight", { value: 1000, configurable: true });
  box.scrollTop = 1000;
  box.dispatchEvent(new Event("scroll"));
  Object.defineProperty(box, "scrollHeight", { value: 1040 });
  await act(async () => useAppStore.setState({ log: [item, { ...item, id: 502 }] }));
  expect(box.scrollTop).toBe(1040);
});
