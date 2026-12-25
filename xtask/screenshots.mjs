// The README's and the site's screenshots, taken from the running demo.
//
// Drives the Chrome installed on this machine over its DevTools protocol — no
// npm package, no browser download — against `cargo xtask demo` at a fixed clock and
// seed, so every image is the real page as an operator or a driver sees it.
// `just screenshots` starts the demo, runs this, and stops it.
//
//   node xtask/screenshots.mjs <links-file> [out-dir]     # default site/static/img
//   node xtask/screenshots.mjs <links-file> --a11y        # `just a11y`: checks, no images
//   … --a11y --axe=<axe.min.js> --ui-shots=<dir>             # `just ui-check`: and axe, and the stack's screenshots
//
// The links file is the one `cargo xtask demo --links` writes (heute, token, receipt,
// refused, inbox, and invoice once billd serves one). Fails if any page scrolls
// sideways at 320 or 390 px, if an image is 200 kB or more, or if a page shows
// the operator token or a receipt token (SR-079).
//
// `--a11y` (spec 011) checks every page a person reads — Heute, the receipt
// billed, refused and after "Selbst prüfen", the invoice page when there is
// one — in light and dark, at 320 and 1280 px, through Chrome's own
// accessibility tree and computed styles, since there is no npm and so no axe:
// `lang`; one h1; heading levels that never skip; a name on every link, button
// and input; alt text on every image; the banner and main landmarks; a visible
// focus indicator on every Tab stop; text contrast ≥ 4.5:1 (≥ 3:1 at ≥ 24 px,
// or ≥ 18.66 px bold) composited over the backgrounds behind it; targets of at
// least 24×24 CSS px (WCAG 2.2 2.5.8 — a link inside a sentence is exempt);
// and nothing past the right edge at 320 px. Each violation names the page,
// the scheme, the width and the element (SR-135).
//
// `--part=journeys|pages` splits the checks into two runs at once; `--only=<regex>`
// takes the pages whose name matches, for work on one of them.
//
// `--axe=<file>` (`just ui-check`) also runs axe-core (WCAG 2.2 A and AA) in
// every view, and adds each daemon's `/ui/gallery` in light and dark with and
// without "more contrast"; zero violations allowed. The file is axe-core's
// own build, fetched by the recipe at a pinned version and digest and injected
// over DevTools, so no page loads a script it does not serve. `--ui-shots=<dir>`
// writes Heute at 1440×900 in light and dark as PNG, for the stack's platforms
// page.
import { spawn } from "node:child_process";
import { mkdirSync, writeFileSync, readFileSync, readdirSync, rmSync, mkdtempSync, existsSync } from "node:fs";
import { join, extname, normalize } from "node:path";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { fileURLToPath } from "node:url";
import { setTimeout as sleep } from "node:timers/promises";

const argv = process.argv.slice(2);
const A11Y = argv.includes("--a11y");
const flag = (name) => argv.find((a) => a.startsWith(`--${name}=`))?.slice(name.length + 3);
const AXE = flag("axe") ? readFileSync(flag("axe"), "utf8") : null;
const UI_SHOTS = flag("ui-shots");
const [linksFile, dir = "site/static/img"] = argv.filter((a) => !a.startsWith("--"));
if (!linksFile) { console.error("usage: node xtask/screenshots.mjs <links-file> [out-dir | --a11y]"); process.exit(64); }
const links = Object.fromEntries(readFileSync(linksFile, "utf8").trim().split("\n").map((l) => l.split(/=(.*)/s).slice(0, 2)));
for (const need of ["heute", "token", "receipt", "refused"]) {
  if (!links[need]) { console.error(`the links file names no ${need}`); process.exit(1); }
}
const secrets = [links.token, ...[links.receipt, links.refused].map((u) => u.split("/r/")[1]),
  ...(links.invoice ? [links.invoice.split("/").pop()] : [])];

const chrome = process.env.CHROME ?? [
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  "/usr/bin/google-chrome", "/usr/bin/google-chrome-stable", "/usr/bin/chromium", "/usr/bin/chromium-browser",
].find(existsSync);
if (!chrome) { console.error("no Chrome found — set CHROME, or see `just doctor`"); process.exit(69); }

const BUDGET = 200 * 1024;
const DESKTOP = { width: 1280, height: 800, deviceScaleFactor: 2, mobile: false };
const PHONE = { width: 390, height: 844, deviceScaleFactor: 2, mobile: true };

// ── Chrome over DevTools ────────────────────────────────────────────────────
const port = 9333 + (process.pid % 500);
const profile = mkdtempSync(join(tmpdir(), "emob-shots-"));
const proc = spawn(chrome, ["--headless=new", "--disable-gpu", "--hide-scrollbars", "--no-first-run",
  "--no-default-browser-check", "--force-color-profile=srgb", "--font-render-hinting=none",
  // GitHub's Ubuntu runners restrict the unprivileged user namespaces Chrome's
  // sandbox needs; the pages are our own, served on loopback, so CI runs
  // without it. A developer's machine keeps the sandbox.
  // …and their /dev/shm is small, which crashes a renderer under load.
  ...(process.env.CI ? ["--no-sandbox", "--disable-dev-shm-usage"] : []),
  `--remote-debugging-port=${port}`, `--user-data-dir=${profile}`, "about:blank"], { stdio: ["ignore", "ignore", "pipe"] });
// Chrome's own complaint is the only clue when it does not come up; keep the tail.
let chromeErr = "";
proc.stderr.on("data", (chunk) => { chromeErr = (chromeErr + chunk).slice(-4000); });
let target;
// A cold start on a shared CI runner can take well over ten seconds.
for (let i = 0; i < 150 && !target; i++) {
  try { target = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()).find((t) => t.type === "page"); } catch { await sleep(200); }
}
if (!target) {
  proc.kill();
  console.error(`Chrome did not start within 30 s (${chrome})`);
  if (chromeErr) console.error(chromeErr);
  process.exit(69);
}
const ws = new WebSocket(target.webSocketDebuggerUrl);
await new Promise((resolve) => (ws.onopen = resolve));
let next = 0;
const pending = new Map(), waiting = new Map();
ws.onmessage = (m) => {
  const msg = JSON.parse(m.data);
  if (msg.id && pending.has(msg.id)) { pending.get(msg.id)(msg); pending.delete(msg.id); }
  else if (msg.method && waiting.has(msg.method)) { waiting.get(msg.method)(msg.params); waiting.delete(msg.method); }
};
const send = (method, params = {}) => new Promise((resolve, reject) => {
  const id = ++next;
  pending.set(id, (msg) => (msg.error ? reject(new Error(`${method}: ${msg.error.message}`)) : resolve(msg.result)));
  ws.send(JSON.stringify({ id, method, params }));
});
const event = (method) => new Promise((resolve) => waiting.set(method, resolve));
const js = async (expression) => (await send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true })).result.value;
const done = () => { ws.close(); proc.kill(); try { rmSync(profile, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 }); } catch {} };

