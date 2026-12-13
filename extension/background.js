// PhDeskAI for Chrome: lets the local PhDeskAI app drive tabs of its own (in a blue "PhDeskAI" tab group): the tab it opened,
// and tabs those pages opened. It never reads or touches any other tab. PhDeskAI asks the user before new sites,
// clicks, typing and uploads; pressing "Cancel" on Chrome's debugging bar stops it until the user clicks the
// extension icon.

const HOST = "io.github.jahidmunshi99.phdeskai";
const LOAD_TIMEOUT_MS = 20000;
const MAX_TABS = 12;

let port = null;
let initJs = "";
// The tab PhDeskAI works in now, and every tab PhDeskAI may use (opened by PhDeskAI or by one of its pages).
let tabId = null;
const phdeskaiTabs = new Set();
const attachedTabs = new Set();
let groupId = null;
let paused = false;
const loadingTabs = new Set();
const mainFrames = new Map();
let loadWaiters = [];
// Dialogs (confirm / prompt / leave-page) waiting for an answer, per tab; and callbacks for "one just opened".
// Each opening gets its own number: PhDeskAI's approval is for that very opening in that tab, never for a later
// dialog that happens to have the same words.
const dialogs = new Map();
const dialogWaiters = new Set();
let dialogSeq = Math.floor(Math.random() * 1e9);
// PhDeskAI's page guard, and every script of PhDeskAI's that relies on it, runs in a world of its own in the page
// (same page and elements, separate JavaScript objects). The page's scripts cannot see, replace or imitate
// anything there, no matter when PhDeskAI came to the tab (a tab another page opened may have run that page's
// scripts first). Per tab: the page (loader) the world belongs to and Chrome's id for it.
const WORLD = "phdeskai";
const worlds = new Map();
// Things to tell PhDeskAI with the next answer (a new tab, a message the page showed).
let notes = [];
// Requests run one at a time, in order; PhDeskAI can withdraw one that has not started ("cancel").
let queue = [];
let busy = false;
const cancelled = new Set();
// "Cancel" on Chrome's debugging bar must survive the service worker stopping: kept in storage.
const ready = chrome.storage.local.get("paused").then((v) => {
  paused = !!v.paused;
});

function setPaused(v) {
  paused = v;
  void chrome.storage.local.set({ paused: v });
}

function note(t) {
  if (notes.length < 20) notes.push(String(t).slice(0, 400));
}

// ---------- connection to PhDeskAI ----------

async function connect() {
  await ready;
  if (port || paused) return;
  try {
    port = chrome.runtime.connectNative(HOST);
  } catch (e) {
    port = null;
    return badge();
  }
  port.onMessage.addListener((m) => void onMessage(m));
  port.onDisconnect.addListener(() => {
    // Reading lastError marks it handled: "Native host has exited" only means PhDeskAI is not running (or quit);
    // we connect again on the next alarm.
    void chrome.runtime.lastError;
    port = null;
    queue = [];
    // PhDeskAI went away: let go of the tabs (removes Chrome's debugging bar).
    void detachAll();
    badge();
  });
  port.postMessage({ ev: "hello", version: chrome.runtime.getManifest().version, browser: browserName() });
  badge();
}

function browserName() {
  const ua = navigator.userAgent;
  if (ua.includes("Edg/")) return "Microsoft Edge";
  if (navigator.brave) return "Brave";
  return "Google Chrome";
}

function send(m) {
  try {
    port?.postMessage(m);
  } catch {
    /* PhDeskAI went away */
  }
}

function badge() {
  const on = !!port && !paused;
  chrome.action.setBadgeText({ text: paused ? "off" : on ? "" : "…" });
  chrome.action.setBadgeBackgroundColor({ color: paused ? "#d33" : "#0d6efd" });
  chrome.action.setTitle({ title: paused ? "PhDeskAI for Chrome: stopped. Click to allow PhDeskAI again." : on ? "PhDeskAI for Chrome: connected" : "PhDeskAI for Chrome: waiting for the PhDeskAI app" });
}

async function onMessage(m) {
  if (!m || typeof m !== "object") return;
  if (m.ev === "offline") return; // the helper found no PhDeskAI; we try again on the next alarm
  if (m.op === "init") {
    initJs = typeof m.js === "string" ? m.js : "";
    return;
  }
  if (m.op === "cancel") {
    cancelled.add(m.id);
    queue = queue.filter((q) => q.id !== m.id);
    return;
  }
  if (typeof m.id !== "number") return;
  queue.push(m);
  void pump();
}

