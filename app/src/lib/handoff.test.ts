// Plain assertions for the handoff bar's rules. Run: node --experimental-strip-types app/src/lib/handoff.test.ts
// No Node types in this project: a tiny assert of its own keeps `tsc --noEmit` clean.
import { handoffAsk, handoffRewind } from "./handoff.ts";
import type { Message } from "./types.ts";

const proc = (globalThis as unknown as { process?: { exitCode?: number } }).process;
const show = (v: unknown) => JSON.stringify(v);
function equal(a: unknown, b: unknown) {
  if (show(a) !== show(b)) throw new Error(`expected ${show(b)}, got ${show(a)}`);
}

let passed = 0;
function test(name: string, fn: () => void) {
  try {
    fn();
    passed++;
    console.log(`ok   ${name}`);
  } catch (e) {
    if (proc) proc.exitCode = 1;
    console.log(`FAIL ${name}: ${e instanceof Error ? e.message : String(e)}`);
  }
}

let n = 0;
const user = (content: string): Message => ({ id: `m${n++}`, role: "user", content, created: 0 });
const said = (content: string): Message => ({ id: `m${n++}`, role: "assistant", content, created: 0 });
const step = (name: string, status: "ok" | "error" | "denied" = "ok"): Message => ({ id: `m${n++}`, role: "tool", content: "", created: 0, tool: { name, summary: name, status, output: "" } });
/** One turn: a question, the steps, the answer. */
const turn = (...tools: string[]): Message[] => [user("do it"), ...tools.map((t) => step(t)), said("done")];

test("section 0: the scan sees a changed file, a command, and nothing in a plain answer", () => {
  equal(handoffAsk(turn("edit_file"), 0), "files");
  equal(handoffAsk(turn("run_command"), 0), "commands");
  equal(handoffAsk(turn("run_command", "write_file"), 0), "files");
  equal(handoffAsk(turn("read_file"), 0), false);
  equal(handoffAsk([user("do it"), step("edit_file", "denied"), said("ok")], 0), false);
});

test("old work never brings the bar back; an unanswered or handoff message neither", () => {
  const chat = [...turn("edit_file"), ...turn("read_file")];
  equal(handoffAsk(chat, 3), false);
  equal(handoffAsk(chat, chat.length), false);
  equal(handoffAsk([...turn("edit_file"), user("next")], 0), false);
  equal(handoffAsk([...turn("edit_file"), user("/handoff"), said("Updated.")], 0), false);
});

test("after a rewind the new answer's work counts, also below the old checkpoint", () => {
  // Opened with 9 messages (checkpoint 9); the user edits the second question (index 3).
  const opened = [...turn("edit_file"), ...turn("edit_file"), ...turn("read_file")];
  const from = opened.length;
  const r = handoffRewind(from, opened, 3);
  equal(r.from, 4);
  const after = [...opened.slice(0, 4), step("write_file"), said("done")];
  // The old rule (checkpoint left at 9) hides it: this is what went wrong.
  equal(handoffAsk(after, from), false);
  equal(handoffAsk(after, r.from, new Set(r.old)), "files");
  // The kept part before the cut is still old work.
  equal(handoffAsk([...opened.slice(0, 4), said("nothing to do")], r.from, new Set(r.old)), false);
});

test("a rewind with no new answer puts the old messages back, and they stay old work", () => {
  const opened = [...turn("edit_file"), ...turn("edit_file")];
  const r = handoffRewind(opened.length, opened, 3);
  equal(r, { from: 4, old: [opened[4].id, opened[5].id] });
  // Without the list of old messages the restored edit would bring the bar back.
  equal(handoffAsk(opened, r.from), "files");
  equal(handoffAsk(opened, r.from, new Set(r.old)), false);
});

test("work done since the checkpoint still counts when it comes back, and a rewind after it changes nothing", () => {
  // Opened with 3 messages; a second turn changed a file (the bar shows); Retry on it fails and it comes back.
  const chat = [...turn("read_file"), ...turn("edit_file")];
  equal(handoffRewind(3, chat, 3), { from: 3, old: [] });
  equal(handoffAsk(chat, 3), "files");
  // Rewinding into the old part: only the messages before the checkpoint are marked old.
  const r = handoffRewind(3, chat, 0);
  equal(r, { from: 1, old: [chat[1].id, chat[2].id] });
  equal(handoffAsk(chat, r.from, new Set(r.old)), "files");
  equal(handoffRewind(3, chat, -1), { from: 3, old: [] });
});

console.log(`${passed} passed`);
