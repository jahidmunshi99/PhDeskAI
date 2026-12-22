// Plain assertions for the ready-made connectors. Run: node --experimental-strip-types app/src/lib/catalog.test.ts
// No Node types in this project: tiny helpers of its own keep `tsc --noEmit` clean.
import { CATALOG, CATEGORIES, entryFor, splitCall, stateOf, toolLabel } from "./catalog.ts";

const same = (a: unknown, b: unknown, note = "") => {
  if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`${note}: ${JSON.stringify(a)} is not ${JSON.stringify(b)}`);
};
const assert = { equal: same, deepEqual: same, ok: (v: unknown, note = "") => same(!!v, true, note) };
const test = (name: string, f: () => void) => {
  f();
  console.log(`ok: ${name}`);
};

test("every entry is https, unique and can be explained", () => {
  assert.equal(new Set(CATALOG.map((e) => e.key)).size, CATALOG.length);
  for (const e of CATALOG) {
    assert.ok(e.url.startsWith("https://") && CATEGORIES.includes(e.category), e.key);
    assert.equal(entryFor(e.url), e);
    if (e.by === "token" || e.by === "app") assert.ok(e.setup?.startsWith("https://"), e.key);
    if (e.by === "app") assert.ok(e.scope, e.key);
    if (e.by === "none") assert.ok(e.why, e.key);
  }
});

test("Gmail is asked only for reading and composing, never for changing or full access", () => {
  assert.ok(!/gmail\.modify|mail\.google\.com/.test(CATALOG.find((e) => e.key === "gmail")!.scope!));
});

test("Supabase is connected for reading only", () => {
  assert.equal(new URL(CATALOG.find((e) => e.key === "supabase")!.url).searchParams.get("read_only"), "true");
});

test("only the address decides which service it is", () => {
  assert.equal(entryFor("https://api.githubcopilot.com/mcp")?.key, "github");
  for (const u of ["https://api.githubcopilot.com.evil.example/mcp/", "http://api.githubcopilot.com/mcp/", "https://api.githubcopilot.com/other", "", "github"]) assert.equal(entryFor(u), undefined, u);
});

test("card state", () => {
  const s = { kind: "http", url: "https://gmailmcp.googleapis.com/mcp/v1", enabled: true, signed_in: false, header_keys: [] as string[], status: "" };
  assert.equal(stateOf(s), "sign_in");
  assert.equal(stateOf({ ...s, status: "running" }), "sign_in");
  assert.equal(stateOf({ ...s, signed_in: true }), "on");
  assert.equal(stateOf({ ...s, signed_in: true, status: "needs_sign_in" }), "sign_in");
  assert.equal(stateOf({ ...s, status: "error: no" }), "error");
  assert.equal(stateOf({ ...s, enabled: false }), "off");
});

test("names people can read", () => {
  assert.equal(toolLabel("list_pull_requests"), "List pull requests");
  assert.equal(toolLabel("getFileContents"), "Get file contents");
  assert.deepEqual(splitCall("GitHub › create_issue"), { server: "GitHub", tool: "create_issue" });
  assert.equal(splitCall("Connector"), null);
});