await send("Page.enable");
await send("Page.bringToFront");
await send("Network.enable");
await send("DOM.enable");
await send("Accessibility.enable");
await send("Emulation.setFocusEmulationEnabled", { enabled: true });
await send("Emulation.setTimezoneOverride", { timezoneId: "Europe/Berlin" });
await send("Emulation.setLocaleOverride", { locale: "de-DE" });
// 061-every-answer-hardened SC-002: a script the policy blocks, or HTML written
// past Trusted Types, is a finding on the page that did it.
await send("Page.addScriptToEvaluateOnNewDocument", { source: `window.__violations = [];
  document.addEventListener("securitypolicyviolation", (e) =>
    window.__violations.push(e.effectiveDirective + " blocked " + (e.blockedURI || "inline") +
      (e.sample ? " (" + e.sample.slice(0, 60) + ")" : "")));` });

const problems = [];
const basic = { Authorization: `Basic ${Buffer.from(`demo:${links.token}`).toString("base64")}` };

async function within(promise, label, milliseconds = 20000) {
  let timer;
  try {
    return await Promise.race([promise, new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error(`Timed out waiting for ${label}`)), milliseconds);
    })]);
  } finally { clearTimeout(timer); }
}

const onDesk = (url) => new URL(url).origin === new URL(links.heute).origin;
// Polls the page until `expression` holds: the desk draws in the browser, so
// no document load says that it is done.
async function until(expression, label) {
  for (let i = 0; i < 100; i++) {
    if (await js(expression)) return;
    await sleep(100);
  }
  throw new Error(`Timed out waiting for ${label}`);
}

async function open(url, metrics, scheme = "light", headers = {}, contrast = "no-preference") {
  await send("Network.setExtraHTTPHeaders", { headers });
  await send("Emulation.setDeviceMetricsOverride", metrics);
  await send("Emulation.setEmulatedMedia", { features: [
    { name: "prefers-color-scheme", value: scheme }, { name: "prefers-reduced-motion", value: "reduce" },
    { name: "prefers-contrast", value: contrast }] });
  const loaded = event("Page.loadEventFired");
  const navigation = await within(send("Page.navigate", { url }), "browser navigation");
  if (navigation.errorText) throw new Error(`Navigation failed: ${navigation.errorText}`);
  if (navigation.loaderId) await within(loaded, "document load");
  await within(js("document.fonts.ready.then(() => true)"), "document fonts");
  if (onDesk(url)) await until(`!!document.querySelector("#workspace") && (location.pathname === "/gallery" || !document.querySelector(".skeleton"))`, "the desk's view");
  await sleep(300);
  // The site is served here from 127.0.0.1, so its absolute links to its real
  // origin are cross-origin only in this check.
  for (const v of (await js("window.__violations ?? []")) ?? []) if (!v.includes("https://hupe1980.github.io/emob/")) problems.push(`${new URL(url).pathname.split("/").slice(0, 2).join("/") || "/"}: CSP ${v}`);
}

// What scrollWidth cannot see: content a stylesheet clips (`overflow-x: clip`
// or `hidden` on html/body hides it from the scroll check while it is still cut
// off on the phone). So every element is measured — any box whose right edge
// passes the viewport is a finding, unless an ancestor is a deliberate
// sideways scroller (`.scroll`, overflow-x auto/scroll) that holds it — and a
// root that clips is a finding of its own.
const OVERFLOWING = `(() => {
  const width = document.documentElement.clientWidth;
  const found = [];
  for (const root of [document.documentElement, document.body]) {
    const clip = getComputedStyle(root).overflowX;
    if (clip === "clip" || clip === "hidden") found.push(root.tagName.toLowerCase() + " clips sideways overflow (overflow-x: " + clip + ")");
  }
  const scroller = (el) => {
    for (let up = el.parentElement; up && up !== document.body; up = up.parentElement) {
      const x = getComputedStyle(up).overflowX;
      if (x === "auto" || x === "scroll") return true;
    }
    return false;
  };
  const name = (el) => el.tagName.toLowerCase() + (el.id ? "#" + el.id : "") + (el.className && typeof el.className === "string" ? "." + el.className.trim().split(/\\s+/).join(".") : "");
  for (const el of document.body.querySelectorAll("*")) {
    const box = el.getBoundingClientRect();
    if (box.width === 0 || box.height === 0) continue;
    if (box.right > width + 0.5 && !scroller(el)) {
      found.push(name(el) + " ends at " + Math.round(box.right) + " px, past the " + width + " px viewport");
      if (found.length >= 5) break;
    }
  }
  return found;
})()`;

// Sideways scroll at phone widths, and no secret on any page (SR-079).
async function inspect(name, url, headers = {}) {
  for (const width of [320, 390]) {
    await open(url, { ...PHONE, width }, "light", headers);
    const overflow = await js("document.documentElement.scrollWidth - document.documentElement.clientWidth");
    if (overflow > 0) problems.push(`${name}: scrolls sideways by ${overflow} px at ${width} px`);
    for (const found of await js(OVERFLOWING)) problems.push(`${name}: ${found} at ${width} px`);
  }
  const text = await js("document.documentElement.innerText");
  for (const secret of secrets) {
    if (secret && text.includes(secret)) problems.push(`${name}: the page shows a token (SR-079)`);
  }
}

