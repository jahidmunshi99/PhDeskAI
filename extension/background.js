// BHAI for Chrome: lets the local BHAI app drive ONE tab of its own (in a blue "BHAI" tab group).
// It never reads or touches any other tab. BHAI asks the user before new sites, clicks and typing;
// pressing "Cancel" on Chrome's debugging bar stops it until the user clicks the extension icon.

const HOST = "com.biswashost.bhai";
const LOAD_TIMEOUT_MS = 20000;

let port = null;
let initJs = "";
let tabId = null;
let attached = false;
let paused = false;
let loading = false;
let loadWaiters = [];
let mainFrameId = null;
// Requests run one at a time, in order; BHAI can withdraw one that has not started ("cancel").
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

// ---------- connection to BHAI ----------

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
    port = null;
    queue = [];
    // BHAI went away: let go of the tab (removes Chrome's debugging bar).
    void detach();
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
    /* BHAI went away */
  }
}

function badge() {
  const on = !!port && !paused;
  chrome.action.setBadgeText({ text: paused ? "off" : on ? "" : "…" });
  chrome.action.setBadgeBackgroundColor({ color: paused ? "#d33" : "#0d6efd" });
  chrome.action.setTitle({ title: paused ? "BHAI for Chrome: stopped. Click to allow BHAI again." : on ? "BHAI for Chrome: connected" : "BHAI for Chrome: waiting for the BHAI app" });
}

async function onMessage(m) {
  if (!m || typeof m !== "object") return;
  if (m.ev === "offline") return; // the helper found no BHAI; we try again on the next alarm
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
    // A request never holds the queue longer than BHAI waits for it (a page script that never ends).
    while (queue.length) {
      const m = queue.shift();
      let timer;
      await Promise.race([run(m), new Promise((res) => (timer = setTimeout(res, 40000)))]);
      clearTimeout(timer);
    }
  } finally {
    busy = false;
  }
}

async function detach() {
  if (tabId != null && attached) {
    attached = false;
    try {
      await chrome.debugger.detach({ tabId });
    } catch {
      /* already gone */
    }
  }
}

function checkPaused() {
  if (paused) throw new Error("You stopped BHAI in Chrome. Click the BHAI extension icon to allow it again.");
}

async function run(m) {
  if (cancelled.delete(m.id)) return;
  try {
    checkPaused();
    let result = null;
    if (m.op === "navigate") result = await navigate(String(m.url || ""));
    else if (m.op === "back") result = await back();
    else if (m.op === "eval") result = await evaluate(String(m.js || ""));
    else if (m.op === "state") result = null;
    else throw new Error("unknown request");
    send({ id: m.id, ok: true, result, url: await currentUrl() });
  } catch (e) {
    send({ id: m.id, ok: false, error: String(e?.message || e), url: await currentUrl() });
  }
}

// ---------- the BHAI tab ----------

async function currentUrl() {
  if (tabId == null) return "";
  try {
    return (await chrome.tabs.get(tabId)).url || "";
  } catch {
    return "";
  }
}

async function ensureTab(create) {
  if (tabId != null) {
    try {
      await chrome.tabs.get(tabId);
    } catch {
      tabId = null;
      attached = false;
    }
  }
  if (tabId == null) {
    if (!create) throw new Error("No page is open in Chrome yet.");
    const tab = await chrome.tabs.create({ url: "about:blank", active: true });
    tabId = tab.id;
    try {
      const group = await chrome.tabs.group({ tabIds: [tabId] });
      await chrome.tabGroups.update(group, { title: "BHAI", color: "blue" });
    } catch {
      /* tab groups are optional */
    }
  }
  if (!attached) {
    checkPaused();
    await chrome.debugger.attach({ tabId }, "1.3");
    attached = true;
    await cdp("Page.enable");
    try {
      mainFrameId = (await cdp("Page.getFrameTree")).frameTree.frame.id;
    } catch {
      mainFrameId = null;
    }
    // BHAI's page guard (password-field check etc.) runs before the page's own scripts.
    if (initJs) await cdp("Page.addScriptToEvaluateOnNewDocument", { source: initJs });
  }
}

function cdp(method, params = {}) {
  checkPaused();
  return chrome.debugger.sendCommand({ tabId }, method, params);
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

async function navigate(url) {
  if (!/^https?:\/\//i.test(url)) throw new Error("Only http and https pages can be opened.");
  await ensureTab(true);
  loading = true;
  const wait = waitLoad();
  const r = await cdp("Page.navigate", { url });
  if (r && r.errorText) {
    loading = false;
    throw new Error(`Chrome could not open the page: ${r.errorText}`);
  }
  await wait;
  return null;
}

async function back() {
  await ensureTab(false);
  await cdp("Runtime.evaluate", { expression: "history.back()" });
  await sleep(500);
  if (loading) await waitLoad();
  return null;
}

async function evaluate(js) {
  await ensureTab(false);
  // No synthetic user gesture: a page's own code that runs during a read must not gain popup/gesture powers.
  const r = await cdp("Runtime.evaluate", { expression: js, returnByValue: true, awaitPromise: true, userGesture: false, timeout: 30000 });
  if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text || "script error");
  // A click or Enter may start loading a new page: give it time to arrive.
  await sleep(600);
  if (loading) await waitLoad();
  return r.result?.value ?? null;
}

chrome.debugger.onEvent.addListener((source, method, params) => {
  if (source.tabId !== tabId) return;
  // Only the top page counts (an iframe loading later must not stall BHAI).
  if (method === "Page.frameNavigated" && params?.frame && !params.frame.parentId) mainFrameId = params.frame.id;
  if (method === "Page.frameStartedLoading" && mainFrameId && params?.frameId === mainFrameId) loading = true;
  if (method === "Page.loadEventFired") {
    loading = false;
    for (const w of [...loadWaiters]) w();
  }
});

chrome.debugger.onDetach.addListener((source, reason) => {
  if (source.tabId !== tabId) return;
  attached = false;
  // "Cancel" on Chrome's bar is the user saying stop: respect it until they click the icon.
  if (reason === "canceled_by_user") {
    setPaused(true);
    queue = [];
    port?.disconnect();
    port = null;
    badge();
  }
});

chrome.tabs.onRemoved.addListener((id) => {
  if (id === tabId) {
    tabId = null;
    attached = false;
  }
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
chrome.alarms.create("bhai-connect", { periodInMinutes: 0.5 });
chrome.alarms.onAlarm.addListener((a) => a.name === "bhai-connect" && void connect());
void ready.then(() => {
  badge();
  void connect();
});
