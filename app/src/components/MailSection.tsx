import { useEffect, useState } from "react";
import { api } from "../lib/api";
import type { MailAccountForm, MailAccountView } from "../lib/types";

const EMPTY: MailAccountForm = { id: "", name: "", email: "", host: "", port: 993, user: "", password: "" };

/** Settings › Mail: IMAP accounts the AI may read, search and save drafts in (never send). The password is
 *  write-only: it is never shown again, and an empty field keeps the stored one. */
export function MailSection({ onError }: { onError: (e: string) => void }) {
  const [list, setList] = useState<MailAccountView[] | null>(null);
  const [form, setForm] = useState<MailAccountForm | null>(null);
  const [hadPassword, setHadPassword] = useState(false);
  const [status, setStatus] = useState<Record<string, string>>({});
  const [confirmDel, setConfirmDel] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const load = () => api.mailAccounts().then(setList, (e) => onError(String(e)));
  useEffect(() => {
    void load();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  const emailChanged = async (email: string) => {
    if (!form) return;
    const next = { ...form, email };
    // The user name is usually the whole address; the server follows the address's domain when known.
    if (!form.user || form.user === form.email) next.user = email;
    if (!form.host) {
      const h = await api.mailGuessHost(email).catch(() => null);
      if (h) next.host = h;
    }
    setForm(next);
  };

  const save = async () => {
    if (!form) return;
    setBusy(true);
    try {
      const v = await api.mailSave(form);
      setForm(null);
      await load();
      setStatus((s) => ({ ...s, [v.id]: "Testing…" }));
      api.mailTest(v.id).then(
        (t) => setStatus((s) => ({ ...s, [v.id]: t })),
        (e) => setStatus((s) => ({ ...s, [v.id]: String(e) })),
      );
    } catch (e) {
      onError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const test = (id: string) => {
    setStatus((s) => ({ ...s, [id]: "Testing…" }));
    api.mailTest(id).then(
      (t) => setStatus((s) => ({ ...s, [id]: t })),
      (e) => setStatus((s) => ({ ...s, [id]: String(e) })),
    );
  };

  const del = async (id: string) => {
    setConfirmDel(null);
    try {
      await api.mailDelete(id);
      await load();
    } catch (e) {
      onError(String(e));
    }
  };

  return (
    <div className="mail-section">
      <p className="muted small">
        The AI can list, search and read your mail, and save reply drafts that you check and send yourself. It can never send, move or delete mail, and
        reading never marks anything as read. Gmail, Yahoo and iCloud need an <strong>app password</strong> (made in your account’s security settings), not
        your normal password. Outlook.com / Hotmail accounts don’t allow passwords for this any more, so they can’t be added yet.
      </p>
      {list && list.length > 0 && (
        <div className="learned-list" role="list" aria-label="Mail accounts">
          {list.map((a) => (
            <div className="mail-row" role="listitem" key={a.id}>
              <div className="mail-row-main">
                <strong>{a.name}</strong> <span className="muted small">{a.email}</span>
                <div className="muted small">
                  {a.host}:{a.port}
                  {a.has_password ? "" : " · no password saved"}
                  {status[a.id] ? ` · ${status[a.id]}` : ""}
                </div>
              </div>
              <div className="mail-row-actions">
                <button type="button" className="btn sm" onClick={() => test(a.id)} title="Sign in and count the folders (changes nothing)">
                  Test
                </button>
                <button
                  type="button"
                  className="btn sm"
                  onClick={() => {
                    setForm({ ...a, password: "" });
                    setHadPassword(a.has_password);
                  }}
                >
                  Edit
                </button>
                {confirmDel === a.id ? (
                  <>
                    <button type="button" className="btn sm danger" onClick={() => void del(a.id)}>
                      Delete
                    </button>
                    <button type="button" className="btn sm" onClick={() => setConfirmDel(null)}>
                      Keep
                    </button>
                  </>
                ) : (
                  <button type="button" className="btn sm" onClick={() => setConfirmDel(a.id)} title="Remove from PhDeskAI (your mailbox is not touched)">
                    Remove
                  </button>
                )}
              </div>
            </div>
          ))}
        </div>
      )}
      {form ? (
        <div className="mail-form">
          <label className="field">
            <span>Address</span>
            <input className="input" type="email" autoComplete="off" value={form.email} placeholder="me@example.com" onChange={(e) => void emailChanged(e.target.value.trim())} />
          </label>
          <label className="field">
            <span>Name in PhDeskAI</span>
            <input className="input" value={form.name} placeholder="work, gmail…" onChange={(e) => setForm({ ...form, name: e.target.value })} />
          </label>
          <div className="mail-form-pair">
            <label className="field">
              <span>IMAP server</span>
              <input className="input" autoComplete="off" value={form.host} placeholder="imap.example.com" onChange={(e) => setForm({ ...form, host: e.target.value.trim() })} />
            </label>
            <label className="field mail-port">
              <span>Port</span>
              <input className="input" inputMode="numeric" value={String(form.port || "")} onChange={(e) => setForm({ ...form, port: Number(e.target.value.replace(/\D/g, "")) || 0 })} />
            </label>
          </div>
          <label className="field">
            <span>User name</span>
            <input className="input" autoComplete="off" value={form.user} onChange={(e) => setForm({ ...form, user: e.target.value })} />
          </label>
          <label className="field">
            <span>Password {hadPassword && <em className="muted">(one is stored)</em>}</span>
            <input
              className="input"
              type="password"
              autoComplete="new-password"
              value={form.password}
              placeholder={hadPassword ? "Leave empty to keep the stored one" : "App password"}
              onChange={(e) => setForm({ ...form, password: e.target.value })}
            />
          </label>
          <p className="muted small">PhDeskAI keeps it in its own private settings file on this computer. Changing the server or user name forgets the old one.</p>
          <div className="mail-form-actions">
            <button type="button" className="btn" onClick={() => setForm(null)}>
              Cancel
            </button>
            <button type="button" className="btn primary" disabled={busy || !form.email || !form.host || !form.user} onClick={() => void save()}>
              Save and test
            </button>
          </div>
        </div>
      ) : (
        <button
          type="button"
          className="btn sm"
          onClick={() => {
            setForm({ ...EMPTY });
            setHadPassword(false);
          }}
        >
          Add mail account
        </button>
      )}
    </div>
  );
}