async function shot(file, { url, metrics, scheme = "light", headers = {}, then }) {
  await open(url, metrics, scheme, headers);
  if (then) {
    if (typeof then === "function") {
      for (const problem of await then()) problems.push(`${file}: ${problem}`);
    } else {
      await js(then);
    }
    await sleep(600);
  }
  // The largest quality that fits the budget: deterministic for one page.
  for (const quality of [90, 82, 74, 66, 58, 50]) {
    const { data } = await send("Page.captureScreenshot", { format: "webp", quality });
    const bytes = Buffer.from(data, "base64");
    if (bytes.length < BUDGET || quality === 50) {
      if (bytes.length >= BUDGET) problems.push(`${file}: ${bytes.length} bytes, over the 200 kB budget`);
      writeFileSync(join(dir, file), bytes);
      console.log(`  ${join(dir, file)}  ${(bytes.length / 1024).toFixed(0)} kB (q${quality})`);
      return;
    }
  }
}

const heute = `${links.heute}?lang=de`;
const receipt = `${links.receipt}?lang=de`;
const refused = `${links.refused}?lang=de`;
// Spec 012: one station's page, the asset card — CP-3 runs 2.1 and bills.
const station = `${links.heute.replace(/\/$/, "")}/station/CP-3?lang=de`;
// Spec 021: the onboarding form.
const stationNew = `${links.heute.replace(/\/$/, "")}/stations/new?lang=de`;
// Spec 022: changing a station, from its card.
const stationEdit = `${links.heute.replace(/\/$/, "")}/station/CP-3/edit?lang=de`;
// Spec 015: a charge point's public price page — a driver's page, on a phone.
const price = `${new URL(links.receipt).origin}/p/DE*MUS*E00003?lang=de`;
// SC-001: at 320 px without script, the price per kWh is the first heading,
// the largest text on the page and above the fold.
const PRICE_FIRST = `(() => {
  const h1 = document.querySelector("h1");
  if (!h1 || !h1.classList.contains("price")) return ["price: the first heading is not the price"];
  const size = (el) => parseFloat(getComputedStyle(el).fontSize);
  const larger = [...document.querySelectorAll("body *")].filter((el) => el !== h1 && el.childElementCount === 0 && el.textContent.trim() && size(el) > size(h1));
  const found = larger.map((el) => "price: " + el.tagName.toLowerCase() + " is larger than the price");
  if (h1.getBoundingClientRect().bottom > innerHeight) found.push("price: below the fold");
  return found;
})()`;
const SELF_CHECK = `(async () => {
    document.getElementById('self-check-run').click();
    for (let i = 0; i < 50 && !document.querySelector('.check[data-status]'); i++) await new Promise((r) => setTimeout(r, 100));
    return true;
  })()`;


// ── accessibility (spec 011) ────────────────────────────────────────────────
// What runs inside the page: everything a computed style answers. Contrast is
// the text's colour, alpha-composited over every background behind it up to
// the canvas; a background image anywhere on the way is a finding of its own,
// because its contrast cannot be computed.
const PAGE_CHECKS = `(() => {
  const found = [];
  const name = (el) => {
    const text = (el.innerText || el.getAttribute("aria-label") || "").trim().replace(/\\s+/g, " ").slice(0, 40);
    return el.tagName.toLowerCase() + (el.id ? "#" + el.id : "") +
      (typeof el.className === "string" && el.className.trim() ? "." + el.className.trim().split(/\\s+/).join(".") : "") +
      (text ? " \u201c" + text + "\u201d" : "");
  };
  const rgba = (text) => {
    const n = (text.match(/[\\d.]+/g) || []).map(Number);
    return n.length >= 3 ? [n[0], n[1], n[2], n.length > 3 ? n[3] : 1] : [0, 0, 0, 0];
  };
  const over = (top, under) => {
    const a = top[3] + under[3] * (1 - top[3]);
    if (a === 0) return [0, 0, 0, 0];
    return [0, 1, 2].map((i) => (top[i] * top[3] + under[i] * under[3] * (1 - top[3])) / a).concat(a);
  };
  const lum = ([r, g, b]) => [r, g, b].map((v) => { v /= 255; return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; })
    .reduce((sum, v, i) => sum + v * [0.2126, 0.7152, 0.0722][i], 0);
  const canvas = matchMedia("(prefers-color-scheme: dark)").matches ? [0, 0, 0, 1] : [255, 255, 255, 1];
  const backdrop = (el) => {
    const layers = [];
    for (let up = el; up; up = up.parentElement) {
      const style = getComputedStyle(up);
      if (style.backgroundImage !== "none") return null;
      layers.push(rgba(style.backgroundColor));
    }
    return layers.reduceRight((under, top) => over(top, under), canvas);
  };
  const visible = (el) => {
    const style = getComputedStyle(el);
    const box = el.getBoundingClientRect();
    return style.visibility !== "hidden" && style.display !== "none" && box.width > 0 && box.height > 0 && Number(style.opacity) > 0;
  };

  if (!document.documentElement.lang) found.push("lang: the html element names no language");
  const status = performance.getEntriesByType("navigation")[0]?.responseStatus;
  if (status && status !== 200) found.push("load: the page answered " + status);

  // Contrast, once per element that holds text of its own.
  const seen = new Set();
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    const el = node.parentElement;
    if (!el || seen.has(el) || !node.textContent.trim() || !visible(el)) continue;
    seen.add(el);
    const style = getComputedStyle(el);
    const back = backdrop(el);
    if (!back) { found.push("contrast: " + name(el) + " sits on a background image; its contrast cannot be computed"); continue; }
    const fore = over(rgba(style.color), back);
    const [hi, lo] = [lum(fore), lum(back)].sort((a, b) => b - a);
    const ratio = (hi + 0.05) / (lo + 0.05);
    const size = parseFloat(style.fontSize), bold = Number(style.fontWeight) >= 700;
    const large = size >= 24 || (size >= 18.66 && bold);
    const need = large ? 3 : 4.5;
    if (ratio < need) found.push("contrast: " + name(el) + " is " + ratio.toFixed(2) + ":1, needs " + need + ":1 (" + style.color + " on rgb(" + back.slice(0, 3).map(Math.round).join(", ") + "))");
  }

  // Targets: 24×24 CSS px (WCAG 2.2 2.5.8); a link inside a sentence is exempt.
  const interactive = "a[href], button, input:not([type=hidden]), select, textarea, summary, [tabindex]:not([tabindex='-1'])";
  for (const el of document.querySelectorAll(interactive)) {
    if (!visible(el) || el.classList.contains("skip")) continue;
    // A mark on a map is exempt as an "equivalent" (2.5.8): the table beside
    // the map links every station it draws, at full size (spec 022).
    if (el.closest("figure svg")) continue;
    const box = el.getBoundingClientRect();
    if (box.width >= 24 && box.height >= 24) continue;
    const inline = getComputedStyle(el).display === "inline" && el.parentElement &&
      (el.parentElement.innerText ?? "").trim().length > (el.innerText ?? "").trim().length;
    if (!inline) found.push("target size: " + name(el) + " is " + Math.round(box.width) + "×" + Math.round(box.height) + " px, needs 24×24");
  }

  for (const img of document.querySelectorAll("img:not([alt])")) found.push("image: " + name(img) + " has no alt attribute");

  // What each Tab stop looks like unfocused, for the focus check that follows.
  window.__unfocused = new Map();
  for (const el of document.querySelectorAll(interactive)) {
    const style = getComputedStyle(el);
    window.__unfocused.set(el, [style.outlineStyle, style.outlineWidth, style.outlineColor, style.boxShadow].join("|"));
  }
  return found;
})()`;