async function pump() {
  if (busy) return;
  busy = true;
  try {
    while (queue.length) {
      // One request at a time, to its very end (each step has its own time limit): a slow one must never
      // overlap the next, whose approval check would otherwise race with it.
      const m = queue.shift();
      await run(m);
    }
  } finally {
    busy = false;
  }
}

async function detachAll() {
  for (const id of [...attachedTabs]) {
    attachedTabs.delete(id);
    try {
      await chrome.debugger.detach({ tabId: id });
    } catch {
      /* already gone */
    }
  }
}

function checkPaused() {
  if (paused) throw new Error("You stopped PhDeskAI in Chrome. Click the PhDeskAI extension icon to allow it again.");
}

function currentDialog() {
  return tabId != null ? dialogs.get(tabId) || null : null;
}

// Resolves when a dialog opens in PhDeskAI's tab: an action that opened one ends there (the page is blocked until
// the dialog is answered, so Chrome would not finish the action's own command).
const DIALOG = Symbol("dialog");
function raceDialog(promise, ctx) {
  let cb;
  const opened = new Promise((r) => {
    cb = () => r(DIALOG);
  });
  dialogWaiters.add(cb);
  return Promise.race([promise, opened]).then(
    (v) => {
      dialogWaiters.delete(cb);
      if (v === DIALOG) ctx.aborted = true;
      return v === DIALOG ? null : v;
    },
    (e) => {
      dialogWaiters.delete(cb);
      throw e;
    },
  );
}

async function run(m) {
  if (cancelled.delete(m.id)) return;
  const ctx = { aborted: false };
  try {
    checkPaused();
    const free = m.op === "dialog" || m.op === "tabs" || m.op === "state" || m.op === "tab_switch" || m.op === "tab_close" || m.op === "tab_new";
    if (!free && currentDialog()) throw new Error("The page shows a dialog that waits for an answer: use browser_dialog first.");
    let p;
    if (m.op === "navigate") p = navigate(String(m.url || ""));
    else if (m.op === "back") p = back();
    else if (m.op === "eval") p = evaluate(String(m.js || ""), !!m.quick, m.page === true);
    else if (m.op === "screenshot") p = screenshot();
    else if (m.op === "view") p = setView(m);
    else if (m.op === "input") p = input(m, ctx);
    else if (m.op === "upload") p = upload(m);
    else if (m.op === "dialog") p = answerDialog(m);
    else if (m.op === "tabs") p = listTabs();
    else if (m.op === "tab_switch") p = switchTab(m.tab);
    else if (m.op === "tab_close") p = closeTab(m.tab);
    else if (m.op === "tab_new") p = newTab();
    else if (m.op === "state") p = Promise.resolve(null);
    else throw new Error("unknown request");
    const result = free ? await p : await raceDialog(p, ctx);
    reply({ id: m.id, ok: true, result });
  } catch (e) {
    reply({ id: m.id, ok: false, error: String(e?.message || e) });
  }
}

async function reply(m) {
  m.url = await currentUrl();
  m.dialog = currentDialog();
  m.notes = notes;
  notes = [];
  send(m);
}

// ---------- PhDeskAI's tabs ----------

async function currentUrl() {
  if (tabId == null) return "";
  try {
    return (await chrome.tabs.get(tabId)).url || "";
  } catch {
    return "";
  }
}

async function addToGroup(id) {
  try {
    if (groupId != null) {
      try {
        await chrome.tabs.group({ groupId, tabIds: [id] });
        return;
      } catch {
        groupId = null;
      }
    }
    groupId = await chrome.tabs.group({ tabIds: [id] });
    await chrome.tabGroups.update(groupId, { title: "PhDeskAI", color: "blue" });
  } catch {
    /* tab groups are optional */
  }
}

async function makeTab() {
  if (phdeskaiTabs.size >= MAX_TABS) throw new Error(`PhDeskAI has ${MAX_TABS} tabs open; close one first (browser_tabs close).`);
  const tab = await chrome.tabs.create({ url: "about:blank", active: true });
  phdeskaiTabs.add(tab.id);
  tabId = tab.id;
  await addToGroup(tab.id);
}

