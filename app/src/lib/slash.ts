/** The `/` commands of the composer. "local" ones act in the window and send nothing; "send" ones go out as the
 * message (the app reads them: /image, /handoff, /claude …, skills). */
export interface SlashCmd {
  name: string;
  /** Shown after the name in the popup, e.g. "<text>". */
  args?: string;
  desc: string;
  kind: "local" | "send";
  /** Only offered in a chat with a project folder. */
  project?: boolean;
}

export const PERM_WORDS: Record<string, "read" | "plan" | "ask" | "accept" | "auto" | "bypass"> = {
  read: "read",
  readonly: "read",
  plan: "plan",
  ask: "ask",
  accept: "accept",
  edits: "accept",
  auto: "auto",
  bypass: "bypass",
};

export const BUILTIN: SlashCmd[] = [
  { name: "model", args: "[name]", desc: "Pick the model for this chat", kind: "local" },
  { name: "think", args: "[level]", desc: "Set the thinking level (low, medium, high …)", kind: "local" },
  { name: "perm", args: "read|plan|ask|accept|auto|bypass", desc: "Set this chat's permissions", kind: "local" },
  { name: "compact", desc: "Summarise the chat so far to free context", kind: "local" },
  { name: "fork", desc: "Copy this chat into a new one", kind: "local" },
  { name: "export", desc: "Save this chat as Markdown", kind: "local" },
  { name: "remember", args: "<text>", desc: "Save something to memory (this project, or global)", kind: "local" },
  { name: "memory", desc: "Open memory", kind: "local" },
  { name: "skills", desc: "Open skills", kind: "local" },
  { name: "usage", desc: "Show usage", kind: "local" },
  { name: "unload", desc: "Unload the model on this computer (frees memory)", kind: "local" },
  { name: "terminal", desc: "Open the Terminal panel", kind: "local", project: true },
  { name: "files", desc: "Open the Files panel", kind: "local", project: true },
  { name: "changes", desc: "Open the Changes panel", kind: "local", project: true },
  { name: "browser", desc: "Open the browser panel", kind: "local" },
  { name: "new", desc: "Start a new chat", kind: "local" },
  { name: "help", desc: "List every command", kind: "local" },
  { name: "image", args: "<description>", desc: "Make a picture", kind: "send" },
  { name: "handoff", args: "[auto|manual]", desc: "Update the project's handoff note", kind: "send", project: true },
  { name: "claude", args: "<task>", desc: "Ask Claude Code to do a task in this project", kind: "send", project: true },
  { name: "codex", args: "<task>", desc: "Ask Codex to do a task in this project", kind: "send", project: true },
  { name: "gemini", args: "<task>", desc: "Ask Gemini to do a task in this project", kind: "send", project: true },
];

/** "/name rest" → its parts (name lower-cased), or null for text that is not a command. */
export function parseSlash(text: string): { name: string; arg: string } | null {
  const m = /^\/([A-Za-z][\w-]*)(?:\s+([\s\S]*))?$/.exec(text.trim());
  return m ? { name: m[1]!.toLowerCase(), arg: (m[2] ?? "").trim() } : null;
}

/** The commands matching what is typed after "/" (name starts with it first, then contains it). */
export function matchSlash(list: SlashCmd[], query: string): SlashCmd[] {
  const q = query.toLowerCase();
  const starts = list.filter((c) => c.name.toLowerCase().startsWith(q));
  const has = list.filter((c) => !c.name.toLowerCase().startsWith(q) && (c.name.toLowerCase().includes(q) || c.desc.toLowerCase().includes(q)));
  return [...starts, ...has].slice(0, 30);
}

/** A short memory name from the text ("Always use -j 4 for builds" → "always-use-j-4-for"). */
export function memoryName(text: string): string {
  const words = text
    .toLowerCase()
    // Memory names are a-z, 0-9 and dashes (PhDeskAI drops other letters): text in Bangla gets "note".
    .replace(/[^a-z0-9\s]/g, " ")
    .split(/\s+/)
    .filter(Boolean)
    .slice(0, 5);
  return words.join("-").slice(0, 50) || "note";
}
