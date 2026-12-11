import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { ArrowLeft, ArrowRight, ChevronDown, Globe, Loader2, MoreHorizontal, PanelRight, Plus, RotateCw, X } from "lucide-react";
import { Menu, MenuItem, PredefinedMenuItem } from "@tauri-apps/api/menu";
import { LogicalPosition } from "@tauri-apps/api/dpi";
import { api, errText } from "../lib/api";
import { keys } from "../lib/platform";
import type { BrowserState } from "../lib/types";

interface Props {
  /** A dialog or drawer is over the window: the page (a native view on top of everything) must hide. */
  suspended: boolean;
  onHide: () => void;
  /** Show the panel list (switch to another panel). */
  onMenu: () => void;
  onError: (msg: string) => void;
  /** Asks the user to confirm (BHAI's own dialog). */
  onConfirm: (title: string, text: string, action: string, onYes: () => void) => void;
}

/**
 * The browser panel. The page itself is a separate native web view (with its own cookies) that BHAI places
 * over the `.browser-page` box below; this component draws the bar and reports where that box is.
 */
export function BrowserPane({ suspended, onHide, onMenu, onError, onConfirm }: Props) {
  const [st, setSt] = useState<BrowserState>({ open: false, url: "", title: "", loading: false, tabs: [], active: null });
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
      const items = [
        await MenuItem.new({ text: "New tab", action: () => void newTab() }),
        await MenuItem.new({ text: "Copy link", enabled: !!st.url, action: run(() => navigator.clipboard.writeText(st.url)) }),
        await MenuItem.new({ text: "Open in your browser", enabled: !!st.url, action: run(api.browserOpenExternal) }),
        await MenuItem.new({ text: "Save screenshot…", enabled: !!st.url, action: run(api.browserSaveScreenshot) }),
        await PredefinedMenuItem.new({ item: "Separator" }),
        await MenuItem.new({ text: "Close other tabs", enabled: st.tabs.length > 1, action: run(api.browserCloseOthers) }),
        await MenuItem.new({ text: "Close all tabs", enabled: st.tabs.length > 0, action: run(api.browserClose) }),
        await PredefinedMenuItem.new({ item: "Separator" }),
        await MenuItem.new({
          text: "Clear browsing data…",
          action: () =>
            onConfirm("Clear browsing data?", "BHAI's browser forgets its sign-ins, cookies, cache and site data. Your other browsers are not touched.", "Clear", run(api.browserClearData)),
        }),
      ];
      const m = await Menu.new({ items });
      // Under the button, right-aligned with it (window coordinates: the title bar sits above BHAI's page).
      const r = btn.getBoundingClientRect();
      const top = Math.max(0, window.outerHeight - window.innerHeight);
      await m.popup(new LogicalPosition(Math.max(0, r.right - 230), r.bottom + top + 4));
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
        <button className="icon-btn sm" aria-label="More browser options" title="More" onClick={(e) => void moreMenu(e.currentTarget)}>
          <MoreHorizontal size={16} />
        </button>
      </div>
      <div className="browser-page" ref={page}>
        {!st.open && (
          <div className="browser-empty">
            <Globe size={28} />
            <p>BHAI's browser</p>
            <p className="small muted">Pages the AI opens show here. It has its own sign-ins, separate from your other browsers. Type an address above to open one yourself.</p>
          </div>
        )}
      </div>
    </aside>
  );
}
