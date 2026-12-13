import { useEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

/**
 * Windows "Take a screenshot": PhDeskAI's window covers the screen and shows the picture of it (taken just
 * before); the user drags the part they want. Enter or "Whole screen" keeps all of it, Esc cancels.
 * `onDone` gets the cropped PNG (data URL) or null.
 */
export function ScreenPick({ url, onDone }: { url: string; onDone: (png: string | null) => void }) {
  const box = useRef<HTMLDivElement>(null);
  const img = useRef<HTMLImageElement>(null);
  const [start, setStart] = useState<{ x: number; y: number } | null>(null);
  const [rect, setRect] = useState<{ x: number; y: number; w: number; h: number } | null>(null);
  const finished = useRef(false);

  function finish(png: string | null) {
    if (finished.current) return;
    finished.current = true;
    onDone(png);
  }

  /** The chosen part (window pixels) cut out of the full picture (screen pixels). */
  function crop(r: { x: number; y: number; w: number; h: number } | null) {
    const i = img.current;
    if (!i || !i.naturalWidth) return finish(null);
    const view = i.getBoundingClientRect();
    const sx = i.naturalWidth / view.width;
    const sy = i.naturalHeight / view.height;
    const part = r ?? { x: 0, y: 0, w: view.width, h: view.height };
    const w = Math.max(1, Math.round(part.w * sx));
    const h = Math.max(1, Math.round(part.h * sy));
    const c = document.createElement("canvas");
    c.width = w;
    c.height = h;
    const ctx = c.getContext("2d");
    if (!ctx) return finish(null);
    ctx.drawImage(i, Math.round(part.x * sx), Math.round(part.y * sy), w, h, 0, 0, w, h);
    finish(c.toDataURL("image/png"));
  }

  useEffect(() => {
    box.current?.focus();
  }, []);

  const at = (e: React.PointerEvent) => ({ x: Math.max(0, e.clientX), y: Math.max(0, e.clientY) });

  return createPortal(
    <div
      ref={box}
      className="screen-pick"
      tabIndex={-1}
      role="dialog"
      aria-label="Drag to choose the part of the screen"
      onKeyDown={(e) => {
        if (e.key === "Escape") {
          e.preventDefault();
          finish(null);
        } else if (e.key === "Enter") {
          e.preventDefault();
          crop(rect);
        }
      }}
      onPointerDown={(e) => {
        if (e.button !== 0 || (e.target as HTMLElement).closest(".screen-pick-bar")) return;
        (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
        setStart(at(e));
        setRect(null);
      }}
      onPointerMove={(e) => {
        if (!start) return;
        const p = at(e);
        setRect({ x: Math.min(start.x, p.x), y: Math.min(start.y, p.y), w: Math.abs(p.x - start.x), h: Math.abs(p.y - start.y) });
      }}
      onPointerUp={() => {
        if (!start) return;
        setStart(null);
        // A click without a drag chooses nothing (the bar's buttons decide then).
        if (rect && rect.w >= 4 && rect.h >= 4) crop(rect);
        else setRect(null);
      }}
    >
      <img ref={img} src={url} alt="" draggable={false} className="screen-pick-img" />
      {rect && <div className="screen-pick-rect" style={{ left: rect.x, top: rect.y, width: rect.w, height: rect.h }} />}
      {!start && (
        <div className="screen-pick-bar">
          <span className="small">Drag to choose a part of the screen</span>
          <button className="btn sm" onClick={() => crop(null)}>
            Whole screen
          </button>
          <button className="btn sm" onClick={() => finish(null)}>
            Cancel (Esc)
          </button>
        </div>
      )}
    </div>,
    document.body,
  );
}