const FOCUSED = `(() => {
  const el = document.activeElement;
  if (!el || el === document.body) return null;
  const style = getComputedStyle(el);
  const now = [style.outlineStyle, style.outlineWidth, style.outlineColor, style.boxShadow].join("|");
  const shows = (style.outlineStyle !== "none" && parseFloat(style.outlineWidth) > 0) || style.boxShadow !== "none";
  const before = window.__unfocused.get(el);
  const text = (el.innerText || el.getAttribute("aria-label") || "").trim().replace(/\\s+/g, " ").slice(0, 40);
  const label = el.tagName.toLowerCase() + (el.id ? "#" + el.id : "") + (text ? " \u201c" + text + "\u201d" : "");
  return { label, visible: shows && now !== before };
})()`;

// The accessibility tree: names, headings, landmarks, as assistive technology
// reads them — Chrome's own computation, not ours.
async function treeFindings() {
  const found = [];
  const { nodes } = await send("Accessibility.getFullAXTree");
  const live = nodes.filter((node) => !node.ignored);
  const describe = async (node) => {
    try {
      const { object } = await send("DOM.resolveNode", { backendNodeId: node.backendDOMNodeId });
      const { result } = await send("Runtime.callFunctionOn", { objectId: object.objectId, returnByValue: true,
        functionDeclaration: "function () { return this.outerHTML.slice(0, 80); }" });
      return result.value;
    } catch { return `${node.role?.value} node`; }
  };
  const named = ["link", "button", "textbox", "searchbox", "combobox", "checkbox", "radio", "listbox", "slider", "spinbutton", "switch", "tab", "menuitem", "image", "img"];
  for (const node of live) {
    const role = node.role?.value;
    if (named.includes(role) && !(node.name?.value ?? "").trim()) found.push(`name: a ${role} has no accessible name — ${await describe(node)}`);
  }
  // Heading levels in reading order: the tree's own levels, ordered as the
  // document is (the tree's node list is not in document order).
  const levels = [];
  for (const node of live.filter((n) => n.role?.value === "heading")) {
    const { object } = await send("DOM.resolveNode", { backendNodeId: node.backendDOMNodeId });
    const { result } = await send("Runtime.callFunctionOn", { objectId: object.objectId, returnByValue: true,
      functionDeclaration: "function () { return [...document.querySelectorAll('*')].indexOf(this); }" });
    levels.push([result.value, Number(node.properties?.find((p) => p.name === "level")?.value?.value ?? 0)]);
  }
  levels.sort((a, b) => a[0] - b[0]);
  const ones = levels.filter(([, level]) => level === 1).length;
  if (ones !== 1) found.push(`headings: ${ones} h1, needs exactly one`);
  for (let i = 0, last = 0; i < levels.length; last = levels[i][1], i++) {
    if (levels[i][1] > last + 1) { found.push(`headings: h${levels[i][1]} follows h${last || "(none)"} — a level is skipped`); break; }
  }
  for (const landmark of ["banner", "main"]) {
    const count = live.filter((node) => node.role?.value === landmark).length;
    if (count !== 1) found.push(`landmarks: ${count} ${landmark}, needs exactly one`);
  }
  return found;
}

// axe-core in the page, over DevTools: WCAG 2.2 A and AA, every violation by
// its rule and the elements it names.
async function axeFindings() {
  if (!AXE) return [];
  if (!await js("typeof axe === 'object'")) await js(`${AXE};true`);
  const violations = await js(`axe.run(document, { runOnly: { type: "tag",
    values: ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"] }, resultTypes: ["violations"] })
    .then((r) => r.violations.map((v) => "axe " + v.id + ": " + v.help + " — " +
      v.nodes.slice(0, 3).map((n) => n.target.join(" ")).join(", ")))`);
  return violations ?? ["axe did not run"];
}

