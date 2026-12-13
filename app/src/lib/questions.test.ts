// Plain assertions for the question-card parser. Run: node --experimental-strip-types app/src/lib/questions.test.ts
// No Node types in this project: a tiny assert of its own keeps `tsc --noEmit` clean.
import { parseQuestions, replyFor, defaultPick, fromAskUser, askUserAtEnd } from "./questions.ts";
import { exitCodeOf, picturePaths } from "./types.ts";

const proc = (globalThis as unknown as { process?: { exitCode?: number } }).process;
const show = (v: unknown) => JSON.stringify(v);
const assert: { ok(v: unknown, msg?: string): asserts v; equal(a: unknown, b: unknown): void; deepEqual(a: unknown, b: unknown): void } = {
  ok(v: unknown, msg = "expected a value"): asserts v {
    if (!v) throw new Error(msg);
  },
  equal(a: unknown, b: unknown) {
    if (a !== b) throw new Error(`expected ${show(b)}, got ${show(a)}`);
  },
  deepEqual(a: unknown, b: unknown) {
    if (show(a) !== show(b)) throw new Error(`expected ${show(b)}, got ${show(a)}`);
  },
};

let passed = 0;
function test(name: string, fn: () => void) {
  try {
    fn();
    passed++;
    console.log(`ok   ${name}`);
  } catch (e) {
    console.error(`FAIL ${name}\n${(e as Error).message}`);
    if (proc) proc.exitCode = 1;
  }
}

const EXAMPLE = `Here is what I found.

1. Which file types?
   a) PDF, Word and Excel (recommended)
   b) Only PDF
2. When?
   a) Now (recommended)
   b) Later
`;

test("the example from the spec", () => {
  const r = parseQuestions(EXAMPLE);
  assert.ok(r);
  assert.equal(r.questions.length, 2);
  assert.deepEqual(r.questions[0], {
    n: 1,
    text: "Which file types?",
    options: [
      { key: "a", label: "PDF, Word and Excel", recommended: true },
      { key: "b", label: "Only PDF", recommended: false },
    ],
  });
  assert.equal(r.questions[1]!.text, "When?");
  assert.equal(replyFor(r.questions, {}), "1/a, 2/a");
  assert.equal(replyFor(r.questions, { 2: "b" }), "1/a, 2/b");
});

test("options on the same line as the question", () => {
  const r = parseQuestions("Pick one:\n1. Deploy now? a) Yes (Recommended) b) No c) Ask me later");
  assert.ok(r);
  assert.equal(r.questions.length, 1);
  assert.equal(r.questions[0]!.text, "Deploy now?");
  assert.deepEqual(
    r.questions[0]!.options.map((o) => [o.key, o.label, o.recommended]),
    [
      ["a", "Yes", true],
      ["b", "No", false],
      ["c", "Ask me later", false],
    ],
  );
});

test("text without questions gives null", () => {
  assert.equal(parseQuestions("All done. The tests pass and the build is clean."), null);
  assert.equal(parseQuestions(""), null);
});

test("a numbered list in the middle of a message gives null", () => {
  const t = `Steps:
1. Install it
   a) with brew
   b) with the pkg
2. Run it
   a) from Finder
   b) from the terminal

That is all, let me know how it goes.`;
  assert.equal(parseQuestions(t), null);
});

test("an ordinary numbered list at the end gives null", () => {
  assert.equal(parseQuestions("Changes:\n1. Fixed the parser\n2. Added tests\n3. Updated docs"), null);
});

test("a question with only one option gives null", () => {
  assert.equal(parseQuestions("1. Continue?\n   a) Yes"), null);
});

test("three questions, 1) numbering, bold markers, recommended in any case", () => {
  const t = `I have three questions:

**1)** **Which database?**
   - a) MySQL
   - b) PostgreSQL (RECOMMENDED)
2) Where should it run?
   (a) Locally
   (b) On the server [recommended]
3) Add tests?
   a. Yes — recommended
   b. No
`;
  const r = parseQuestions(t);
  assert.ok(r);
  assert.equal(r.questions.length, 3);
  assert.equal(r.questions[0]!.text, "Which database?");
  assert.deepEqual(r.questions.map((q) => q.n), [1, 2, 3]);
  assert.deepEqual(r.questions.map(defaultPick), ["b", "b", "a"]);
  assert.equal(r.questions[1]!.options[1]!.label, "On the server");
  assert.equal(r.questions[2]!.options[0]!.label, "Yes");
  assert.equal(replyFor(r.questions, {}), "1/b, 2/b, 3/a");
});

test("no recommended option: the first is the default", () => {
  const r = parseQuestions("1. Colour?\n   a) Blue\n   b) Green");
  assert.ok(r);
  assert.equal(r.questions[0]!.options.some((o) => o.recommended), false);
  assert.equal(defaultPick(r.questions[0]!), "a");
});

test("Bangla question text", () => {
  const r = parseQuestions("১টি প্রশ্ন:\n1. কোন ভাষায় উত্তর দেব?\n   a) বাংলা (recommended)\n   b) ইংরেজি");
  assert.ok(r);
  assert.equal(r.questions[0]!.text, "কোন ভাষায় উত্তর দেব?");
  assert.deepEqual(r.questions[0]!.options.map((o) => o.label), ["বাংলা", "ইংরেজি"]);
  assert.equal(r.questions[0]!.options[0]!.recommended, true);
});

