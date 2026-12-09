import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Terminal } from "@xterm/xterm";
import { FitAddon } from "@xterm/addon-fit";
import "@xterm/xterm/css/xterm.css";
import { Plus, X } from "lucide-react";
import { api, errText } from "../lib/api";

function themeOf(): Record<string, string> {
  const css = getComputedStyle(document.documentElement);
  const v = (n: string, d: string) => css.getPropertyValue(n).trim() || d;
  const dark = document.documentElement.dataset.theme === "dark";
  return {
    background: v("--bg", dark ? "#1a1a1a" : "#ffffff"),
    foreground: v("--fg", dark ? "#e6e8eb" : "#1f2328"),
    cursor: v("--fg", dark ? "#e6e8eb" : "#1f2328"),
    selectionBackground: dark ? "rgba(255,255,255,0.25)" : "rgba(0,0,0,0.18)",
  };
}

/** One shell: its xterm view, fed by `term-out` events (and the kept output when it is shown again). */
function TermView({ id, active }: { id: string; active: boolean }) {
  const box = useRef<HTMLDivElement>(null);
  const term = useRef<Terminal | null>(null);
  const fit = useRef<FitAddon | null>(null);

  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const t = new Terminal({ fontFamily: 'ui-monospace, "SF Mono", Menlo, monospace', fontSize: 12.5, cursorBlink: true, scrollback: 5000, theme: themeOf(), allowProposedApi: false });
    const f = new FitAddon();
    t.loadAddon(f);
    t.open(el);
    term.current = t;
    fit.current = f;
    let ready = false;
    const pending: string[] = [];
    // The kept output first, then live output (anything that arrived meanwhile is queued).
    void api
      .termBuffer(id)
      .then((b) => {
        t.write(b);
        for (const p of pending) t.write(p);
        ready = true;
      })
      .catch(() => {
        ready = true;
      });
    const un = listen<{ id: string; data: string }>("term-out", (e) => {
      if (e.payload.id !== id) return;
      if (ready) t.write(e.payload.data);
      else pending.push(e.payload.data);
    });
    const unExit = listen<string>("term-exit", (e) => {
      if (e.payload === id) t.write("\r\n\x1b[2m[The shell ended. Close this tab or open a new one.]\x1b[0m\r\n");
    });
    const sub = t.onData((d) => void api.termWrite(id, d).catch(() => {}));
    const resize = () => {
      if (!el.offsetWidth || !el.offsetHeight) return;
      try {
        f.fit();
        void api.termResize(id, t.cols, t.rows).catch(() => {});
      } catch {
        /* not laid out yet */
      }
    };
    const ro = new ResizeObserver(() => requestAnimationFrame(resize));
    ro.observe(el);
    // Follow light/dark changes.
    const mo = new MutationObserver(() => (t.options.theme = themeOf()));
    mo.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    return () => {
      ro.disconnect();
      mo.disconnect();
      sub.dispose();
      void un.then((x) => x());
      void unExit.then((x) => x());
      t.dispose();
      term.current = null;
    };
  }, [id]);

  useEffect(() => {
    if (active) requestAnimationFrame(() => term.current?.focus());
  }, [active]);

  return <div ref={box} className="term-view" style={{ display: active ? "block" : "none" }} />;
}

export function TerminalPanel({ projectId, head, onError }: { projectId: string | null; head: React.ReactNode; onError: (m: string) => void }) {
  const [ids, setIds] = useState<string[] | null>(null);
  const [active, setActive] = useState<string | null>(null);
  const booted = useRef(false);

  async function openNew() {
    try {
      const id = await api.termOpen(projectId, 80, 24);
      setIds((v) => [...(v ?? []), id]);
      setActive(id);
    } catch (e) {
      onError(errText(e));
    }
  }

  // Shells keep running while the panel is hidden: show the ones there are, or start one.
  useEffect(() => {
    if (booted.current) return;
    booted.current = true;
    void api.termList().then((list) => {
      if (list.length) {
        setIds(list.map((t) => t.id));
        setActive(list[list.length - 1]!.id);
      } else {
        setIds([]);
        void openNew();
      }
    });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  function close(id: string) {
    void api.termClose(id);
    setIds((v) => {
      const next = (v ?? []).filter((x) => x !== id);
      if (active === id) setActive(next[next.length - 1] ?? null);
      return next;
    });
  }

  return (
    <aside className="browser-pane side-panel" aria-label="Terminal">
      {head}
      <div className="browser-tabs term-tabs" role="tablist" aria-label="Terminals">
        {(ids ?? []).map((id, i) => (
          <div key={id} className={`browser-tab${id === active ? " active" : ""}`}>
            <button role="tab" aria-selected={id === active} className="browser-tab-name" onClick={() => setActive(id)}>
              Terminal {i + 1}
            </button>
            <button className="browser-tab-close" aria-label={`Close terminal ${i + 1}`} title="Close (ends the shell)" onClick={() => close(id)}>
              <X size={13} />
            </button>
          </div>
        ))}
        <button className="icon-btn sm browser-tab-new" aria-label="New terminal" title="New terminal" onClick={() => void openNew()}>
          <Plus size={16} />
        </button>
      </div>
      <div className="term-wrap">
        {(ids ?? []).map((id) => (
          <TermView key={id} id={id} active={id === active} />
        ))}
        {ids && ids.length === 0 && (
          <div className="panel-empty">
            <p className="small muted">No terminal open.</p>
            <button className="btn sm" onClick={() => void openNew()}>
              <Plus size={14} /> New terminal
            </button>
          </div>
        )}
      </div>
    </aside>
  );
}