async function accessible(url, metrics, scheme, headers, then, contrast) {
  await open(url, { ...metrics, deviceScaleFactor: 1 }, scheme, headers, contrast);
  // A step to take first; when it answers with findings, they count too.
  const said = typeof then === "function" ? await then() : then ? await js(then) : null;
  if (then) await sleep(300);
  if (typeof then === "function") {
    // A step may have emulated print, which drops the scheme; its colours fade back in.
    await send("Emulation.setEmulatedMedia", { media: "screen", features: [
      { name: "prefers-color-scheme", value: scheme }, { name: "prefers-reduced-motion", value: "reduce" },
      { name: "prefers-contrast", value: contrast ?? "no-preference" }] });
    await sleep(400);
  }
  const found = [...(Array.isArray(said) ? said : []), ...await js(PAGE_CHECKS), ...await treeFindings(), ...await axeFindings()];
  // The desk's rail, or on a narrow screen the button that opens it.
  if (onDesk(url) && !await js(`!!document.querySelector('nav[aria-label="Workspaces"], nav[aria-label="Arbeitsbereiche"], header button[aria-label="Open workspaces"], header button[aria-label="Bereiche öffnen"]')`))
    found.push("the desk shows no way to its workspaces");
  if (metrics.width <= 320) {
    const overflow = await js("document.documentElement.scrollWidth - document.documentElement.clientWidth");
    if (overflow > 0) found.push(`reflow: scrolls sideways by ${overflow} px`);
    for (const item of await js(OVERFLOWING)) found.push(`reflow: ${item}`);
  }
  const text = await js("document.documentElement.innerText");
  if (secrets.some((secret) => secret && text.includes(secret))) found.push("the page shows a token (SR-079)");
  // Focus: Tab through every stop; each must look different from unfocused.
  const stops = await js(`document.querySelectorAll("a[href], button:not([disabled]), input:not([type=hidden]), select, textarea, summary, [tabindex]:not([tabindex='-1'])").length`);
  const first = new Set();
  for (let i = 0; i < Math.min(stops + 1, 80); i++) {
    for (const type of ["keyDown", "keyUp"]) {
      await send("Input.dispatchKeyEvent", { type, key: "Tab", code: "Tab", windowsVirtualKeyCode: 9 });
    }
    const focused = await js(FOCUSED);
    if (!focused) continue;
    if (first.has(focused.label)) break;
    first.add(focused.label);
    if (!focused.visible) found.push(`focus: ${focused.label} shows no focus indicator on Tab`);
  }
  if (stops > 0 && first.size === 0) found.push("focus: Tab reached no element");
  return found;
}

// Spec 017: the public site's verifier, when `zola build` has written it —
// served from site/public on loopback, the module included. Its step loads
// the worked example and the tampered one and says what each answered.
let verifyPage = null;
if (A11Y && existsSync("site/public/verify/index.html") && existsSync("site/public/verify/emob_verify.wasm")) {
  const types = { ".html": "text/html; charset=utf-8", ".js": "text/javascript", ".wasm": "application/wasm", ".svg": "image/svg+xml", ".png": "image/png", ".webp": "image/webp", ".json": "application/json" };
  const site = createServer((req, res) => {
    let path = normalize(decodeURIComponent(new URL(req.url, "http://x").pathname)).replace(/^(\.\.[/\\])+/, "");
    if (path.endsWith("/")) path += "index.html";
    const file = join("site/public", path);
    if (!existsSync(file)) { res.writeHead(404).end(); return; }
    res.writeHead(200, { "content-type": types[extname(file)] ?? "application/octet-stream" }).end(readFileSync(file));
  });
  await new Promise((done) => site.listen(0, "127.0.0.1", done));
  site.unref();
  verifyPage = `http://127.0.0.1:${site.address().port}/verify/`;
}
const VERIFY_EXAMPLE = `(async () => {
  const wait = async (want) => { for (let i = 0; i < 50 && !document.querySelector("#verdict").className.includes(want); i++) await new Promise((r) => setTimeout(r, 100)); };
  const found = [];
  document.getElementById("example").click(); await wait("tone-good");
  if (!document.querySelector("#verdict").className.includes("tone-good")) found.push("verify: the worked example did not verify: " + document.querySelector("#verdict").textContent);
  document.getElementById("tamper").click(); await wait("tone-bad");
  if (!document.querySelector("#verdict").className.includes("tone-bad")) found.push("verify: the tampered example did not fail");
  if (!/[0-9a-f]{64}/.test(document.querySelector("#module").textContent)) found.push("verify: no module hash shown");
  return found;
})()`;

// Follow the refusal that this demo actually recorded. Never send the desk's
// Authorization header to an origin supplied by the page.
await open(heute, DESKTOP, "light", basic);
const sessionPath = await js(`document.querySelector('main a[href^="/sessions/"]')?.getAttribute("href")`);
if (!/^\/sessions\/\d+$/.test(sessionPath ?? "")) {
  done();
  throw new Error("Heute has no link to the recorded refusal");
}
const at = (path) => new URL(path, heute).href;
const session = at(`${sessionPath}?lang=en`);

// Works the desk as an operator does: by the words on a control, never by its
// markup. Only the disposable a11y estate runs confirmations.
const VISIBLE = `const visible = (el) => el.checkVisibility() && !el.disabled;
  const named = (el) => (el.getAttribute("aria-label") ?? el.textContent).trim();`;
const see = (words) => until(`(() => { ${VISIBLE}
  return document.querySelector("main").innerText.includes(${JSON.stringify(words)}); })()`, `“${words}”`);
async function press(words, within = "main") {
  await until(`(() => { ${VISIBLE}
    const all = [...document.querySelectorAll(${JSON.stringify(within)} + " :is(a[href], button, summary)")].filter(visible);
    const found = all.find((el) => named(el) === ${JSON.stringify(words)}) ?? all.find((el) => named(el).startsWith(${JSON.stringify(words)}));
    found?.click();
    return !!found;
  })()`, `the control “${words}”`);
}
async function fill(fields) {
  await until(`(() => { ${VISIBLE}
    const names = ${JSON.stringify(Object.keys(fields))};
    const form = [...document.querySelectorAll("main form")].find((form) => names.every((name) => form.elements[name]) && visible(form));
    if (!form) return false;
    for (const [name, value] of Object.entries(${JSON.stringify(fields)})) {
      const field = form.elements[name];
      Object.getOwnPropertyDescriptor(Object.getPrototypeOf(field), "value").set.call(field, value);
      field.dispatchEvent(new Event("input", { bubbles: true }));
      if (field.value !== value) return false;
    }
    return form.checkValidity();
  })()`, `a form with ${Object.keys(fields).join(", ")}`);
}
const shows = (words) => js(`document.querySelector("main").innerText.includes(${JSON.stringify(words)})`);
async function key(name, code) {
  for (const type of ["keyDown", "keyUp"]) {
    const event = { type, key: name, code: name, windowsVirtualKeyCode: code };
    if (name === "Enter" && type === "keyDown") event.text = "\r";
    await send("Input.dispatchKeyEvent", event);
  }
}
// The portal's pages are server HTML: a form or a link loads the next one.
async function portalStep(selector) {
  const loaded = event("Page.loadEventFired");
  const went = await js(`(() => {
    const control = document.querySelector(${JSON.stringify(selector)});
    if (!control?.getClientRects().length) return false;
    setTimeout(() => control.click(), 0);
    return true;
  })()`);
  if (!went) throw new Error(`Missing visible control: ${selector}`);
  await within(loaded, `the portal after ${selector}`);
}