async function attach(id) {
  if (attachedTabs.has(id)) return;
  checkPaused();
  await chrome.debugger.attach({ tabId: id }, "1.3");
  attachedTabs.add(id);
  worlds.delete(id);
  await cdpTo(id, "Page.enable");
  try {
    mainFrames.set(id, (await cdpTo(id, "Page.getFrameTree")).frameTree.frame.id);
  } catch {
    mainFrames.delete(id);
  }
  // In the page's own world this copy only keeps the console log for browser_console (it starts before the
  // page's scripts on every later load). Nothing trusts it: the guard that decides runs in PhDeskAI's world.
  if (initJs) await cdpTo(id, "Page.addScriptToEvaluateOnNewDocument", { source: initJs });
}

// Chrome's id for PhDeskAI's world in the page a tab shows now (made on first use; a new page gets a new one).
async function worldOf(id) {
  const frame = (await cdpTo(id, "Page.getFrameTree")).frameTree.frame;
  mainFrames.set(id, frame.id);
  const have = worlds.get(id);
  if (have && frame.loaderId && have.loaderId === frame.loaderId) return have.ctx;
  const r = await cdpTo(id, "Page.createIsolatedWorld", { frameId: frame.id, worldName: WORLD });
  if (typeof r?.executionContextId !== "number") throw new Error("Chrome gave PhDeskAI no place of its own to run in on this page");
  worlds.set(id, { loaderId: frame.loaderId, ctx: r.executionContextId });
  return r.executionContextId;
}

// Runs one of PhDeskAI's scripts in PhDeskAI's world of the current tab. The page guard comes first in the same
// script (it installs itself once per page), so the script never meets a guard the page made.
async function inWorld(js, opts) {
  if (!initJs) throw new Error("PhDeskAI's page guard has not arrived yet; try again in a moment");
  const id = tabId;
  for (let attempt = 0; ; attempt++) {
    const contextId = await worldOf(id);
    try {
      return await cdpTo(id, "Runtime.evaluate", { expression: initJs + "\n" + js, contextId, userGesture: false, ...opts });
    } catch (e) {
      // The tab moved to another page between the two steps, so the script never started: once more, there.
      if (attempt === 0 && /Cannot find context with specified id/i.test(String(e?.message || e))) {
        worlds.delete(id);
        continue;
      }
      throw e;
    }
  }
}

async function ensureTab(create) {
  if (tabId != null) {
    try {
      await chrome.tabs.get(tabId);
    } catch {
      forget(tabId);
    }
  }
  if (tabId == null) {
    if (!create) throw new Error("No page is open in Chrome yet.");
    await makeTab();
  }
  if (!attachedTabs.has(tabId)) {
    await attach(tabId);
    await watchConsoleNow();
  }
}

// A page that was already open (a tab a link opened) has no console log keeper in its own world yet: start
// one now, so browser_console has the messages from here on. Only that: nothing PhDeskAI decides uses this copy
// (the page could have put its own there first); the guard that decides runs in PhDeskAI's world (`inWorld`).
async function watchConsoleNow() {
  if (!initJs) return;
  try {
    const r = await Promise.race([cdp("Runtime.evaluate", { expression: "typeof window.__phdeskai", returnByValue: true }), sleep(3000).then(() => null)]);
    if (r && r.result?.value === "undefined") await Promise.race([cdp("Runtime.evaluate", { expression: initJs }), sleep(3000)]);
  } catch {
    /* the next load installs it */
  }
}

function forget(id) {
  phdeskaiTabs.delete(id);
  attachedTabs.delete(id);
  loadingTabs.delete(id);
  mainFrames.delete(id);
  dialogs.delete(id);
  worlds.delete(id);
  if (id === tabId) {
    // Work on in another PhDeskAI tab, if there is one.
    const rest = [...phdeskaiTabs];
    tabId = rest.length ? rest[rest.length - 1] : null;
  }
}

async function listTabs() {
  const out = [];
  for (const id of [...phdeskaiTabs]) {
    try {
      const t = await chrome.tabs.get(id);
      out.push({ id, url: t.url || t.pendingUrl || "", title: t.title || "", current: id === tabId });
    } catch {
      forget(id);
    }
  }
  return out;
}

