// Plain assertions for the message row's text helpers. Run: node --experimental-strip-types app/src/lib/messageActions.test.ts
// No Node types in this project: a tiny assert of its own keeps `tsc --noEmit` clean.
import { ago, shownText, speakable } from "./messageText.ts";

const proc = (globalThis as unknown as { process?: { exitCode?: number } }).process;
const show = (v: unknown) => JSON.stringify(v);
function equal(a: unknown, b: unknown) {
  if (a !== b) throw new Error(`expected ${show(b)}, got ${show(a)}`);
}
function ok(v: unknown, msg = "expected a value") {
  if (!v) throw new Error(msg);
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

test("read aloud names code blocks and drops the marks", () => {
  const md = "## Title\n\nRun **this** and `that`:\n\n```bash\nrm -rf x\n```\n\n- see [the docs](https://example.com/a?b=1)\n- *done*\n\n[[next: ok]]";
  equal(speakable(md), "Title\n\nRun this and that:\n\ncode block.\n\nsee the docs\ndone");
});

test("read aloud: an unclosed code block, Bangla kept", () => {
  equal(speakable("আমি ভালো আছি\n\n```js\nlet a = 1;"), "আমি ভালো আছি\n\ncode block.");
});

test("read aloud: a table is read as its cells", () => {
  equal(speakable("| A | B |\n|---|---|\n| 1 | 2 |"), "A, B\n\n1, 2");
});

test("read aloud keeps stars and underscores that are not marks", () => {
  equal(speakable("2 * 3 = 6 and snake_case_name"), "2 * 3 = 6 and snake_case_name");
});

test("copy removes only the hidden next line", () => {
  equal(shownText("Hello **you**\n\n[[next: thanks]]"), "Hello **you**");
  equal(shownText("plain"), "plain");
});

test("the age of a message in words", () => {
  const now = new Date(2026, 11, 10, 15, 0, 0).getTime();
  equal(ago(now - 20_000, now), "now");
  equal(ago(now + 5_000, now), "now");
  equal(ago(now - 60_000, now), "1 minute ago");
  equal(ago(now - 5 * 60_000, now), "5 minutes ago");
  equal(ago(now - 2 * 3_600_000, now), "2 hours ago");
  equal(ago(now - 20 * 3_600_000, now), "yesterday");
  ok(!/ago|yesterday|now/.test(ago(now - 10 * 86_400_000, now)), "an older message shows a date");
});

console.log(`\n${passed} passed${proc?.exitCode ? ", some FAILED" : ""}`);
