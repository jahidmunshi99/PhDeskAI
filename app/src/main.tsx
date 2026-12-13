import { Component, StrictMode, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import App from "./App";
import "./styles.css";

/** A crash in the view shows what went wrong (and a way back) instead of an empty window. */
class Crash extends Component<{ children: ReactNode }, { error: string | null }> {
  state = { error: null as string | null };
  static getDerivedStateFromError(e: unknown) {
    return { error: e instanceof Error ? `${e.message}\n${e.stack ?? ""}` : String(e) };
  }
  render() {
    if (this.state.error === null) return this.props.children;
    return (
      <div style={{ padding: 24, maxWidth: 720, margin: "0 auto", color: "var(--fg)" }}>
        <h2 style={{ fontSize: 18 }}>PhDeskAI's window hit a problem</h2>
        <p>Your chats are safe. Reload the window to continue.</p>
        <button className="btn" style={{ minHeight: 36 }} onClick={() => location.reload()}>
          Reload
        </button>
        <pre style={{ marginTop: 16, whiteSpace: "pre-wrap", overflowWrap: "anywhere", fontSize: 12, opacity: 0.8 }}>{this.state.error.slice(0, 2000)}</pre>
      </div>
    );
  }
}

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <Crash>
      <App />
    </Crash>
  </StrictMode>,
);
