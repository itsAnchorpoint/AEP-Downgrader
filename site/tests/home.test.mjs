// Run after the Astro build: exercise the shipped markup, script, translations and Rust/WASM together.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { setImmediate } from "node:timers/promises";
import { JSDOM } from "jsdom";

const wasm = readFileSync("dist/wasm/aep.wasm");
const fixture = (year) => new File([readFileSync(`../tests/fixtures/TEST${year}-x.aep`)], `Project${year}.aep`);

test("the shipped WASM returns the same report as desktop Rust and React", async () => {
  const expected = JSON.parse(readFileSync("../tests/fixtures/TEST24-x.23.json", "utf8"));
  const { instance } = await WebAssembly.instantiate(wasm, {});
  const api = instance.exports;
  const bytes = await fixture(24).arrayBuffer();
  const ptr = api.alloc(bytes.byteLength);
  new Uint8Array(api.memory.buffer, ptr, bytes.byteLength).set(new Uint8Array(bytes));
  api.preflight(ptr, bytes.byteLength, expected.target);
  const result = new Uint8Array(api.memory.buffer, api.result_ptr(), api.result_len());
  assert.deepEqual(JSON.parse(new TextDecoder().decode(result)), expected);
});

function page(t, { lang = "en", platform = "Linux", unavailable = false } = {}) {
  const html = readFileSync(lang === "ru" ? "dist/ru/index.html" : "dist/index.html", "utf8");
  const { window } = new JSDOM(html, { url: "https://example.test/", runScripts: "outside-only" });
  t.after(() => window.close());
  const $ = (selector) => window.document.querySelector(selector);
  Object.defineProperty(window.navigator, "platform", { value: platform });
  window.matchMedia = () => ({ matches: true });
  window.ResizeObserver = class { observe() {} };
  window.Element.prototype.getAnimations = () => [];
  window.Element.prototype.animate = () => ({ finished: Promise.resolve() });
  window.TextDecoder = TextDecoder;
  const requests = [];
  window.fetch = async (url) => {
    requests.push(url);
    return unavailable && requests.length === 1 ? new Response("", { status: 503 }) : new Response(wasm);
  };
  window.eval(readFileSync("dist" + $('script[type="module"][src]').getAttribute("src"), "utf8"));
  const drop = (file) => {
    const event = new window.Event("drop");
    event.dataTransfer = { files: [file] };
    $("[data-appwin]").dispatchEvent(event);
  };
  const wait = (selector) => t.waitFor(() => assert.ok($(selector)), { interval: 10, timeout: 2000 });
  return { $, drop, wait, requests, window };
}

for (const [platform, os, alternate, initial] of [
  ["Linux", "linux", ".deb", ".AppImage"],
  ["Win32", "windows", "-portable.exe", "-setup.exe"],
]) {
  test(`${os} keeps the chosen package before and after a file check`, async (t) => {
    const { $, drop, wait } = page(t, { platform });
    const row = `[data-os-row="${os}"]`;
    const choose = (suffix) => $(`${row} [data-href$="${suffix}"]`).click();
    const check = (suffix) => {
      const expected = $(`${row} [data-href-out]`).href;
      assert.ok(expected.endsWith(suffix));
      assert.equal($("[data-os-label]").closest("a").href, expected);
      assert.equal($("a[data-aw-convert]").href, expected);
    };
    choose(alternate);
    drop(fixture(24));
    await wait("[data-aw-report] .aw-badge.exp");
    check(alternate);
    choose(initial);
    check(initial);
    choose(alternate);
    check(alternate);
  });
}

test("a failed WASM load is retryable and says nothing about the health of the file", async (t) => {
  const { $, drop, requests, wait } = page(t, { unavailable: true });
  const file = fixture(24);
  drop(file);
  await t.waitFor(() => assert.ok($("[data-aw-live]").textContent.length > 0));
  assert.match($("[data-aw-live]").textContent, /browser.+unavailable/i);
  assert.doesNotMatch($("[data-aw-row]").textContent, /can’t convert|can’t be read/i);
  drop(file);
  await wait("[data-aw-report] .aw-badge");
  assert.deepEqual(requests, ["/wasm/aep.wasm", "/wasm/aep.wasm"]);
  assert.match($("[data-aw-report]").textContent, /Shadow Color/);
});

test("a valid but incompatible module cannot mark a project unreadable or poison a retry", async (t) => {
  const { $, drop, wait, window } = page(t, { lang: "ru" });
  const fetch = window.fetch;
  window.fetch = async () => new Response(Uint8Array.of(0, 97, 115, 109, 1, 0, 0, 0)); // Empty WASM
  drop(fixture(24));
  await t.waitFor(() => assert.match($("[data-aw-live]").textContent, /./));
  assert.match($("[data-aw-live]").textContent, /Проверка в браузере недоступна/);
  window.fetch = fetch;
  drop(fixture(24));
  await wait("[data-aw-report] .aw-badge.exp");
});

test("an AppleDouble sidecar is ignored and has no selectable targets", async (t) => {
  const { $, drop, window } = page(t);
  drop(new File([Uint8Array.of(0, 5, 22, 7)], "._Mac.aep"));
  await t.waitFor(() => assert.match($("[data-aw-live]").textContent, /./));
  assert.equal($("[data-aw-summary]").textContent, "Ignored");
  assert.equal(window.document.querySelectorAll('[data-aw-tile][tabindex="0"]').length, 0);
});

