// Turning pasted/dropped/picked files into attachments, in the webview (no file paths reach Rust).

import { api } from "./api";

const MAX_SIDE = 1600;
const MAX_TEXT = 400 * 1024;

export const uid = () => Math.random().toString(36).slice(2, 10);

async function scaleFromSrc(src: string): Promise<string> {
  const img = await new Promise<HTMLImageElement>((res, rej) => {
    const i = new Image();
    i.onload = () => res(i);
    i.onerror = () => rej(new Error("not an image"));
    i.src = src;
  });
  const scale = Math.min(1, MAX_SIDE / Math.max(img.naturalWidth, img.naturalHeight));
  const w = Math.max(1, Math.round(img.naturalWidth * scale));
  const h = Math.max(1, Math.round(img.naturalHeight * scale));
  const c = document.createElement("canvas");
  c.width = w;
  c.height = h;
  const ctx = c.getContext("2d");
  if (!ctx) throw new Error("canvas unavailable");
  ctx.drawImage(img, 0, 0, w, h);
  // PNG keeps text in screenshots sharp; JPEG only when the PNG is large.
  const png = c.toDataURL("image/png");
  if (png.length < 3_000_000) return png;
  return c.toDataURL("image/jpeg", 0.88);
}

/** Downscale big screenshots: local vision models are slow on 5K images and gain little from them. */
export async function imageToDataUrl(blob: Blob): Promise<string> {
  const url = URL.createObjectURL(blob);
  try {
    return await scaleFromSrc(url);
  } finally {
    URL.revokeObjectURL(url);
  }
}

/** Same for a data: URL (no fetch: the CSP's connect-src does not allow data:). */
export function dataUrlToScaled(dataUrl: string): Promise<string> {
  return scaleFromSrc(dataUrl);
}

/** PDF, Word, Excel, PowerPoint, RTF and zip files: Rust reads their text. */
export function isDocument(name: string) {
  return /\.(pdf|docx|docm|xlsx|xlsm|xls|xlsb|ods|pptx|pptm|rtf|zip)$/i.test(name);
}

export async function fileToText(f: File): Promise<string> {
  if (isDocument(f.name)) {
    const max = /\.zip$/i.test(f.name) ? 256 : 64;
    if (f.size > max * 1024 * 1024) throw new Error(`${f.name} is larger than ${max} MB`);
    return api.readDocument(f.name, new Uint8Array(await f.arrayBuffer()));
  }
  if (f.size > MAX_TEXT) throw new Error(`${f.name} is larger than 400 KB`);
  const buf = new Uint8Array(await f.arrayBuffer());
  if (buf.subarray(0, 8192).includes(0)) throw new Error(`${f.name} is not a text file`);
  return new TextDecoder("utf-8", { fatal: false }).decode(buf);
}

export function isImage(f: File) {
  return /^image\/(png|jpeg|webp|gif)$/.test(f.type);
}
