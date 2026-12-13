import { useState } from "react";
import { DatabaseBackup, RotateCcw } from "lucide-react";
import { api, errText } from "../lib/api";
import { Modal } from "./Dialogs";

function size(n: number): string {
  if (n < 1024 * 1024) return `${Math.max(1, Math.round(n / 1024))} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`;
  return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

/** Settings › Backup & restore: one password-locked file with everything except downloaded models. */
export function BackupSection() {
  const [open, setOpen] = useState<"backup" | "restore" | null>(null);
  return (
    <div className="backup-section">
      <p className="muted small">
        One file with your settings, chats, memory, skills, projects, servers, API keys and SSH keys, locked with a password you choose. Downloaded models are left out (download them again after a restore).
      </p>
      <div className="row-gap">
        <button className="btn sm" onClick={() => setOpen("backup")}>
          <DatabaseBackup size={14} /> Back up…
        </button>
        <button className="btn sm" onClick={() => setOpen("restore")}>
          <RotateCcw size={14} /> Restore…
        </button>
      </div>
      {open === "backup" && <BackupDialog onClose={() => setOpen(null)} />}
      {open === "restore" && <RestoreDialog onClose={() => setOpen(null)} />}
    </div>
  );
}

function BackupDialog({ onClose }: { onClose: () => void }) {
  const [pw, setPw] = useState("");
  const [pw2, setPw2] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [done, setDone] = useState("");
  const short = pw.length > 0 && [...pw].length < 8;
  const differ = pw2.length > 0 && pw !== pw2;
  async function go() {
    setBusy(true);
    setError("");
    try {
      const r = await api.backupCreate(pw);
      if (r) setDone(`Saved ${r[1].files} files (${size(r[1].bytes)} before packing) to ${r[0]}`);
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <Modal title="Back up PhDeskAI" onClose={busy ? () => {} : onClose}>
      {done ? (
        <>
          <p className="small">{done}</p>
          <p className="muted small">Keep the password safe: without it the backup cannot be opened, not even by PhDeskAI.</p>
          <div className="modal-actions">
            <button className="btn primary" onClick={onClose}>
              Done
            </button>
          </div>
        </>
      ) : (
        <>
          <label className="field">
            <span>Password for this backup (at least 8 characters)</span>
            <input className="input" type="password" autoComplete="new-password" value={pw} onChange={(e) => setPw(e.target.value)} />
          </label>
          <label className="field">
            <span>Password again</span>
            <input className="input" type="password" autoComplete="new-password" value={pw2} onChange={(e) => setPw2(e.target.value)} />
          </label>
          {short && <div className="warn small">At least 8 characters.</div>}
          {differ && <div className="warn small">The two passwords are not the same.</div>}
          {error && <div className="error small">{error}</div>}
          <div className="modal-actions">
            <button className="btn" disabled={busy} onClick={onClose}>
              Cancel
            </button>
            <button className="btn primary" disabled={busy || short || pw.length === 0 || pw !== pw2} onClick={() => void go()}>
              {busy ? "Backing up…" : "Choose where to save…"}
            </button>
          </div>
        </>
      )}
    </Modal>
  );
}

function RestoreDialog({ onClose }: { onClose: () => void }) {
  const [pw, setPw] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [ready, setReady] = useState("");
  async function go() {
    setBusy(true);
    setError("");
    try {
      const r = await api.backupStage(pw);
      if (r) setReady(`The backup is checked and ready: ${r.files} files (${size(r.bytes)}).`);
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <Modal title="Restore a backup" onClose={busy ? () => {} : onClose}>
      {ready ? (
        <>
          <p className="small">{ready}</p>
          <p className="muted small">PhDeskAI restarts to swap it in. Your current data is moved to a restore-old folder in PhDeskAI's data folder, so nothing is lost.</p>
          <div className="modal-actions">
            <button className="btn" onClick={onClose}>
              Later (at the next start)
            </button>
            <button className="btn primary" onClick={() => void api.appRestart().catch((e) => setError(errText(e)))}>
              Restart now
            </button>
          </div>
          {error && <div className="error small">{error}</div>}
        </>
      ) : (
        <>
          <p className="small">
            This replaces your current settings, chats, memory, skills, projects, servers and keys with the backup's. Downloaded models stay as they are.
          </p>
          <label className="field">
            <span>The backup's password</span>
            <input className="input" type="password" autoComplete="current-password" value={pw} onChange={(e) => setPw(e.target.value)} />
          </label>
          {error && <div className="error small">{error}</div>}
          <div className="modal-actions">
            <button className="btn" disabled={busy} onClick={onClose}>
              Cancel
            </button>
            <button className="btn primary" disabled={busy || pw.length === 0} onClick={() => void go()}>
              {busy ? "Checking…" : "Choose backup file…"}
            </button>
          </div>
        </>
      )}
    </Modal>
  );
}
