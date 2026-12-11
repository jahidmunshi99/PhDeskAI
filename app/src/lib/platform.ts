/** Which system the window runs on, for words and shortcut labels (the key handlers accept ⌘ and Ctrl alike). */
const ua = typeof navigator === "undefined" ? "" : `${navigator.userAgent} ${navigator.platform ?? ""}`;

export const isMac = /Mac|iPhone|iPad/.test(ua);
export const isWindows = /Win/.test(ua);
export const isLinux = !isMac && !isWindows;

/**
 * A shortcut written the macOS way ("⇧⌘D", "⌘↵", "⌥⌘↵", "⌘.") as this system writes it: unchanged on macOS,
 * "Ctrl+Shift+D", "Ctrl+Enter", "Ctrl+Alt+Enter", "Ctrl+." on Windows and Linux.
 */
export function keys(mac: string): string {
  if (isMac) return mac;
  const mods: string[] = [];
  let rest = mac;
  for (;;) {
    const c = rest[0];
    if (c === "⌘") mods.push("Ctrl");
    else if (c === "⇧") mods.push("Shift");
    else if (c === "⌥") mods.push("Alt");
    else if (c === "⌃") mods.push("Ctrl");
    else break;
    rest = rest.slice(1);
  }
  const key = rest === "↵" ? "Enter" : rest;
  // "Ctrl" first, the way Windows and Linux list them.
  const order = ["Ctrl", "Alt", "Shift"];
  const uniq = order.filter((m) => mods.includes(m));
  return [...uniq, key].join("+");
}

/** "Show in Finder" / "Show in Explorer" / "Show in folder". */
export const revealLabel = isMac ? "Show in Finder" : isWindows ? "Show in Explorer" : "Show in folder";

/** "This Mac" / "This PC" / "This computer". */
export const thisComputer = isMac ? "This Mac" : isWindows ? "This PC" : "This computer";

/** "on this Mac" / "on this PC" / "on this computer". */
export const onThisComputer = `on ${thisComputer.replace(/^This/, "this")}`;
