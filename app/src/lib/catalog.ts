/** Ready-made connectors: the address and the way to sign in, so the user only presses Connect. Everything else about
 *  a connector (tools, permissions, keys) is the same as for one added by hand. */

export const CATEGORIES = ["Development", "Mail and calendar", "Freelance", "Design", "Documents"] as const;
export type Category = (typeof CATEGORIES)[number];

/** How PhDeskAI gets in:
 *  - browser: the service registers PhDeskAI by itself, the user signs in in the browser (or needs no sign-in)
 *  - token:   the user makes an access token at the service and pastes it
 *  - app:     the user makes a sign-in app at the service (client ID and secret), then signs in in the browser
 *  - none:    the service does not let PhDeskAI in yet */
export type ConnectBy = "browser" | "token" | "app" | "none";

export interface CatalogEntry {
  key: string;
  name: string;
  desc: string;
  category: Category;
  url: string;
  mark: string;
  color: string;
  by: ConnectBy;
  /** What to ask for when the user's own sign-in app is used. */
  scope?: string;
  /** Where the user makes the token or the sign-in app. */
  setup?: string;
  /** Where the user sees and removes PhDeskAI's access at the service. */
  manage?: string;
  /** Why it cannot be connected. */
  why?: string;
}

const G = "https://www.googleapis.com/auth/";
const GOOGLE = { by: "app", setup: "https://developers.google.com/workspace/guides/configure-mcp-servers", manage: "https://myaccount.google.com/connections" } as const;

export const CATALOG: CatalogEntry[] = [
  { key: "github", name: "GitHub", desc: "Repos, issues, pull requests", category: "Development", url: "https://api.githubcopilot.com/mcp/", mark: "GH", color: "#24292f", by: "token", setup: "https://github.com/settings/personal-access-tokens/new", manage: "https://github.com/settings/personal-access-tokens" },
  { key: "gmail", name: "Gmail", desc: "Search, read, draft replies", category: "Mail and calendar", url: "https://gmailmcp.googleapis.com/mcp/v1", mark: "M", color: "#b3261e", ...GOOGLE, scope: `${G}gmail.readonly ${G}gmail.compose` },
  { key: "fiverr", name: "Fiverr", desc: "Find freelancers and gigs", category: "Freelance", url: "https://mcp.fiverr.com/mcp", mark: "fi", color: "#0f6b3f", by: "browser" },
  { key: "gdrive", name: "Google Drive", desc: "Find and read files", category: "Documents", url: "https://drivemcp.googleapis.com/mcp/v1", mark: "GD", color: "#1a5fb4", ...GOOGLE, scope: `${G}drive.readonly` },
  { key: "gcal", name: "Google Calendar", desc: "See events, plan meetings", category: "Mail and calendar", url: "https://calendarmcp.googleapis.com/mcp/v1", mark: "31", color: "#2457c5", ...GOOGLE, scope: `${G}calendar.calendarlist.readonly ${G}calendar.events.freebusy ${G}calendar.events` },
  { key: "notion", name: "Notion", desc: "Search and edit pages", category: "Documents", url: "https://mcp.notion.com/mcp", mark: "N", color: "#3a3a38", by: "browser" },
  { key: "slack", name: "Slack", desc: "Read channels, draft posts", category: "Mail and calendar", url: "https://mcp.slack.com/mcp", mark: "S", color: "#611f69", by: "none", why: "Slack only lets in apps it has registered. PhDeskAI is not one yet." },
  { key: "figma", name: "Figma", desc: "Read designs for code", category: "Design", url: "https://mcp.figma.com/mcp", mark: "F", color: "#a8371a", by: "none", why: "Figma only lets in apps on its own list. PhDeskAI is not on it yet." },
  { key: "supabase", name: "Supabase", desc: "Read tables and project logs", category: "Development", url: "https://mcp.supabase.com/mcp?read_only=true", mark: "SB", color: "#1c6e4a", by: "browser" },
  { key: "linear", name: "Linear", desc: "Issues and projects", category: "Development", url: "https://mcp.linear.app/mcp", mark: "L", color: "#4650b8", by: "browser" },
];

const place = (url: string): string => {
  try {
    const u = new URL(url);
    return u.protocol + "//" + u.host + u.pathname.replace(/\/+$/, "");
  } catch {
    return "";
  }
};

/** The ready-made connector at this address, if any (only the address counts: a name can say anything). */
export function entryFor(url: string): CatalogEntry | undefined {
  const p = place(url);
  return p ? CATALOG.find((e) => place(e.url) === p) : undefined;
}

export type ConnectorState = "on" | "off" | "sign_in" | "error";

/** What a saved connector's card says. */
export function stateOf(s: { kind: string; url: string; enabled: boolean; signed_in: boolean; header_keys: string[]; status: string }): ConnectorState {
  if (!s.enabled) return "off";
  if (s.status === "needs_sign_in") return "sign_in";
  if (s.status.startsWith("error")) return "error";
  // Google's servers start and list their tools without a sign-in, then refuse every call: not connected.
  if (s.kind === "http" && !s.signed_in && !s.header_keys.length && entryFor(s.url)?.by === "app") return "sign_in";
  return "on";
}

/** "list_pull_requests" → "List pull requests". */
export function toolLabel(name: string): string {
  const words = name
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .split(/[\s_.-]+/)
    .filter(Boolean)
    .join(" ")
    .toLowerCase();
  return words ? words.charAt(0).toUpperCase() + words.slice(1) : name;
}

/** A connector step or card as the core writes it ("GitHub › list_pull_requests"). */
export function splitCall(summary: string): { server: string; tool: string } | null {
  const i = summary.indexOf(" › ");
  return i > 0 ? { server: summary.slice(0, i), tool: summary.slice(i + 3) } : null;
}