test("a 2027 preset uses the release name from the core and selects 2024", async (t) => {
  const { $, drop, wait } = page(t);
  // RIFX / FaFX with one head chunk declaring format 98.6.
  const bytes = Buffer.from("524946580000001846614658686561640000000c000000030000006200000006", "hex");
  drop(new File([bytes], "Animation.ffx"));
  await wait('[data-aw-tile="24"].on');
  assert.match($("[data-aw-row]").textContent, /After Effects 2027/);
});

test("a Mac keeps its DMG link when someone picks a package for Linux", async (t) => {
  const { $, drop, wait } = page(t, { platform: "MacIntel" });
  drop(fixture(26));
  await wait("[data-aw-report] .aw-badge.ok");
  $('[data-href$=".deb"]').click();
  assert.match($("[data-os-label]").closest("a").href, /\.dmg$/);
  assert.match($("a[data-aw-convert]").href, /\.dmg$/);
  assert.equal($("[data-aw-summary]").textContent, "No loss detected");
});

test("only the latest requested target is analyzed after the file read resolves", async (t) => {
  const { $, drop, wait, window } = page(t);
  const file = fixture(26);
  const gate = Promise.withResolvers();
  file.arrayBuffer = () => gate.promise;
  const targets = [];
  window.WebAssembly = {
    async instantiate(...args) {
      const { instance: { exports } } = await WebAssembly.instantiate(...args);
      const preflight = (ptr, len, target) => {
        targets.push(target);
        exports.preflight(ptr, len, target);
      };
      return { instance: { exports: { ...exports, preflight } } };
    },
  };
  drop(file);
  await wait('[data-aw-tile="24"].on');
  for (const target of [23, 22, 23]) $(`[data-aw-tile="${target}"]`).click();
  gate.resolve(await fixture(26).arrayBuffer());
  await wait("[data-aw-report] .aw-badge.exp");
  assert.deepEqual(targets, [23]);
  assert.match($("[data-aw-report]").textContent, /2023/);
});

for (const action of ["another file", "replay"]) {
  test(`late inspection cannot replace ${action}`, async (t) => {
    const { $, drop, wait } = page(t);
    const slow = fixture(26);
    const gate = Promise.withResolvers();
    slow.slice = () => ({ arrayBuffer: () => gate.promise });
    drop(slow);
    drop(fixture(24));
    await wait("[data-aw-report] .aw-badge.exp");
    if (action === "replay") $("[data-aw-replay]").click();
    gate.resolve(await slow.arrayBuffer());
    await setImmediate();
    assert.equal($("[data-appwin]").dataset.mode, action === "replay" ? "demo" : "own");
    assert.equal($("[data-aw-row] b").textContent, action === "replay" ? "Intro_v05.aep" : "Project24.aep");
  });
}

test("a pending report cannot replace another file while it is being inspected", async (t) => {
  const { $, drop, wait } = page(t);
  const old = fixture(24);
  const report = Promise.withResolvers();
  old.arrayBuffer = () => report.promise;
  drop(old);
  await wait('[data-aw-tile="23"].on');
  const current = fixture(26);
  const inspect = Promise.withResolvers();
  current.slice = () => ({ arrayBuffer: () => inspect.promise });
  drop(current);
  report.resolve(await fixture(24).arrayBuffer());
  await setImmediate();
  assert.doesNotMatch($("[data-aw-report]").textContent, /Shadow Color/);
  inspect.resolve(await current.arrayBuffer());
  await wait('[data-aw-tile="24"].on');
  assert.match($("[data-aw-report]").textContent, /2024/);
});

for (const lang of ["en", "ru"]) {
  test(`${lang} shows one warning for two Shadow Color properties and excludes technical changes`, async (t) => {
    const { $, drop, wait, window } = page(t, { lang });
    assert.doesNotMatch($("[data-aw-report]").textContent, /Shadow Color/);
    assert.match($("[data-aw-report] li.warn").textContent, /36/);
    assert.match($("[data-aw-report] li.change").textContent, /2065/);
    drop(fixture(24));
    await wait("[data-aw-report] .aw-badge.exp");
    assert.match($("[data-aw-summary]").textContent, /1$/);
    assert.match($("[data-aw-report] li.warn").textContent, /Shadow Color/);
    assert.doesNotMatch($("[data-aw-report] li.warn").textContent, /layers|слоёв/);
    const start = $('[data-aw-tile="23"]');
    assert.equal($('[data-aw-tile="24"]').getAttribute("aria-disabled"), "true");
    start.dispatchEvent(new window.KeyboardEvent("keydown", { key: "ArrowLeft", bubbles: true }));
    await t.waitFor(() => assert.ok($("[data-aw-report]").textContent.includes("2022")));
    assert.equal($('[data-aw-tile="22"]').tabIndex, 0);
    assert.match($("[data-aw-summary]").textContent, /2$/);
    assert.ok($("[data-aw-report] li.info"));
  });
}

test("Russian compatibility rows explain limitations and experimental targets make no promise", (t) => {
  const { $, window } = page(t, { lang: "ru" });
  $(".picker [data-year='2023']").click();
  assert.doesNotMatch($("[data-opens]").textContent, /откроет/i);
  assert.equal(window.document.querySelectorAll(".compat .basis").length, 5);
  assert.match($(".compat").textContent, /панел/);
});
