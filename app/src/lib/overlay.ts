import { useEffect, useState } from "react";
import type { TextOverlay } from "./types";

/**
 * Fonts that shape Bangla (and other scripts) correctly: macOS first, then Windows (Nirmala UI) and Linux, then
 * PhDeskAI's own bundled Noto Sans Bengali (styles.css @font-face, Bengali letters only) for systems with none.
 */
export const OVERLAY_FONT = `"Kohinoor Bangla", "Bangla Sangam MN", "Nirmala UI", "Noto Sans Bengali", "PhDeskAI Noto Sans Bengali", "Hiragino Sans", system-ui, sans-serif`;

const cache = new Map<string, Promise<string>>();

function load(url: string): Promise<HTMLImageElement> {
  return new Promise((ok, bad) => {
    const i = new Image();
    i.onload = () => ok(i);
    i.onerror = () => bad(new Error("could not read the picture"));
    i.src = url;
  });
}

/** The same limits as the Rust side (TextOverlay::check): a saved chat file could hold anything. */
function sane(o: TextOverlay | null | undefined): TextOverlay | null {
  if (!o || typeof o.text !== "string") return null;
  const text = o.text.trim().slice(0, 300).split("\n").slice(0, 12).join("\n");
  if (!text) return null;
  const num = (v: unknown, lo: number, hi: number, d: number) => (typeof v === "number" && Number.isFinite(v) ? Math.min(hi, Math.max(lo, v)) : d);
  const color = typeof o.color === "string" && /^#[0-9a-fA-F]{6}$/.test(o.color) ? o.color : "#ffffff";
  return { text, x: num(o.x, 0, 1, 0.5), y: num(o.y, 0, 1, 0.16), size: num(o.size, 0.02, 0.3, 0.08), color, shadow: o.shadow !== false };
}

/** Breaks the text into lines: the user's own line breaks, then words wrapped to `max` pixels. */
function lines(ctx: CanvasRenderingContext2D, text: string, max: number): string[] {
  const out: string[] = [];
  for (const para of text.split("\n")) {
    let line = "";
    for (const word of para.split(/\s+/).filter(Boolean)) {
      const next = line ? `${line} ${word}` : word;
      if (line && ctx.measureText(next).width > max) {
        out.push(line);
        line = word;
      } else line = next;
    }
    out.push(line);
  }
  return out;
}

/**
 * The picture with its words drawn on, as a PNG data URL. One function for the chat view, the editor, Open and
 * Save, so all four show the same thing. The browser engine shapes the text (Bangla conjuncts come out right).
 */
export async function compose(url: string, raw: TextOverlay | null | undefined): Promise<string> {
  const o = sane(raw);
  if (!o) return url;
  const img = await load(url);
  await document.fonts.load(`700 40px ${OVERLAY_FONT}`, o.text).catch(() => {});
  const w = img.naturalWidth;
  const h = img.naturalHeight;
  const c = document.createElement("canvas");
  c.width = w;
  c.height = h;
  const ctx = c.getContext("2d");
  if (!ctx) return url;
  ctx.drawImage(img, 0, 0);
  const px = Math.max(8, Math.round(o.size * w));
  ctx.font = `700 ${px}px ${OVERLAY_FONT}`;
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  const rows = lines(ctx, o.text.trim(), w * 0.9);
  const lh = px * 1.3;
  const top = o.y * h - ((rows.length - 1) * lh) / 2;
  rows.forEach((r, i) => {
    const y = top + i * lh;
    if (o.shadow) {
      // A soft shadow plus a thin dark outline: readable on light and dark backgrounds alike.
      ctx.save();
      ctx.shadowColor = "rgba(0,0,0,0.55)";
      ctx.shadowBlur = px * 0.25;
      ctx.shadowOffsetY = px * 0.06;
      ctx.lineJoin = "round";
      ctx.lineWidth = Math.max(2, px * 0.08);
      ctx.strokeStyle = "rgba(0,0,0,0.6)";
      ctx.strokeText(r, o.x * w, y);
      ctx.restore();
    }
    ctx.fillStyle = o.color;
    ctx.fillText(r, o.x * w, y);
  });
  return c.toDataURL("image/png");
}

/** compose(), remembered per picture + text settings (a chat re-renders often). */
export function composed(url: string, o: TextOverlay | null | undefined): Promise<string> {
  if (!o) return Promise.resolve(url);
  const key = `${url.length}:${url.slice(-64)}|${JSON.stringify(o)}`;
  let p = cache.get(key);
  if (!p) {
    p = compose(url, o).catch(() => url);
    cache.set(key, p);
    if (cache.size > 40) cache.delete(cache.keys().next().value as string);
  }
  return p;
}

export function useComposed(url: string, o: TextOverlay | null | undefined): string {
  const [out, setOut] = useState(o ? "" : url);
  useEffect(() => {
    let live = true;
    void composed(url, o).then((u) => live && setOut(u));
    return () => {
      live = false;
    };
  }, [url, o]);
  return out || url;
}