test("text after the last option gives null", () => {
  assert.equal(parseQuestions(EXAMPLE + "\nTell me and I will start."), null);
});

test("a plain list just before the questions is left out", () => {
  const r = parseQuestions("1. Read the code\n2. Found the bug\n3. Fix it how?\n   a) Small patch (recommended)\n   b) Rewrite");
  assert.ok(r);
  assert.equal(r.questions.length, 1);
  assert.equal(r.questions[0]!.n, 3);
});

test("wrapped option text joins the option", () => {
  const r = parseQuestions("1. Plan?\n   a) Do the small part first,\n      then the rest (recommended)\n   b) All at once");
  assert.ok(r);
  assert.equal(r.questions[0]!.options[0]!.label, "Do the small part first, then the rest");
  assert.equal(r.questions[0]!.options[0]!.recommended, true);
});

test("letters out of order end the block", () => {
  assert.equal(parseQuestions("1. Which?\n   a) One\n   c) Three"), null);
});

test("ask_user meta becomes the same card", () => {
  const meta = { questions: [{ n: 1, text: "Which?", options: [{ key: "a", label: "PDF", recommended: false }, { key: "b", label: "Word", recommended: true }] }] };
  const r = fromAskUser(meta);
  assert.ok(r);
  assert.equal(r.questions[0]!.n, 1);
  assert.equal(defaultPick(r.questions[0]!), "b");
  assert.equal(replyFor(r.questions, {}), "1/b");
  assert.equal(fromAskUser({ questions: [{ text: "x", options: [{ label: "only one" }] }] }), null);
  assert.equal(fromAskUser(null), null);
  assert.equal(fromAskUser({ questions: "no" }), null);
});

test("ask_user card only when the chat ends with that answer's steps", () => {
  const ask = { role: "tool", tool: { name: "ask_user", status: "ok", meta: { questions: [{ text: "Go?", options: [{ label: "Yes" }, { label: "No" }] }] } } };
  const read = { role: "tool", tool: { name: "read_file", status: "ok" } };
  assert.ok(askUserAtEnd([{ role: "user" }, { role: "assistant" }, ask]));
  assert.ok(askUserAtEnd([{ role: "assistant" }, ask, read]));
  assert.equal(askUserAtEnd([ask, { role: "user" }]), null);
  assert.equal(askUserAtEnd([ask, { role: "assistant" }]), null);
  assert.equal(askUserAtEnd([{ role: "tool", tool: { ...ask.tool, status: "error" } }]), null);
});

test("exit N is grey only for commands that ran and ended with a code", () => {
  assert.equal(exitCodeOf({ name: "run_command", status: "error", output: "$ false\nExit code 1. (0.1s)", meta: { exit: 1 } }), 1);
  assert.equal(exitCodeOf({ name: "run_command", status: "error", output: "Exit code 2\nnpm ERR!" }), 2);
  assert.equal(exitCodeOf({ name: "server_run", status: "error", output: "", meta: { exit: 255 } }), 255);
  // Timeouts, refusals, crashes, declines and other tools stay as they are.
  assert.equal(exitCodeOf({ name: "run_command", status: "error", output: "$ x\nTimed out after 120s and was stopped." }), null);
  assert.equal(exitCodeOf({ name: "run_command", status: "error", output: "could not start: no such file" }), null);
  assert.equal(exitCodeOf({ name: "run_command", status: "denied", output: "Exit code 1", meta: { exit: 1 } }), null);
  assert.equal(exitCodeOf({ name: "run_command", status: "ok", output: "Exit code 0" }), null);
  assert.equal(exitCodeOf({ name: "read_file", status: "error", output: "Exit code 1" }), null);
});

test("picture paths come from file step summaries", () => {
  assert.deepEqual(picturePaths({ name: "read_file", status: "ok", summary: "Read shots/home.png" }), ["shots/home.png"]);
  assert.deepEqual(picturePaths({ name: "read_file", status: "error", summary: "Read My Shot.JPG (lines 1-20)" }), ["My Shot.JPG"]);
  assert.deepEqual(picturePaths({ name: "write_file", status: "ok", summary: "Write a.png, notes.md, b.webp" }), ["a.png", "b.webp"]);
  assert.deepEqual(picturePaths({ name: "read_file", status: "ok", summary: "Read /Users/x/Library/Application Support/PhDeskAI/scratch/c1/s.gif" }), ["/Users/x/Library/Application Support/PhDeskAI/scratch/c1/s.gif"]);
  assert.deepEqual(picturePaths({ name: "read_file", status: "ok", summary: "Read src/app.ts" }), []);
  assert.deepEqual(picturePaths({ name: "write_file", status: "denied", summary: "Write a.png" }), []);
  assert.deepEqual(picturePaths({ name: "run_command", status: "ok", summary: "Read a.png" }), []);
});

console.log(`\n${passed} passed${proc?.exitCode ? ", some FAILED" : ""}`);
