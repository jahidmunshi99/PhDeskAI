import { useRef } from "react";

/** A drag handle on a panel's edge. "left" panels grow when dragged right, "right" panels when dragged left, "bottom" panels when dragged up.
 *  Double-click resets; arrow keys move it 16 px for keyboard users. */
export function Splitter({
  side,
  width,
  min,
  max,
  reset,
  onChange,
  onDrag,
  label,
}: {
  side: "left" | "right" | "bottom";
  width: number;
  min: number;
  max: number;
  reset: number;
  onChange: (w: number) => void;
  onDrag: (dragging: boolean) => void;
  label: string;
}) {
  const start = useRef<{ x: number; w: number } | null>(null);
  const clamp = (w: number) => Math.round(Math.min(Math.max(w, min), Math.max(min, max)));
  return (
    <div
      className={`splitter splitter-${side}`}
      role="separator"
      aria-orientation={side === "bottom" ? "horizontal" : "vertical"}
      aria-label={label}
      aria-valuenow={width}
      aria-valuemin={min}
      aria-valuemax={max}
      tabIndex={0}
      title="Drag to resize · double-click to reset"
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        e.preventDefault();
        e.currentTarget.setPointerCapture(e.pointerId);
        start.current = { x: side === "bottom" ? e.clientY : e.clientX, w: width };
        document.body.classList.add("resizing");
        onDrag(true);
      }}
      onPointerMove={(e) => {
        const s = start.current;
        if (!s) return;
        const dx = (side === "bottom" ? e.clientY : e.clientX) - s.x;
        onChange(clamp(side === "left" ? s.w + dx : s.w - dx));
      }}
      onPointerUp={(e) => {
        if (!start.current) return;
        start.current = null;
        e.currentTarget.releasePointerCapture(e.pointerId);
        document.body.classList.remove("resizing");
        onDrag(false);
      }}
      onPointerCancel={() => {
        start.current = null;
        document.body.classList.remove("resizing");
        onDrag(false);
      }}
      onDoubleClick={() => onChange(clamp(reset))}
      onKeyDown={(e) => {
        const step = e.key === "ArrowLeft" || e.key === "ArrowUp" ? -16 : e.key === "ArrowRight" || e.key === "ArrowDown" ? 16 : 0;
        if (!step) return;
        e.preventDefault();
        onChange(clamp(side === "left" ? width + step : width - step));
      }}
    />
  );
}