async function switchTab(raw) {
  const id = Number(raw);
  if (!phdeskaiTabs.has(id)) throw new Error("That is not one of PhDeskAI's tabs (browser_tabs list shows them).");
  await chrome.tabs.get(id);
  tabId = id;
  await ensureTab(false);
  if (!dialogs.has(id)) await watchConsoleNow();
  return null;
}

async function closeTab(raw) {
  const id = Number(raw);
  if (!phdeskaiTabs.has(id)) throw new Error("That is not one of PhDeskAI's tabs (browser_tabs list shows them).");
  try {
    await chrome.tabs.remove(id);
  } catch {
    /* already gone */
  }
  forget(id);
  return null;
}

async function newTab() {
  await makeTab();
  await ensureTab(false);
  return null;
}

function cdpTo(id, method, params = {}) {
  checkPaused();
  return chrome.debugger.sendCommand({ tabId: id }, method, params);
}

function cdp(method, params = {}) {
  return cdpTo(tabId, method, params);
}

function waitLoad() {
  return new Promise((resolve) => {
    const t = setTimeout(done, LOAD_TIMEOUT_MS);
    function done() {
      clearTimeout(t);
      loadWaiters = loadWaiters.filter((w) => w !== done);
      resolve();
    }
    loadWaiters.push(done);
  });
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function settle() {
  // A click or Enter may start loading a new page: give it time to arrive.
  await sleep(600);
  if (tabId != null && loadingTabs.has(tabId)) await waitLoad();
}

async function navigate(url) {
  if (!/^https?:\/\//i.test(url)) throw new Error("Only http and https pages can be opened.");
  await ensureTab(true);
  loadingTabs.add(tabId);
  const wait = waitLoad();
  const r = await cdp("Page.navigate", { url });
  if (r && r.errorText) {
    loadingTabs.delete(tabId);
    throw new Error(`Chrome could not open the page: ${r.errorText}`);
  }
  await wait;
  return null;
}

async function back() {
  await ensureTab(false);
  await cdp("Runtime.evaluate", { expression: "history.back()" });
  await sleep(500);
  if (loadingTabs.has(tabId)) await waitLoad();
  return null;
}

// `quick`: a look-only check (no waiting for a page load afterwards), so it can run right before an action.
// `page`: run where the page's own scripts run (PhDeskAI asks for that only for the user's approved browser_eval
// code and for the console log); everything else runs in PhDeskAI's world, with the page guard.
async function evaluate(js, quick = false, page = false) {
  await ensureTab(false);
  // No synthetic user gesture: a page's own code that runs during a read must not gain popup/gesture powers.
  const opts = { returnByValue: true, awaitPromise: true, userGesture: false, timeout: 30000 };
  const r = await Promise.race([
    page ? cdp("Runtime.evaluate", { expression: js, ...opts }) : inWorld(js, opts),
    sleep(35000).then(() => {
      throw new Error("the page did not answer in time");
    }),
  ]);
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text || "script error");
  if (quick) return r.result?.value ?? null;
  await settle();
  return r.result?.value ?? null;
}

// browser_resize: a phone / tablet / custom size and light or dark colours, in the PhDeskAI tab only (DevTools
// emulation; nothing else in Chrome changes). No width = Chrome's own size; no scheme = the system's.
async function setView(m) {
  await ensureTab(false);
  const w = Number(m.width) || 0;
  const h = Number(m.height) || 0;
  if (w >= 200 && w <= 3840 && h >= 200 && h <= 4000) {
    await cdp("Emulation.setDeviceMetricsOverride", { width: w, height: h, deviceScaleFactor: 0, mobile: w < 768 });
    await cdp("Emulation.setTouchEmulationEnabled", { enabled: w < 768 });
  } else {
    await cdp("Emulation.clearDeviceMetricsOverride", {});
    await cdp("Emulation.setTouchEmulationEnabled", { enabled: false });
  }
  const scheme = m.scheme === "dark" || m.scheme === "light" ? m.scheme : "";
  await cdp("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: scheme }] });
  await sleep(300);
  return null;
}

// A picture of the visible part of the PhDeskAI tab (JPEG, base64). A tab Chrome is not drawing (another tab in
// front) cannot be captured: then the PhDeskAI tab is brought to the front once and captured again.
async function screenshot() {
  await ensureTab(false);
  const shot = () =>
    Promise.race([
      cdp("Page.captureScreenshot", { format: "jpeg", quality: 85 }),
      sleep(8000).then(() => {
        throw new Error("timeout");
      }),
    ]);
  let data;
  try {
    data = (await shot()).data;
  } catch {
    await chrome.tabs.update(tabId, { active: true });
    await sleep(400);
    data = (await shot()).data;
  }
  // The CSS size of the area the picture shows (PhDeskAI turns screenshot pixels into click spots with it).
  let w = null, h = null;
  try {
    const lm = await cdp("Page.getLayoutMetrics");
    const v = lm.cssVisualViewport || lm.visualViewport;
    if (v) { w = v.clientWidth; h = v.clientHeight; }
  } catch { /* the page size is used instead */ }
  return { data, w, h };
}

// Right before typing: the focused field must not be a password/token/card field (PhDeskAI's page guard decides,
// in PhDeskAI's world, which the page cannot reach) and must be the very field approved.
async function guardFocus(fid) {
  const expr = `(function(){var K=window.__phdeskai;return !!(K&&K.guard&&K.guard(${JSON.stringify(String(fid || ""))}));})()`;
  const r = await inWorld(expr, { returnByValue: true });
  if (r.result?.value !== true) throw new Error("the focused field changed or is a password field: nothing was typed");
}

const KEYS = {
  Enter: [13, "\r"], Tab: [9, ""], Escape: [27, ""], Backspace: [8, ""], Delete: [46, ""],
  ArrowUp: [38, ""], ArrowDown: [40, ""], ArrowLeft: [37, ""], ArrowRight: [39, ""],
  PageUp: [33, ""], PageDown: [34, ""], Home: [36, ""], End: [35, ""], Space: [32, " "],
};
for (let i = 1; i <= 12; i++) KEYS["F" + i] = [111 + i, ""];
const MAC = /Mac/i.test(navigator.userAgent);

// Real mouse and keyboard input (trusted events, like a person's) at CSS pixels of the visible page.
// `ctx.aborted`: a dialog opened half way; the remaining steps are not played later.
async function input(m, ctx) {
  await ensureTab(false);
  const step = (method, params) => {
    if (ctx.aborted) throw new Error("stopped: a dialog opened");
    return cdp(method, params);
  };
  const n = (v) => (Number.isFinite(+v) ? Math.max(-1, Math.min(20000, +v)) : 0);
  const x = n(m.x), y = n(m.y);
  const mouse = (type, px, py, extra = {}) => step("Input.dispatchMouseEvent", { type, x: px, y: py, ...extra });
  if (m.kind === "pointer") {
    const act = String(m.act || "click");
    await mouse("mouseMoved", x, y);
    if (act === "hover") {
      /* the move is the hover */
    } else if (act === "right") {
      await mouse("mousePressed", x, y, { button: "right", buttons: 2, clickCount: 1 });
      await mouse("mouseReleased", x, y, { button: "right", buttons: 0, clickCount: 1 });
    } else if (act === "drag") {
      await drag(x, y, n(m.tx), n(m.ty), mouse, step);
    } else {
      await mouse("mousePressed", x, y, { button: "left", buttons: 1, clickCount: 1 });
      await mouse("mouseReleased", x, y, { button: "left", buttons: 0, clickCount: 1 });
      if (act === "double") {
        await mouse("mousePressed", x, y, { button: "left", buttons: 1, clickCount: 2 });
        await mouse("mouseReleased", x, y, { button: "left", buttons: 0, clickCount: 2 });
      }
    }
  } else if (m.kind === "scroll") {
    await mouse("mouseWheel", x, y, { deltaX: n(m.dx), deltaY: n(m.dy) });
  } else if (m.kind === "key") {
    const name = String(m.key || "");
    const mods = Number(m.mods) & 15;
    const repeat = Math.max(1, Math.min(20, Number(m.repeat) || 1));
    let k = KEYS[name];
    let key = name === "Space" ? " " : name, code = name === "Space" ? "Space" : name;
    if (!k && /^[\x21-\x7e]$/.test(name)) {
      // One character, only with Control/Command here (plain characters are typed inside the page).
      if (!(mods & 6)) throw new Error("plain characters are typed inside the page");
      k = [name.toUpperCase().charCodeAt(0), ""];
      code = /[a-z]/i.test(name) ? "Key" + name.toUpperCase() : /[0-9]/.test(name) ? "Digit" + name : "";
    }
    if (!k) throw new Error("unknown key");
    // Deleting text only on a field PhDeskAI may type into.
    if ((name === "Backspace" || name === "Delete") && !(mods & 7)) await guardFocus("");
    const commands = [];
    if (MAC && (mods & 4) && !(mods & 3)) {
      const c = name.toLowerCase();
      if (c === "a") commands.push("selectAll");
      else if (c === "z") commands.push(mods & 8 ? "redo" : "undo");
    }
    const text = k[1] && !(mods & 7) ? k[1] : undefined;
    for (let i = 0; i < repeat; i++) {
      await step("Input.dispatchKeyEvent", { type: text ? "keyDown" : "rawKeyDown", key, code, windowsVirtualKeyCode: k[0], modifiers: mods, text, commands: commands.length ? commands : undefined });
      await step("Input.dispatchKeyEvent", { type: "keyUp", key, code, windowsVirtualKeyCode: k[0], modifiers: mods });
    }
  } else if (m.kind === "text") {
    const text = String(m.text || "");
    if (text.length > 100000) throw new Error("the text is too long");
    await guardFocus(m.fid);
    await step("Input.insertText", { text });
  } else throw new Error("unknown input");
  await settle();
  return null;
}

// Drag from one spot to another: HTML drag-and-drop goes through Chrome's drag interception (a real OS drag
// cannot be played), other drag code (sliders, sortable lists that use the mouse) gets the mouse moves.
async function drag(x, y, tx, ty, mouse, step) {
  let data = null;
  const got = (src, method, params) => {
    if (src.tabId === tabId && method === "Input.dragIntercepted") data = params?.data || null;
  };
  chrome.debugger.onEvent.addListener(got);
  try {
    await step("Input.setInterceptDrags", { enabled: true });
    await mouse("mousePressed", x, y, { button: "left", buttons: 1, clickCount: 1 });
    for (let s = 1; s <= 3; s++) await mouse("mouseMoved", x + ((tx - x) * s) / 10, y + ((ty - y) * s) / 10, { button: "left", buttons: 1 });
    await sleep(200);
    if (data) {
      for (const type of ["dragEnter", "dragOver", "drop"]) await step("Input.dispatchDragEvent", { type, x: tx, y: ty, data });
      await mouse("mouseReleased", tx, ty, { button: "left", buttons: 0, clickCount: 1 });
    } else {
      for (let s = 4; s <= 10; s++) await mouse("mouseMoved", x + ((tx - x) * s) / 10, y + ((ty - y) * s) / 10, { button: "left", buttons: 1 });
      await mouse("mouseReleased", tx, ty, { button: "left", buttons: 0, clickCount: 1 });
    }
  } finally {
    chrome.debugger.onEvent.removeListener(got);
    try {
      await cdp("Input.setInterceptDrags", { enabled: false });
    } catch {
      /* the tab went away */
    }
  }
}

// Files into a file field: `js` (from PhDeskAI, run in PhDeskAI's world) finds the approved field and returns it;
// Chrome reads the files, which are PhDeskAI's own private copies of what the user approved.
async function upload(m) {
  await ensureTab(false);
  const files = Array.isArray(m.files) ? m.files.map(String) : [];
  if (!files.length || files.length > 5 || files.some((f) => !f.startsWith("/"))) throw new Error("bad file list");
  const r = await inWorld(String(m.js || ""), { returnByValue: false, timeout: 10000 });
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description?.split("\n")[0] || "the file field was not found");
  const objectId = r.result?.objectId;
  if (!objectId) throw new Error("the file field was not found");
  try {
    await cdp("DOM.setFileInputFiles", { files, objectId });
  } finally {
    try {
      await cdp("Runtime.releaseObject", { objectId });
    } catch {
      /* gone */
    }
  }
  await settle();
  return null;
}

// Answers the dialog the user approved: that very opening (its number), in the tab it opened in, which must
// be the tab PhDeskAI works in now. A different one (another tab's, or a later one with the same words) is not
// answered.
async function answerDialog(m) {
  const d = currentDialog();
  if (!d) throw new Error("No dialog is open on the page.");
  const want = m.expect || {};
  const same = Number.isInteger(want.id) && want.id === d.id && want.tab === d.tab && d.tab === tabId && want.type === d.type && want.message === [...String(d.message)].slice(0, 500).join("");
  if (!same) throw new Error("A different dialog is open now; look at it again.");
  const p = { accept: !!m.accept };
  if (d.type === "prompt" && m.accept && typeof m.text === "string") p.promptText = m.text.slice(0, 2000);
  await cdp("Page.handleJavaScriptDialog", p);
  dialogs.delete(tabId);
  await settle();
  return null;
}

chrome.debugger.onEvent.addListener((source, method, params) => {
  const id = source.tabId;
  if (!phdeskaiTabs.has(id)) return;
  // Only the top page counts (an iframe loading later must not stall PhDeskAI).
  if (method === "Page.frameNavigated" && params?.frame && !params.frame.parentId) mainFrames.set(id, params.frame.id);
  if (method === "Page.frameStartedLoading" && mainFrames.get(id) && params?.frameId === mainFrames.get(id)) loadingTabs.add(id);
  if (method === "Page.loadEventFired") {
    loadingTabs.delete(id);
    if (id === tabId) for (const w of [...loadWaiters]) w();
  }
  if (method === "Page.javascriptDialogOpening") {
    const d = { type: String(params?.type || ""), message: String(params?.message || "").slice(0, 2000), defaultPrompt: String(params?.defaultPrompt || "").slice(0, 500), url: String(params?.url || "").slice(0, 2000), id: ++dialogSeq, tab: id };
    if (d.type === "alert") {
      // A plain message: closed at once (nothing to decide) and reported.
      note(`The page showed a message (alert), which PhDeskAI closed: «${d.message.slice(0, 300)}»`);
      void cdpTo(id, "Page.handleJavaScriptDialog", { accept: true }).catch(() => {});
      return;
    }
    dialogs.set(id, d);
    if (id === tabId) {
      for (const w of [...dialogWaiters]) w();
      send({ ev: "state", dialog: d });
    }
  }
  if (method === "Page.javascriptDialogClosed") {
    if (dialogs.delete(id) && id === tabId) send({ ev: "state", dialog: null });
  }
});

chrome.debugger.onDetach.addListener((source, reason) => {
  if (!phdeskaiTabs.has(source.tabId)) return;
  attachedTabs.delete(source.tabId);
  // "Cancel" on Chrome's bar is the user saying stop: respect it until they click the icon.
  if (reason === "canceled_by_user") {
    setPaused(true);
    queue = [];
    attachedTabs.clear();
    port?.disconnect();
    port = null;
    badge();
  }
});

// A tab one of PhDeskAI's pages opened (a link with target=_blank, window.open) becomes one of PhDeskAI's tabs.
chrome.tabs.onCreated.addListener((tab) => {
  if (tab.openerTabId == null || !phdeskaiTabs.has(tab.openerTabId) || phdeskaiTabs.size >= MAX_TABS || paused || !port) return;
  phdeskaiTabs.add(tab.id);
  void addToGroup(tab.id);
  // Attached right away, so the new page's console log is kept from its start (best effort). PhDeskAI's page
  // guard does not depend on this timing: it runs in PhDeskAI's own world of the page (see `inWorld`).
  void attach(tab.id).catch(() => {});
  note(`The page opened a new tab (#${tab.id}) at ${String(tab.pendingUrl || tab.url || "").slice(0, 300)}; it is one of PhDeskAI's tabs: browser_tabs switch to work in it.`);
});

chrome.tabs.onRemoved.addListener((id) => {
  if (!phdeskaiTabs.has(id)) return;
  const was = id === tabId;
  forget(id);
  if (was) void currentUrl().then((url) => send({ ev: "state", url, dialog: currentDialog() }));
});

chrome.tabs.onUpdated.addListener((id, info, tab) => {
  if (id === tabId && (info.url || info.title)) send({ ev: "state", url: tab.url || "", title: tab.title || "" });
});

// ---------- staying connected ----------

chrome.action.onClicked.addListener(async () => {
  await ready;
  setPaused(false);
  void connect();
  badge();
});
chrome.runtime.onStartup.addListener(() => void connect());
chrome.runtime.onInstalled.addListener(() => void connect());
chrome.alarms.create("phdeskai-connect", { periodInMinutes: 0.5 });
chrome.alarms.onAlarm.addListener((a) => a.name === "phdeskai-connect" && void connect());
void ready.then(() => {
  badge();
  void connect();
});