// From a station to its colleague's workspace by the command palette, and back
// by the browser: every step by keyboard.
async function paletteJourney() {
  await press("Search or command", "header");
  await until(`document.activeElement?.matches("dialog[open] input")`, "the palette's field");
  for (const letter of "Driver contracts") await send("Input.insertText", { text: letter });
  await key("Enter", 13);
  await until(`location.pathname === "/contracts" && document.querySelector("h1").textContent === "Driver contracts"`, "the driver contracts");
  await js("history.back()");
  await until(`location.pathname === "/station/CP-3" && document.querySelector("h1").textContent === "CP-3"`, "the station again");
  return await js("!document.querySelector('dialog[open]')") ? [] : ["the palette stayed open"];
}

// Search, open, work and return: the list is as it was left.
async function fleetJourney(writeNote = false) {
  await fill({ q: "CP-3" });
  await until(`new URLSearchParams(location.search).get("q") === "CP-3" && document.querySelectorAll("tbody tr").length === 1`, "one match");
  const search = await js("location.href");
  await press("CP-3", "tbody");
  await see("Recent sessions");
  if (writeNote) {
    const note = "Shift handoff browser check";
    await press("Add a note");
    await fill({ text: note });
    await press("Save the note");
    await see(note);
    await js(`[...document.querySelectorAll("main li")].find((li) => li.textContent.includes(${JSON.stringify(note)})).querySelector("button").click()`);
    await until(`!document.querySelector("main").innerText.includes(${JSON.stringify(note)})`, "the note removed");
  }
  await js("history.back()");
  await until(`location.href === ${JSON.stringify(search)} && document.querySelector("input[name=q]")?.value === "CP-3"`, "the search again");
  return [];
}

const portal = new URL(links.portal);
if (portal.hostname !== "127.0.0.1" || portal.protocol !== "http:") {
  throw new Error("Customer demo must use its loopback portal");
}
portal.searchParams.set("lang", "en");
// The customer signs in at the demo's identity provider: the portal's link, then the provider's button.
async function customerJourney(signedIn) {
  if (await js(`!!document.querySelector('form[action^="/customer/logout"]')`)) {
    await portalStep('form[action^="/customer/logout"] button');
  }
  if (!signedIn) {
    return await js(`!!document.querySelector('a[href^="/customer/signin"]') && !document.querySelector("form")`)
      ? [] : ["the sign-in page is not one link to the provider"];
  }
  await portalStep('a[href^="/customer/signin"]');
  await portalStep('button[name="sub"][value="mika"]');
  return await js(`location.origin === ${JSON.stringify(portal.origin)} &&
    !!document.querySelector('form[action^="/customer/logout"]') &&
    !!document.querySelector('a[href*="/r/"]')`) ? [] : ["not signed in, or missing receipt"];
}
const lineDesk = at("/line-credits?lang=en");
async function openMonth(account, period) {
  await until(`!!document.querySelector("main form [name=account]")`, "the accounts");
  await fill({ account, period });
}
async function lineJourney(stage) {
  await openMonth("PAYER-FLEET", links.fleet_period);
  await press("Open the month's lines");
  await see("Handed-over lines");
  if (stage === "lines") return [];
  await press("Credit ");
  await fill({ amount: "1.00", reason: "service_dispute" });
  await press("Review the credit");
  await see("Still creditable afterwards");
  if (stage === "review") return [];
  await press("Record the credit");
  await see("Credit recorded");
  return [];
}

const erasureDesk = at("/customer-erasure?lang=en");
async function erasureJourney(stage) {
  await fill({ subject: links.customer });
  await press("Open customer");
  await see("What stays");
  if (await shows("Portal access erased")) return stage === "receipt" ? [] : ["the customer is erased already"];
  if (stage === "status") return [];
  await press("Review the erasure");
  await see("Permanent erasure");
  if (stage === "review") return [];
  await press("Permanently erase the portal access");
  await see("Receipt reference");
  return [];
}

const withdrawalDesk = at("/contracts/withdrawal?lang=en");
async function withdrawalJourney(stage) {
  await fill({ agreement: links.agreement });
  await press("Open withdrawal");
  await until(`!document.querySelector("main input[name=agreement]")`, "the case file");
  if (stage === "intake") return await shows("Time received (UTC)") ? [] : ["missing intake time"];
  if (await shows("No withdrawal yet")) {
    await fill({ request_ref: "DEMO-DECLARATION", channel: "email",
      received_at: new Date(links.received_at).toISOString().slice(0, 16) });
    await press("Record the request");
  }
  await see("Recorded by");
  if (stage === "case") return await shows("Decide the case") ? [] : ["missing the decision"];
  if (await shows("Decide the case")) {
    await fill({ evidence_ref: "DEMO-DOSSIER", outcome: stage === "review" ? "hold" : "approve", billing: "review_required" });
    await press("Review the decision");
    await see("Confirm by");
    if (stage === "review") return [];
    await press("Confirm the decision");
  }
  await see("Withdrawal approved");
  if (stage === "decided") return [];
  await press("Open this agreement's lines");
  await see("Only lines of the withdrawn agreement.");
  await openMonth("PAYER-PRIVATE", links.retail_period);
  await press("Open the month's lines");
  await see("Handed-over lines");
  if (stage === "evidence" || await shows("· Credit ")) return [];
  await press("Credit ");
  await fill({ amount: "0.10" });
  await press("Review the credit");
  await press("Record the credit");
  await see("Credit recorded");
  return [];
}

async function cardJourney(stage) {
  await press("Open card");
  await see("Recent changes");
  if (stage === "detail") {
    await send("Emulation.setEmulatedMedia", { media: "print" });
    const printed = await js(`document.querySelector("main").innerText.includes("Recent changes") &&
      ![...document.querySelectorAll("main button")].some((el) => el.checkVisibility())`);
    await send("Emulation.setEmulatedMedia", { media: "" });
    return printed ? [] : ["a printed card shows its history and no action"];
  }
  const blocks = await js(`!!document.querySelector("main option[value=lost]")`);
  await fill({ reason: blocks ? "lost" : "recovered" });
  await press("Review");
  await see("A station without a connection");
  if (stage === "review") return [];
  await press(blocks ? "Confirm the block" : "Confirm the unblock");
  await see("Change confirmed.");
  return [];
}

