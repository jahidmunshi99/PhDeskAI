// When the chat asks whether to update the project's handoff note. Pure, so it can be tested without the window.
import type { Message } from "./types.ts";

const FILES = new Set(["write_file", "edit_file", "extract_zip"]);
const COMMANDS = new Set(["run_command", "server_run"]);

/**
 * Did finished work since the checkpoint change something the handoff note should know about?
 * `from`: the chat's length when it was opened, at the last "Not now" or at the last handoff update; messages
 * before it are old work and never bring the bar back. `old`: messages a rewind removed from before that
 * checkpoint; they are old work too if they come back (a rewind with no new answer restores them).
 * A changed file is a confirmed change ("files"). A command may only have looked (git status): it brings the
 * bar, but never an automatic update ("commands").
 */
export function handoffAsk(messages: Message[], from: number, old?: ReadonlySet<string>): false | "files" | "commands" {
  if (from >= messages.length) return false;
  if (messages[messages.length - 1].role === "user") return false;
  let found: false | "files" | "commands" = false;
  for (let i = messages.length - 1; i >= Math.max(from, 0); i--) {
    const m = messages[i];
    if (old?.has(m.id)) continue;
    if (m.role === "user" && /^\s*\/handoff(\s|$)|^[^\n]{0,60}hand-?\s?off/i.test(m.content)) return false;
    if (m.tool && m.tool.status === "ok") {
      if (FILES.has(m.tool.name)) found = "files";
      else if (COMMANDS.has(m.tool.name) && !found) found = "commands";
    }
  }
  return found;
}

/**
 * A rewind (edit, retry, regenerate) keeps `messages[..=at]` and answers that message again. A checkpoint past
 * the cut would hide the new answer's work (the scan starts after it), so it moves back to the cut. The removed
 * messages that were before the old checkpoint are returned as `old`: they stay old work if they come back.
 */
export function handoffRewind(from: number, messages: Message[], at: number): { from: number; old: string[] } {
  const cut = at + 1;
  if (at < 0 || from <= cut) return { from, old: [] };
  return { from: cut, old: messages.slice(cut, from).map((m) => m.id) };
}
