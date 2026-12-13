// What a message's text becomes for copying, reading aloud and the "5 minutes ago" label (no React, no Tauri: testable alone).

/** The AI's "suggested next message" line never shows in an answer (PhDeskAI moves it to the message box). */
export const NEXT_LINE = /\s*\[\[next:[^\]\n]*(\]\]?)?\s*$/;

/** A message's Markdown as the user sees it (the hidden "[[next: …]]" line removed). */
export function shownText(content: string): string {
  return content.includes("[[next:") ? content.replace(NEXT_LINE, "") : content;
}

/** Markdown → words to read aloud: no marks, code blocks named instead of read, links as their text. */
export function speakable(md: string): string {
  return shownText(md)
    .replace(/(^|\n)[ \t]*(```|~~~)[^\n]*\n[\s\S]*?(\n[ \t]*\2[ \t]*(?=\n|$)|$)/g, "$1code block.\n")
    .replace(/<br\s*\/?>/gi, "\n")
    .replace(/<\/?[a-zA-Z][^>\n]*>/g, "")
    .replace(/!\[([^\]]*)\]\([^)\n]*\)/g, "$1")
    .replace(/\[([^\]]+)\]\([^)\n]*\)/g, "$1")
    .replace(/`([^`\n]+)`/g, "$1")
    .replace(/^[ \t]*\|?[ \t]*:?-{3,}:?[ \t]*(\|[ \t]*:?-{3,}:?[ \t]*)*\|?[ \t]*$/gm, "")
    .replace(/^[ \t]*([-*_])([ \t]*\1){2,}[ \t]*$/gm, "")
    .replace(/^[ \t]*#{1,6}[ \t]+/gm, "")
    .replace(/^[ \t]*(>[ \t]?)+/gm, "")
    .replace(/^[ \t]*[-*+][ \t]+(\[[ xX]\][ \t]+)?/gm, "")
    .replace(/(\*\*|__|~~)/g, "")
    .replace(/(^|[\s(])[*_]([^*_\n]+)[*_](?=[\s).,;:!?]|$)/gm, "$1$2")
    .replace(/[ \t]*\|[ \t]*/g, ", ")
    .replace(/^, |, $/gm, "")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

/** "now", "5 minutes ago", "2 hours ago" (today), "yesterday", else a short date. Times in ms. */
export function ago(ms: number, now: number): string {
  const s = Math.max(0, now - ms) / 1000;
  if (s < 60) return "now";
  const min = Math.floor(s / 60);
  if (min < 60) return `${min} minute${min === 1 ? "" : "s"} ago`;
  const today = new Date(now);
  today.setHours(0, 0, 0, 0);
  if (ms >= today.getTime()) {
    const h = Math.floor(min / 60);
    return `${h} hour${h === 1 ? "" : "s"} ago`;
  }
  if (ms >= today.getTime() - 86_400_000) return "yesterday";
  const then = new Date(ms);
  return then.toLocaleDateString(undefined, then.getFullYear() === new Date(now).getFullYear() ? { day: "numeric", month: "short" } : { day: "numeric", month: "short", year: "numeric" });
}
