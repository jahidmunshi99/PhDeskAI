import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { Download, RefreshCw, X } from "lucide-react";
import { api } from "../lib/api";
import { isLinux, isWindows } from "../lib/platform";
import type { UpdateView } from "../lib/types";

function errText(e: unknown) {
  return typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
}

export function useUpdate() {
  const [u, setU] = useState<UpdateView | null>(null);
  useEffect(() => {
    void api.updateInfo().then(setU);
    const un = listen<UpdateView>("update-state", (e) => setU(e.payload));
    return () => void un.then((f) => f());
  }, []);
  return u;
}

/** The Updates section of Settings. */
export function UpdatesSection() {
  const u = useUpdate();
  const [err, setErr] = useState<string | null>(null);
  if (!u) return null;
  const a = u.available;
  const line =
    u.status === "checking"
      ? "Checking…"
      : u.status === "uptodate"
        ? `PhDeskAI ${u.current} is the latest version.`
        : u.status === "downloading"
          ? `Downloading PhDeskAI ${a?.version}…`
          : u.status === "ready"
            ? isWindows
              ? "Installing: PhDeskAI closes, updates and opens again by itself."
              : "Installer opened. Follow it to finish; PhDeskAI restarts by itself."
            : a
              ? `PhDeskAI ${a.version} is available (you have ${u.current}).`
              : u.status === "failed"
                ? `The check did not finish: ${u.error ?? "unknown error"}`
                : `You have PhDeskAI ${u.current}.`;
  return (
    <div className="update-box" id="phdeskai-updates">
      <div className="row update-row">
        <span className="small grow">{line}</span>
        {a && a.asset_url && (
          <button className="btn sm primary" disabled={u.status === "downloading" || u.status === "ready"} onClick={() => void api.updateInstall().catch((e) => setErr(errText(e)))}>
            <Download size={14} /> Install
          </button>
        )}
        {a && (
          <button className="btn sm" onClick={() => void api.updateOpenPage().catch((e) => setErr(errText(e)))}>
            {isLinux ? "Download page" : "What's new"}
          </button>
        )}
        <button className="btn sm" disabled={u.status === "checking" || u.status === "downloading"} onClick={() => void api.updateCheck()}>
          <RefreshCw size={14} /> Check now
        </button>
      </div>
      <label className="check-row">
        <input type="checkbox" checked={u.auto} onChange={(e) => void api.updateSetAuto(e.target.checked).catch((x) => setErr(errText(x)))} />
        Check for updates automatically
      </label>
      {u.status === "failed" && u.error && a && <div className="error small">{u.error}</div>}
      {err && <div className="error small">{err}</div>}
    </div>
  );
}

/** Shown once when a background check finds a new version. */
export function UpdateBanner({ onOpen }: { onOpen: () => void }) {
  const [version, setVersion] = useState<string | null>(null);
  useEffect(() => {
    const un = listen<string>("update-announce", (e) => setVersion(e.payload));
    return () => void un.then((f) => f());
  }, []);
  if (!version) return null;
  return (
    <div className="update-banner" role="status">
      <span className="grow small">PhDeskAI {version} is available.</span>
      <button
        className="btn sm primary"
        onClick={() => {
          setVersion(null);
          onOpen();
        }}
      >
        See update
      </button>
      <button className="icon-btn sm" aria-label="Dismiss" onClick={() => setVersion(null)}>
        <X size={14} />
      </button>
    </div>
  );
}