const contracts = at("/contracts?lang=en");
let issuedAgreement;
async function enrolmentJourney(stage) {
  if (stage === "receipt" && issuedAgreement) {
    await fill({ agreement: issuedAgreement });
    await press("Open agreement");
  } else {
    await until(`!!document.querySelector("main select[name=offer] option:nth-child(2)")`, "an offer");
    const offer = await js(`document.querySelector("main select[name=offer] option:nth-child(2)").value`);
    await fill({ offer, stock: "STOCK-1004", account: "PAYER-FLEET" });
    await press("Review the agreement");
    await see("Agreed gross prices");
    if (stage === "review") return [];
    await press("Create the agreement");
    await see("Agreement created.");
    issuedAgreement = await js(`[...document.querySelectorAll("main dd")].map((el) => el.textContent).find((text) => /^[0-9a-f]{64}/.test(text))?.slice(0, 64)`);
    if (!issuedAgreement) return ["the agreement shows no reference"];
  }
  await see("Issued by");
  return [];
}

if (A11Y) {
  await open(session, DESKTOP, "light", basic);
  await send("Emulation.setEmulatedMedia", { media: "print" });
  const printable = await js(`(() => {
    const timeline = document.querySelector(".timeline");
    return timeline?.getClientRects().length && timeline.querySelector("time") &&
      ![...document.querySelectorAll("nav, main button")].some((el) => el.checkVisibility());
  })()`);
  if (!printable) problems.push("printed session: missing timeline or visible navigation/actions");
  await send("Emulation.setEmulatedMedia", { media: "" });
  const pages = [
    ["Heute", heute, basic],
    ["search", at("/lookup?lang=de"), basic],
    ["session evidence", session, basic],
    ...["detail", "review", "result"].map((stage) => [`card ${stage}`, session, basic, () => cardJourney(stage)]),
    ["withdrawal lookup", withdrawalDesk, basic],
    ...["intake", "case", "review"].map((stage) => [`withdrawal ${stage}`, withdrawalDesk, basic, () => withdrawalJourney(stage)]),
    ["handovers", at("/handovers?lang=en"), basic],
    ["customer sign-in", portal.href, {}, () => customerJourney(false)],
    ["customer overview", portal.href, {}, () => customerJourney(true)],
    ["customer access", at("/customer-access?lang=en"), basic, async () => {
      await fill({ subject: links.customer });
      await press("Open access");
      await see("PAYER-PRIVATE");
      return [];
    }],
    ["driver contracts", contracts, basic],
    ["month close", at("/retail-invoices?lang=en"), basic],
    ["month review", at("/retail-invoices?lang=en"), basic, async () => {
      await openMonth("PAYER-FLEET", "2025-01");
      await press("Review the charges");
      await see("PAYER-FLEET, January 2025");
      return await shows("Close the month") ? ["a held month offers to close"] : [];
    }],
    ...["review", "receipt"].map((stage) => [`enrolment ${stage}`, contracts, basic, () => enrolmentJourney(stage)]),
    ["roaming partners", at("/roaming?lang=en"), basic],
    ["stations", at("/stations?lang=de"), basic],
    ["station", station, basic],
    ["monthly success", at("/reliability?month=2026-06&lang=en"), basic],
    ["published months", `${new URL(links.receipt).origin}/reliability?lang=en`, {}],
    ["palette from station", at("/station/CP-3?lang=en"), basic, paletteJourney],
    ["stations and back", at("/stations?lang=en"), basic, fleetJourney],
    ["station note handoff", at("/stations?lang=en"), basic, () => fleetJourney(true)],
    ["new station", stationNew, basic],
    ["change station", stationEdit, basic],
    ["price", price, {}, PRICE_FIRST],
    ["provider price", new URL("/p/DE*MUS*E00001/providers/DE*MSP/standard?lang=en", price).href, {},
      `(() => document.querySelector("h1")?.textContent === "Contract price" &&
        document.body.textContent.includes("6.30 EUR") && document.querySelector('a[href^="/p/offers/"]')
        ? [] : ["provider price: the gross example or historical reference is missing"])()`],
    ...(verifyPage ? [["verifier (site)", verifyPage, {}, VERIFY_EXAMPLE]] : []),
    ["receipt (billed)", receipt, {},
      `(() => {
        const value = document.querySelector(".receipt-stats .value");
        if (!value?.textContent.includes("kWh")) return ["missing measured energy"];
        const range = document.createRange();
        range.selectNodeContents(value);
        return range.getClientRects().length === 1 ? [] : ["energy and unit occupy different lines"];
      })()`],
    ["receipt (refused)", refused],
    ["receipt (checked)", receipt, {}, SELF_CHECK],
    ...(links.invoice ? [["invoice", `${links.invoice}?lang=de`]] : []),
    ...["decided", "evidence", "credited"].map((stage) => [`withdrawal ${stage}`, withdrawalDesk, basic, () => withdrawalJourney(stage)]),
    ["line credit", lineDesk, basic],
    ...["lines", "review", "issued"].map((stage) => [`line credit ${stage}`, lineDesk, basic, () => lineJourney(stage)]),
    ["erasure entry", erasureDesk, basic],
    ...["status", "review", "receipt"].map((stage) => [`erasure ${stage}`, erasureDesk, basic, () => erasureJourney(stage)]),
    // Every part in every state: the desk's gallery, and the stack design's on
    // every daemon that serves pages of its own.
    ...(AXE ? [
      ["gallery (deskd)", at("/gallery?lang=de"), basic],
      ["gallery (csmsd)", new URL("/ui/gallery?lang=en", links.receipt).href],
      ["gallery (portald)", new URL("/ui/gallery?lang=de", portal).href],
      ...(links.invoice ? [["gallery (billd)", new URL("/ui/gallery?lang=en", links.invoice).href]] : []),
    ] : []),
  ];
  // `--part=journeys` works the estate, `--part=pages` only reads it, so the two
  // run side by side against one demo.
  const PART = flag("part");
  const journey = /^(card|withdrawal|enrolment|line credit|erasure|customer) /;
  const wanted = pages.filter(([name]) => !PART || journey.test(name) === (PART === "journeys")).filter(([name]) => !flag("only") || new RegExp(flag("only")).test(name));
  let checked = 0;
  for (const [name, url, headers = {}, then] of wanted) {
    for (const scheme of ["light", "dark"]) {
      for (const metrics of [{ ...PHONE, width: 320 }, DESKTOP]) {
      for (const contrast of name.startsWith("gallery") ? ["no-preference", "more"] : ["no-preference"]) {
        const where = `${name} (${scheme}${contrast === "more" ? ", more contrast" : ""}, ${metrics.width} px)`;
        try {
          for (const found of await within(accessible(url, metrics, scheme, headers, then, contrast), where, 45000)) {
            problems.push(`${where}: ${found}`);
          }
        } catch (error) {
          problems.push(`${where}: ${error.message}`);
        }
        checked++;
      }
      }
    }
  }
  if (UI_SHOTS && PART !== "journeys") {
    // The stack's platforms page: Heute at 1440×900, invented data, the demo's fixed clock.
    mkdirSync(UI_SHOTS, { recursive: true });
    for (const scheme of ["light", "dark"]) {
      await open(heute, { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false }, scheme, basic);
      const { data } = await send("Page.captureScreenshot", { format: "png" });
      writeFileSync(join(UI_SHOTS, `heute-${scheme}.png`), Buffer.from(data, "base64"));
      console.log(`  ${join(UI_SHOTS, `heute-${scheme}.png`)}`);
    }
  }
  done();
  if (problems.length) { console.error(problems.join("\n")); console.error(`✕ ${problems.length} accessibility violation(s)`); process.exit(1); }
  console.log(`✓ accessibility${AXE ? " and axe" : ""}: ${wanted.length} pages × 2 schemes × 2 widths (${checked} views), 0 violations${links.invoice ? "" : " — no invoice page in the links file"}`);
  process.exit(0);
}

