import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { ArrowLeft, ArrowRight, ChevronDown, Globe, Loader2, MoreHorizontal, PanelRight, Plus, RotateCw, Server, X } from "lucide-react";
import { CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu } from "@tauri-apps/api/menu";
import { LogicalPosition } from "@tauri-apps/api/dpi";
import { api, errText } from "../lib/api";
import { keys } from "../lib/platform";
import type { BrowserState, DevServer, DevServerForm, PageView } from "../lib/types";

/** Where the side panel sits. */
export type PanelPos = "right" | "left" | "bottom";

const SIZES: [string, PageView][] = [
  ["Desktop (normal)", {}],
  ["Mobile · 375 × 812", { width: 375, height: 812 }],
  ["Tablet · 768 × 1024", { width: 768, height: 1024 }],
];

interface Props {
  /** A dialog or drawer is over the window: the page (a native view on top of everything) must hide. */
  suspended: boolean;
  onHide: () => void;
  /** Show the panel list (switch to another panel). */
  onMenu: () => void;
  onError: (msg: string) => void;
  /** Asks the user to confirm (PhDeskAI's own dialog). */
  onConfirm: (title: string, text: string, action: string, onYes: () => void) => void;
  pos: PanelPos;
  onPos: (p: PanelPos) => void;
  expanded: boolean;
  onExpand: (on: boolean) => void;
  /** False in a narrow window (the panel is a drawer there). */
  canPlace: boolean;
  /** The chat's project (its dev servers are in the Servers menu); null in a plain chat. */
  project: { id: string; name: string } | null;
}

/**
 * The browser panel. The page itself is a separate native web view (with its own cookies) that PhDeskAI places
 * over the `.browser-page` box below; this component draws the bar and reports where that box is.
 */
