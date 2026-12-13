import { memo, useState, type ReactNode } from "react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import rehypeHighlight from "rehype-highlight";
import { Play } from "lucide-react";
import { api } from "../lib/api";
import { shownText } from "../lib/messageText";
import { RunConfirm, shellCommand, useRunCode } from "./RunCode";

// Security: no rehype-raw, so HTML in a model answer is shown as text, never parsed. Links never
// navigate the webview; http(s) ones open in the browser through Rust (which checks them again).

// Models write <br> for a line break inside table cells. HTML is never parsed here, so only that one tag is turned
// into a real line break; everything else stays text.
type MdNode = { type: string; value?: string; children?: MdNode[] };
function remarkBr() {
  const walk = (n: MdNode) => {
    for (const c of n.children ?? []) {
      if (c.type === "html" && /^<br\s*\/?>$/i.test((c.value ?? "").trim())) {
        c.type = "break";
        delete c.value;
      } else walk(c);
    }
  };
  return (tree: MdNode) => walk(tree);
}

function textOf(node: ReactNode): string {
  if (node == null || typeof node === "boolean") return "";
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(textOf).join("");
  if (typeof node === "object" && "props" in node) return textOf((node as { props: { children?: ReactNode } }).props.children);
  return "";
}

/** "Run" on a shell block: one plain line that is not risky runs at once; anything else asks first. */
function RunButton({ command }: { command: string }) {
  const ctx = useRunCode();
  const [ask, setAsk] = useState<{ risky: boolean | null } | null>(null);
  const [checking, setChecking] = useState(false);
  if (!ctx) return null;
  const multi = command.split("\n").filter((l) => l.trim()).length > 1;
  return (
    <>
      <button
        className="link-btn code-run"
        disabled={!!ctx.disabled || checking}
        title={ctx.disabled ?? `Run in the terminal${ctx.where ? ` (${ctx.where})` : ""}`}
        onClick={() => {
          setChecking(true);
          api
            .commandIsRisky(command)
            // A failed check asks too.
            .catch(() => null)
            .then((risky) => {
              if (risky !== false || multi) setAsk({ risky });
              else ctx.run(command);
            })
            .finally(() => setChecking(false));
        }}
      >
        <Play size={12} /> Run
      </button>
      {ask && <RunConfirm command={command} risky={ask.risky} onRun={() => ctx.run(command)} onClose={() => setAsk(null)} />}
    </>
  );
}

function CodeBlock({ children }: { children?: ReactNode }) {
  const [copied, setCopied] = useState(false);
  const text = textOf(children).replace(/\n$/, "");
  const lang = (() => {
    const c = Array.isArray(children) ? children[0] : children;
    const cls = (c as { props?: { className?: string } })?.props?.className ?? "";
    return /language-([\w+#-]+)/.exec(cls)?.[1] ?? "";
  })();
  const command = shellCommand(lang, text);
  return (
    <div className="codeblock">
      <div className="codeblock-bar">
        <span>{lang || "code"}</span>
        <span className="codeblock-actions">
        {command && <RunButton command={command} />}
        <button
          className="link-btn"
          onClick={() => {
            void navigator.clipboard.writeText(text).then(() => {
              setCopied(true);
              setTimeout(() => setCopied(false), 1200);
            });
          }}
        >
          {copied ? "Copied" : "Copy"}
        </button>
        </span>
      </div>
      <pre>{children}</pre>
    </div>
  );
}

export const Markdown = memo(function Markdown({ text: raw }: { text: string }) {
  // The AI's "suggested next message" line never shows in an answer (PhDeskAI moves it to the message box).
  const text = shownText(raw);
  return (
    <div className="md">
      <ReactMarkdown
        remarkPlugins={[remarkGfm, remarkBr]}
        rehypePlugins={[[rehypeHighlight, { detect: false, ignoreMissing: true }]]}
        components={{
          pre: ({ children }) => <CodeBlock>{children}</CodeBlock>,
          a: ({ href, children }) => (
            <a
              href={href}
              onClick={(e) => {
                e.preventDefault();
                if (href && /^https?:\/\//i.test(href)) void api.openUrl(href);
              }}
              title={href}
            >
              {children}
            </a>
          ),
          img: ({ alt }) => <span className="muted">[image: {alt}]</span>,
          // A cell with a lot of text keeps a readable width on narrow screens (the table scrolls instead).
          td: ({ children, style }) => (
            <td style={style} className={textOf(children).length > 60 ? "wide" : undefined}>
              {children}
            </td>
          ),
          table: ({ children }) => (
            <div className="table-wrap">
              <table>{children}</table>
            </div>
          ),
        }}
      >
        {text}
      </ReactMarkdown>
    </div>
  );
});
