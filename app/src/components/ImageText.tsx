import { useEffect, useRef, useState } from "react";
import type { TextOverlay } from "../lib/types";
import { useComposed } from "../lib/overlay";
import { Modal } from "./Dialogs";

const COLORS = ["#ffffff", "#111111", "#ffd400", "#ff3b30", "#0d6efd", "#22c55e", "#ff7ab6"];
const SPOTS: { label: string; y: number }[] = [
  { label: "Top", y: 0.16 },
  { label: "Middle", y: 0.5 },
  { label: "Bottom", y: 0.84 },
];

/**
 * Words on a drawn picture: typed here, drawn by PhDeskAI with a real font (the image model can't write Bangla).
 * Drag on the picture to move them. The picture itself is never changed; Save keeps the words with it.
 */
export function ImageText({ url, initial, onSave, onClose }: { url: string; initial: TextOverlay | null; onSave: (o: TextOverlay | null) => void; onClose: () => void }) {
  const [o, setO] = useState<TextOverlay>(initial ?? { text: "", x: 0.5, y: 0.16, size: 0.08, color: "#ffffff", shadow: true });
  // The preview redraws a moment after the last change, not on every keystroke (each redraw is a full-size picture).
  const [shown, setShown] = useState(o);
  useEffect(() => {
    const t = setTimeout(() => setShown(o), 120);
    return () => clearTimeout(t);
  }, [o]);
  const preview = useComposed(url, shown.text.trim() ? shown : null);
  const box = useRef<HTMLDivElement>(null);
  const dragging = useRef(false);
  const set = (p: Partial<TextOverlay>) => setO((cur) => ({ ...cur, ...p }));
  const moveTo = (e: React.PointerEvent) => {
    const r = box.current?.getBoundingClientRect();
    if (!r || !r.width || !r.height) return;
    const clamp = (v: number) => Math.min(1, Math.max(0, v));
    set({ x: clamp((e.clientX - r.left) / r.width), y: clamp((e.clientY - r.top) / r.height) });
  };
  const tooLong = o.text.length > 300;
  return (
    <Modal title={initial ? "Edit text on picture" : "Add text to picture"} wide onClose={onClose}>
      <div
        ref={box}
        className="itext-preview"
        title="Drag to move the text"
        onPointerDown={(e) => {
          dragging.current = true;
          (e.currentTarget as HTMLElement).setPointerCapture(e.pointerId);
          moveTo(e);
        }}
        onPointerMove={(e) => dragging.current && moveTo(e)}
        onPointerUp={() => (dragging.current = false)}
        onPointerCancel={() => (dragging.current = false)}
      >
        <img src={preview} alt="" draggable={false} />
      </div>
      <p className="muted small">Drag on the picture to move the text. Any language works, including Bangla.</p>
      <textarea className="input itext-text" rows={2} autoFocus value={o.text} maxLength={300} placeholder="Words to write on the picture" onChange={(e) => set({ text: e.target.value })} />
      <div className="itext-row">
        <span className="itext-label">Size</span>
        <input type="range" min={0.03} max={0.2} step={0.005} value={o.size} onChange={(e) => set({ size: Number(e.target.value) })} aria-label="Text size" />
      </div>
      <div className="itext-row">
        <span className="itext-label">Place</span>
        {SPOTS.map((s) => (
          <button key={s.label} type="button" className={`btn sm ${Math.abs(o.y - s.y) < 0.02 && Math.abs(o.x - 0.5) < 0.02 ? "primary" : ""}`} onClick={() => set({ x: 0.5, y: s.y })}>
            {s.label}
          </button>
        ))}
      </div>
      <div className="itext-row">
        <span className="itext-label">Colour</span>
        {COLORS.map((c) => (
          <button key={c} type="button" className={`itext-swatch ${o.color === c ? "on" : ""}`} style={{ background: c }} aria-label={`Colour ${c}`} aria-pressed={o.color === c} onClick={() => set({ color: c })} />
        ))}
        <input type="color" className="itext-pick" value={o.color} onChange={(e) => set({ color: e.target.value })} aria-label="Any colour" />
      </div>
      <label className="itext-row check">
        <input type="checkbox" checked={o.shadow} onChange={(e) => set({ shadow: e.target.checked })} /> Outline and shadow (easier to read)
      </label>
      <div className="modal-actions">
        {initial && (
          <button
            className="btn ghost danger-text"
            onClick={() => {
              onSave(null);
              onClose();
            }}
          >
            Remove text
          </button>
        )}
        <span className="grow" />
        <button className="btn" onClick={onClose}>
          Cancel
        </button>
        <button
          className="btn primary"
          disabled={!o.text.trim() || tooLong}
          onClick={() => {
            onSave({ ...o, text: o.text.trim() });
            onClose();
          }}
        >
          Save
        </button>
      </div>
    </Modal>
  );
}