export function BrowserPane({ suspended, onHide, onMenu, onError, onConfirm, pos, onPos, expanded, onExpand, canPlace, project }: Props) {
  const [form, setForm] = useState<(DevServerForm & { portText: string }) | null>(null);
  const [st, setSt] = useState<BrowserState>({ open: false, url: "", title: "", loading: false, tabs: [], active: null, view: {}, user_view: {} });
  const [custom, setCustom] = useState<{ w: string; h: string } | null>(null);
  const [addr, setAddr] = useState("");
  const [editing, setEditing] = useState(false);
  const page = useRef<HTMLDivElement>(null);
  const addrRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    void api.browserState().then(setSt).catch(() => {});
    const un = listen<BrowserState>("browser-state", (e) => setSt(e.payload));
    return () => {
      void un.then((f) => f());
    };
  }, []);

  useEffect(() => {
    if (!editing) setAddr(st.url);
  }, [st.url, editing]);

  // Report the page box's position (window coordinates, CSS px) whenever it moves or resizes.
  useLayoutEffect(() => {
    const el = page.current;
    if (!el) return;
    let raf = 0;
    const report = () => {
      cancelAnimationFrame(raf);
      raf = requestAnimationFrame(() => {
        const r = el.getBoundingClientRect();
        void api.browserLayout(suspended || r.width < 2 ? null : { x: r.left, y: r.top, w: r.width, h: r.height, vh: window.innerHeight }).catch(() => {});
      });
    };
    report();
    const ro = new ResizeObserver(report);
    ro.observe(el);
    window.addEventListener("resize", report);
    return () => {
      cancelAnimationFrame(raf);
      ro.disconnect();
      window.removeEventListener("resize", report);
    };
  }, [suspended]);

  // Hidden pane = hidden page.
  useEffect(() => () => void api.browserLayout(null).catch(() => {}), []);

  async function go() {
    setEditing(false);
    if (!addr.trim()) return;
    try {
      await api.browserGo(addr.trim());
    } catch (e) {
      onError(errText(e));
    }
  }

  const nav = (a: "back" | "forward" | "reload") => void api.browserNav(a).catch((e) => onError(errText(e)));
  const tabName = (t: { title: string; url: string }) => t.title.trim() || t.url.replace(/^https?:\/\//, "").replace(/\/$/, "") || "New tab";

  // A native menu: it opens over the page (an HTML menu would sit under the page's native view).
  async function moreMenu(btn: HTMLElement) {
    const run = (f: () => Promise<unknown>) => () => void f().catch((e) => onError(errText(e)));
    try {
      const uv = st.user_view;
      const setView = (v: PageView) => void api.browserSetView(v).catch((e) => onError(errText(e)));
      const same = (a: PageView, b: PageView) => (a.width ?? 0) === (b.width ?? 0) && (a.height ?? 0) === (b.height ?? 0);
      const isCustom = !!uv.width && !SIZES.some(([, s]) => same(s, uv));
      const sizeMenu = await Submenu.new({
        text: "Page size",
        items: [
          ...(await Promise.all(SIZES.map(([text, s]) => CheckMenuItem.new({ text, checked: same(s, uv), action: () => setView({ ...s, scheme: uv.scheme }) })))),
          await CheckMenuItem.new({ text: isCustom ? `Custom · ${uv.width} × ${uv.height}…` : "Custom…", checked: isCustom, action: () => setCustom({ w: String(uv.width ?? 1280), h: String(uv.height ?? 800) }) }),
        ],
      });
      const schemeMenu = await Submenu.new({
        text: "Colours",
        items: await Promise.all(
          (
            [
              ["System", undefined],
              ["Light", "light"],
              ["Dark", "dark"],
            ] as const
          ).map(([text, s]) => CheckMenuItem.new({ text, checked: (uv.scheme ?? undefined) === s, action: () => setView({ width: uv.width, height: uv.height, scheme: s }) })),
        ),
      });
      const placeItems = canPlace
        ? [
            await Submenu.new({
              text: "Move panel to",
              items: await Promise.all(
                (
                  [
                    ["Right", "right"],
                    ["Left", "left"],
                    ["Bottom", "bottom"],
                  ] as const
                ).map(([text, p]) => CheckMenuItem.new({ text, checked: pos === p, action: () => onPos(p) })),
              ),
            }),
            await MenuItem.new({ text: expanded ? "Restore panel" : "Expand panel", accelerator: "Shift+CmdOrCtrl+\\", action: () => onExpand(!expanded) }),
          ]
        : [];
      const items = [
        await MenuItem.new({ text: "New tab", action: () => void newTab() }),
        await MenuItem.new({ text: "Copy link", enabled: !!st.url, action: run(() => navigator.clipboard.writeText(st.url)) }),
        await MenuItem.new({ text: "Open in your browser", enabled: !!st.url, action: run(api.browserOpenExternal) }),
        await MenuItem.new({ text: "Save screenshot…", enabled: !!st.url, action: run(api.browserSaveScreenshot) }),
        await PredefinedMenuItem.new({ item: "Separator" }),
        sizeMenu,
        schemeMenu,
        ...placeItems,
        await PredefinedMenuItem.new({ item: "Separator" }),
        await MenuItem.new({ text: "Close other tabs", enabled: st.tabs.length > 1, action: run(api.browserCloseOthers) }),
        await MenuItem.new({ text: "Close all tabs", enabled: st.tabs.length > 0, action: run(api.browserClose) }),
        await PredefinedMenuItem.new({ item: "Separator" }),
        await MenuItem.new({
          text: "Clear browsing data…",
          action: () =>
            onConfirm("Clear browsing data?", "PhDeskAI's browser forgets its sign-ins, cookies, cache and site data. Your other browsers are not touched.", "Clear", run(api.browserClearData)),
        }),
      ];
      const m = await Menu.new({ items });
      // Under the button, right-aligned with it (window coordinates: the title bar sits above PhDeskAI's page).
      const r = btn.getBoundingClientRect();
      const top = Math.max(0, window.outerHeight - window.innerHeight);
      await m.popup(new LogicalPosition(Math.max(0, r.right - 230), r.bottom + top + 4));
    } catch (e) {
      onError(errText(e));
    }
  }

  /** Opens a server's page in this panel once its port answers (up to a minute). */
  async function openWhenUp(pid: string, id: string) {
    for (let i = 0; i < 60; i++) {
      const s = (await api.devserversList(pid).catch(() => [] as DevServer[])).find((x) => x.id === id);
      if (!s || !s.running) return;
      if (s.answering) {
        await api.browserGo(s.url).catch((e) => onError(errText(e)));
        return;
      }
      await new Promise((r) => setTimeout(r, 1000));
    }
  }

  async function startServer(pid: string, s: DevServer, approve: string | null = null) {
    try {
      const r = await api.devserversStart(pid, s.id, approve);
      if (r.needs_ok) {
        onConfirm(
          `Run "${s.name}"?`,
          `This server comes from the project's .claude/launch.json, not from you. It runs this command in ${r.folder ? `the folder ${r.folder}` : "the project folder"}:\n\n${r.needs_ok}\n\nPhDeskAI asks once, and again if the command changes.`,
          "Run",
          () => void startServer(pid, s, r.key ?? null),
        );
        return;
      }
      void openWhenUp(pid, s.id);
    } catch (e) {
      onError(errText(e));
    }
  }

  async function serversMenu(btn: HTMLElement) {
    if (!project) return;
    const pid = project.id;
    try {
      const list = await api.devserversList(pid);
      const items: (MenuItem | PredefinedMenuItem | Submenu)[] = [];
      for (const s of list) {
        const sub: (MenuItem | PredefinedMenuItem)[] = [
          s.running
            ? await MenuItem.new({ text: "Stop", action: () => void api.devserversStop(pid, s.id).catch((e) => onError(errText(e))) })
            : await MenuItem.new({ text: "Start", action: () => void startServer(pid, s) }),
          await MenuItem.new({ text: `Open ${s.url.replace(/\/$/, "")}`, enabled: s.answering, action: () => void api.browserGo(s.url).catch((e) => onError(errText(e))) }),
        ];
        if (s.source === "saved") {
          sub.push(await PredefinedMenuItem.new({ item: "Separator" }));
          sub.push(await MenuItem.new({ text: "Edit…", action: () => setForm({ id: s.id, name: s.name, command: s.command, port: s.port, folder: s.folder, portText: String(s.port) }) }));
          sub.push(
            await MenuItem.new({
              text: "Remove",
              action: () => onConfirm(`Remove "${s.name}"?`, "PhDeskAI forgets this server (stopping it if it runs). Your project files are not touched.", "Remove", () => void api.devserversDelete(pid, s.id).catch((e) => onError(errText(e)))),
            }),
          );
        }
        const state = s.running ? (s.answering ? "running" : "starting…") : s.answering ? "port in use" : "stopped";
        items.push(await Submenu.new({ text: `${s.running ? "● " : ""}${s.name} · ${s.port} — ${state}${s.source === "launch.json" ? " (launch.json)" : ""}`, items: sub }));
      }
      if (list.length === 0) items.push(await MenuItem.new({ text: "No servers yet", enabled: false }));
      items.push(await PredefinedMenuItem.new({ item: "Separator" }));
      items.push(
        await MenuItem.new({
          text: "Stop all",
          enabled: list.some((s) => s.running),
          action: () => void api.devserversStop(pid, null).catch((e) => onError(errText(e))),
        }),
      );
      items.push(await MenuItem.new({ text: "Add server…", action: () => setForm({ name: "", command: "", port: 0, folder: "", portText: "" }) }));
      const m = await Menu.new({ items });
      const r = btn.getBoundingClientRect();
      const top = Math.max(0, window.outerHeight - window.innerHeight);
      await m.popup(new LogicalPosition(Math.max(0, r.right - 260), r.bottom + top + 4));
    } catch (e) {
      onError(errText(e));
    }
  }

  async function saveForm() {
    if (!form || !project) return;
    const port = Math.round(Number(form.portText));
    if (!(port >= 1 && port <= 65535)) {
      onError("The port must be a number from 1 to 65535.");
      return;
    }
    try {
      await api.devserversSave(project.id, { id: form.id, name: form.name, command: form.command, port, folder: form.folder });
      setForm(null);
    } catch (e) {
      onError(errText(e));
    }
  }

  async function newTab() {
    try {
      await api.browserNewTab();
      setAddr("");
      setEditing(true);
      requestAnimationFrame(() => addrRef.current?.focus());
    } catch (e) {
      onError(errText(e));
    }
  }

  return (
    <aside className="browser-pane" aria-label="Browser">
      <div className="browser-top">
        <button className="icon-btn sm panel-switch-mini" aria-label="Browser: show another panel" title="Show another panel" onClick={onMenu}>
          <Globe size={15} />
          <ChevronDown size={12} />
        </button>
      <div className="browser-tabs" role="tablist" aria-label="Tabs">
        {st.tabs.map((t) => (
          <div key={t.id} className={`browser-tab${t.id === st.active ? " active" : ""}`} title={t.url || tabName(t)}>
            <button role="tab" aria-selected={t.id === st.active} className="browser-tab-name" onClick={() => void api.browserSelectTab(t.id).catch((e) => onError(errText(e)))}>
              {tabName(t)}
            </button>
            <button className="browser-tab-close" aria-label={`Close ${tabName(t)}`} title="Close tab" onClick={() => void api.browserCloseTab(t.id).catch(() => {})}>
              <X size={13} />
            </button>
          </div>
        ))}
        <button className="icon-btn sm browser-tab-new" aria-label="New tab" title="New tab" onClick={() => void newTab()}>
          <Plus size={16} />
        </button>
      </div>
        <button className="icon-btn browser-hide on" aria-label="Hide side panel" aria-pressed title={`Hide side panel (${keys("⌘.")})`} onClick={onHide}>
          <PanelRight size={18} />
        </button>
      </div>
      <div className="browser-bar">
        <button className="icon-btn sm" aria-label="Back" title="Back" disabled={!st.open} onClick={() => nav("back")}>
          <ArrowLeft size={16} />
        </button>
        <button className="icon-btn sm" aria-label="Forward" title="Forward" disabled={!st.open} onClick={() => nav("forward")}>
          <ArrowRight size={16} />
        </button>
        <button className="icon-btn sm" aria-label="Reload" title="Reload" disabled={!st.open} onClick={() => nav("reload")}>
          {st.loading ? <Loader2 size={15} className="spin" /> : <RotateCw size={15} />}
        </button>
        <input
          ref={addrRef}
          className="browser-addr"
          aria-label="Address"
          placeholder="Search or type an address"
          spellCheck={false}
          value={addr}
          onFocus={(e) => {
            setEditing(true);
            e.target.select();
          }}
          onBlur={() => setEditing(false)}
          onChange={(e) => setAddr(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") void go();
            if (e.key === "Escape") {
              e.stopPropagation();
              setEditing(false);
              setAddr(st.url);
              (e.target as HTMLInputElement).blur();
            }
          }}
        />
        {project && (
          <button className="icon-btn sm" aria-label={`Dev servers of ${project.name}`} title="Dev servers" onClick={(e) => void serversMenu(e.currentTarget)}>
            <Server size={15} />
          </button>
        )}
        <button className="icon-btn sm" aria-label="More browser options" title="More" onClick={(e) => void moreMenu(e.currentTarget)}>
          <MoreHorizontal size={16} />
        </button>
      </div>
      {form && project && (
        <form
          className="browser-server-form"
          onSubmit={(e) => {
            e.preventDefault();
            void saveForm();
          }}
        >
          <div className="small muted">{form.id ? "Edit server" : `New dev server for ${project.name}`}</div>
          <label className="field">
            <span className="small">Name</span>
            <input className="input" value={form.name} placeholder="web" onChange={(e) => setForm({ ...form, name: e.target.value })} />
          </label>
          <label className="field">
            <span className="small">Command</span>
            <input className="input mono" value={form.command} placeholder="npm run dev" spellCheck={false} onChange={(e) => setForm({ ...form, command: e.target.value })} />
          </label>
          <div className="browser-server-row">
            <label className="field">
              <span className="small">Port</span>
              <input className="input" inputMode="numeric" value={form.portText} placeholder="3000" onChange={(e) => setForm({ ...form, portText: e.target.value })} />
            </label>
            <label className="field">
              <span className="small">Folder (optional)</span>
              <input className="input" value={form.folder} placeholder="inside the project" spellCheck={false} onChange={(e) => setForm({ ...form, folder: e.target.value })} />
            </label>
          </div>
          <div className="browser-server-row end">
            <button type="button" className="btn sm" onClick={() => setForm(null)}>
              Cancel
            </button>
            <button type="submit" className="btn sm primary">
              Save
            </button>
          </div>
        </form>
      )}
      {custom && (
        <form
          className="browser-custom"
          onSubmit={(e) => {
            e.preventDefault();
            const w = Math.round(Number(custom.w));
            const h = Math.round(Number(custom.h));
            if (!(w >= 200 && w <= 3840 && h >= 200 && h <= 4000)) {
              onError("Width 200–3840 and height 200–4000 pixels.");
              return;
            }
            setCustom(null);
            void api.browserSetView({ width: w, height: h, scheme: st.user_view.scheme }).catch((er) => onError(errText(er)));
          }}
        >
          <label>
            <span className="sr-only">Width</span>
            <input className="input" inputMode="numeric" aria-label="Width" value={custom.w} onChange={(e) => setCustom({ ...custom, w: e.target.value })} />
          </label>
          <span aria-hidden>×</span>
          <label>
            <span className="sr-only">Height</span>
            <input className="input" inputMode="numeric" aria-label="Height" value={custom.h} onChange={(e) => setCustom({ ...custom, h: e.target.value })} />
          </label>
          <button type="submit" className="btn sm primary">
            Apply
          </button>
          <button type="button" className="btn sm" onClick={() => setCustom(null)}>
            Cancel
          </button>
        </form>
      )}
      {(st.view.width || st.view.scheme) && (
        <div className="browser-viewnote small muted">
          <span>
            Showing {st.view.width ? `${st.view.width} × ${st.view.height}` : "normal size"}
            {st.view.scheme ? `, ${st.view.scheme}` : ""}
            {st.view.width !== st.user_view.width || st.view.scheme !== st.user_view.scheme ? " (set by the AI until its answer ends)" : ""}
          </span>
          {st.view.width === st.user_view.width && st.view.scheme === st.user_view.scheme && (
            <button type="button" className="btn sm" onClick={() => void api.browserSetView({}).catch((e) => onError(errText(e)))}>
              Normal
            </button>
          )}
        </div>
      )}
      <div className="browser-page" ref={page}>
        {!st.open && (
          <div className="browser-empty">
            <Globe size={28} />
            <p>PhDeskAI's browser</p>
            <p className="small muted">Pages the AI opens show here. It has its own sign-ins, separate from your other browsers. Type an address above to open one yourself.</p>
          </div>
        )}
      </div>
    </aside>
  );
}