mkdirSync(dir, { recursive: true });
await inspect("Heute", heute, basic);
await inspect("station", station, basic);
await inspect("receipt", receipt);
await inspect("refused receipt", refused);
if (links.inbox) await inspect("partner inbox", links.inbox);

// Every image, once: [file, page, view]. `{scheme}` in the name takes it in light
// and dark. A page of the README, the site or a service README shows each one;
// `heute-stack-*` is for the umbrella's site.
const WIDE = { width: 1600, height: 1000, deviceScaleFactor: 1, mobile: false };
const desk = { metrics: DESKTOP, headers: basic };
const SHOTS = [
  ["operator-workspaces-mobile", at("/station/CP-3?lang=en"), {
    metrics: { ...PHONE, width: 320 }, headers: basic, then: async () => {
      await press("Open workspaces", "header");
      await until(`!!document.querySelector("dialog[open] nav")`, "the workspaces");
      return [];
    } }],
  ["heute-{scheme}", heute, desk],
  ["heute-mobile-{scheme}", heute, { metrics: PHONE, headers: basic }],
  ["heute-stack-{scheme}", heute, { metrics: WIDE, headers: basic }],
  ["customer-overview-{scheme}", portal.href, { metrics: DESKTOP, then: () => customerJourney(true) }],
  ["handovers-{scheme}", at("/handovers?lang=en"), desk],
  ["line-credit-review-{scheme}", lineDesk, { ...desk, then: () => lineJourney("review") }],
  ["erasure-review-{scheme}", erasureDesk, { ...desk, then: () => erasureJourney("review") }],
  ["withdrawal-review-{scheme}", withdrawalDesk, { ...desk, then: () => withdrawalJourney("review") }],
  ["session-evidence-{scheme}", session, desk],
  ["enrolment-review-{scheme}", contracts, { ...desk, then: () => enrolmentJourney("review") }],
  ["card-review-{scheme}", session, { ...desk, then: () => cardJourney("review") }],
  ["station-{scheme}", station, desk],
  ["price-{scheme}", price, { metrics: PHONE }],
  ["receipt-{scheme}", receipt, { metrics: PHONE }],
  ["receipt-refused", refused, { metrics: PHONE }],
  ["receipt-checked", receipt, { metrics: PHONE, then: `(async () => {
    document.getElementById('self-check-run').click();
    for (let i = 0; i < 50 && !document.querySelector('.check[data-status]'); i++) await new Promise((r) => setTimeout(r, 100));
    document.querySelector('ol.values').scrollIntoView({ block: 'start' }); window.scrollBy(0, -72);
    return true;
  })()` }],
];
const taken = new Set();
for (const [name, url, view] of SHOTS) {
  for (const scheme of name.includes("{scheme}") ? ["light", "dark"] : ["light"]) {
    const file = `${name.replace("{scheme}", scheme)}.webp`;
    await shot(file, { url, scheme, ...view });
    taken.add(file);
  }
}

// An image nobody shows, one left over from an earlier list, and a page that
// shows one nobody takes.
const root = fileURLToPath(new URL("..", import.meta.url));
const prose = (at) => readdirSync(join(root, at), { withFileTypes: true }).flatMap((entry) =>
  entry.isDirectory() ? prose(join(at, entry.name)) : /\.(md|html)$/.test(entry.name) ? [join(at, entry.name)] : []);
const shown = new Map();
for (const page of ["README.md", ...["site/content", "site/templates"].flatMap(prose),
  ...readdirSync(join(root, "services")).map((s) => `services/${s}/README.md`).filter((f) => existsSync(join(root, f)))]) {
  for (const [, file] of readFileSync(join(root, page), "utf8").matchAll(/img\/([a-z0-9-]+\.webp)/g)) shown.set(file, page);
}
for (const file of taken) if (!shown.has(file) && !file.startsWith("heute-stack-")) problems.push(`${file}: no page shows it`);
for (const [file, page] of shown) if (!taken.has(file)) problems.push(`${page}: shows ${file}, which nothing takes`);
for (const file of readdirSync(dir)) if (file.endsWith(".webp") && !taken.has(file)) problems.push(`${join(dir, file)}: not in the list; delete it`);

done();
if (problems.length) { console.error(problems.join("\n")); process.exit(1); }
console.log(`✓ screenshots in ${dir}: no page scrolls sideways at 320 or 390 px, none shows a token`);
