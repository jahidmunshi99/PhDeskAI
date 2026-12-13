import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { ArrowLeft, Check, Download, FilePlus2, Heart, Image as ImageIcon, Search, Trash2, X } from "lucide-react";
import { api } from "../lib/api";
import type { HubChoice, HubModel, HubRepo, LocalModel, ModelDownload } from "../lib/types";
import { Confirm, Modal, gb } from "./Dialogs";

function errText(e: unknown) {
  return typeof e === "string" ? e : e instanceof Error ? e.message : String(e);
}

function count(n: number) {
  return n >= 1e6 ? `${(n / 1e6).toFixed(1)}M` : n >= 1e3 ? `${(n / 1e3).toFixed(0)}K` : String(n);
}

/** How a model's GPU part compares with this computer's memory. */
function fit(main: number, ram: number): { text: string; cls: string } {
  if (!ram) return { text: "", cls: "" };
  if (main <= ram * 0.55) return { text: "Fits well", cls: "fit-good" };
  if (main <= ram * 0.72) return { text: "Tight fit", cls: "fit-tight" };
  return { text: "Too big for this computer", cls: "fit-bad" };
}

export function ModelsDialog({
  activePath,
  onUse,
  onChanged,
  onClose,
}: {
  activePath: string;
  onUse: (path: string) => void;
  onChanged: () => void;
  onClose: () => void;
}) {
  const [ask, setAsk] = useState<{ title: string; text: string; action: string; danger?: boolean; onYes: () => void } | null>(null);
  const onConfirm = (title: string, text: string, action: string, onYes: () => void, danger = false) => setAsk({ title, text, action, onYes, danger });
  const [tab, setTab] = useState<"local" | "hub">("local");
  const [local, setLocal] = useState<LocalModel[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [results, setResults] = useState<HubModel[] | null>(null);
  const [searching, setSearching] = useState(false);
  const [repo, setRepo] = useState<HubRepo | null>(null);
  const [loadingRepo, setLoadingRepo] = useState<string | null>(null);
  const [projector, setProjector] = useState(true);
  const [dl, setDl] = useState<ModelDownload | null>(null);
  const [busy, setBusy] = useState(false);
  const searchSeq = useRef(0);

  const reload = () => api.listLocalModels().then(setLocal).catch((e) => setError(errText(e)));
  useEffect(() => {
    void reload();
    const un = listen<ModelDownload>("model-download", (e) => setDl(e.payload));
    return () => void un.then((f) => f());
  }, []);

  const active = activePath || local?.[0]?.path || "";

  async function search(q: string) {
    const seq = ++searchSeq.current;
    setSearching(true);
    setError(null);
    try {
      const r = await api.hubSearch(q);
      if (seq === searchSeq.current) setResults(r);
    } catch (e) {
      if (seq === searchSeq.current) setError(errText(e));
    } finally {
      if (seq === searchSeq.current) setSearching(false);
    }
  }

  async function openRepo(id: string) {
    setLoadingRepo(id);
    setError(null);
    try {
      setRepo(await api.hubFiles(id));
    } catch (e) {
      setError(errText(e));
    } finally {
      setLoadingRepo(null);
    }
  }

  async function download(c: HubChoice) {
    if (!repo) return;
    const proj = projector && repo.projectors.length ? pickProjector(repo, c) : null;
    setBusy(true);
    setError(null);
    setDl({ id: repo.id, file: c.name, done: 0, total: c.size + (proj?.size ?? 0) });
    try {
      const m = await api.hubDownload(repo.id, c.key, proj?.path ?? null);
      await reload();
      onChanged();
      setRepo(null);
      setTab("local");
      onConfirm("Model downloaded", `${m.name} is ready. Use it for chats now?`, "Use it", () => onUse(m.path));
    } catch (e) {
      const t = errText(e);
      if (t !== "download stopped") setError(t);
    } finally {
      setBusy(false);
      setDl(null);
    }
  }

  function remove(m: LocalModel) {
    onConfirm(
      "Delete model?",
      `This deletes ${m.name} (${gb(m.size_bytes)}${m.parts > 1 ? `, ${m.parts} files` : ""}) from your computer. It cannot be undone; you can download it again later.`,
      "Delete",
      () => {
        api
          .deleteModel(m.path)
          .then(async () => {
            await reload();
            onChanged();
          })
          .catch((e) => setError(errText(e)));
      },
      true,
    );
  }

  async function addFile() {
    try {
      const m = await api.pickModelFile();
      if (m) {
        setLocal((l) => [m, ...(l ?? []).filter((x) => x.path !== m.path)]);
        onUse(m.path);
      }
    } catch (e) {
      setError(errText(e));
    }
  }

  const progress = dl && (
    <div className="dl-progress" role="status">
      <div className="row">
        <span className="small grow ellipsis">
          {dl.file.startsWith("Checking") ? `${dl.file}…` : `Downloading ${dl.file}`} · {gb(dl.done)} of {gb(dl.total)}
        </span>
        <button className="btn sm" onClick={() => void api.cancelModelDownload()}>
          <X size={14} /> Stop
        </button>
      </div>
      <div className="dl-meter">
        <div style={{ width: `${dl.total ? Math.min(100, (dl.done / dl.total) * 100) : 0}%` }} />
      </div>
      <small className="muted">Stopped downloads continue where they left off next time.</small>
    </div>
  );

  return (
    <Modal title="Models" wide onClose={onClose}>
      {ask && <Confirm {...ask} onClose={() => setAsk(null)} />}
      <div className="seg models-tabs" role="tablist">
        <button role="tab" aria-selected={tab === "local"} className={tab === "local" ? "on" : ""} onClick={() => setTab("local")}>
          On this computer
        </button>
        <button
          role="tab"
          aria-selected={tab === "hub"}
          className={tab === "hub" ? "on" : ""}
          onClick={() => {
            setTab("hub");
            if (!results && !searching) void search("");
          }}
        >
          Download
        </button>
      </div>
      {error && <div className="error-card">{error}</div>}
      {progress}

      {tab === "local" && (
        <div className="models-list">
          {local === null && <p className="muted">Loading…</p>}
          {local?.length === 0 && <p className="muted">No chat model yet. Download one, or add a .gguf file you already have.</p>}
          {local?.map((m) => (
            <div key={m.path} className={`model-row${m.path === active ? " on" : ""}`}>
              <div className="grow min0">
                <div className="model-name ellipsis">{m.name}</div>
                <div className="small muted">
                  {gb(m.size_bytes)}
                  {m.parts > 1 ? ` · ${m.parts} files` : ""}
                  {m.mmproj ? " · sees pictures" : ""}
                </div>
              </div>
              {m.path === active ? (
                <span className="badge">
                  <Check size={13} /> In use
                </span>
              ) : (
                <button className="btn sm" onClick={() => onUse(m.path)}>
                  Use
                </button>
              )}
              <button className="icon-btn" aria-label={`Delete ${m.name}`} title="Delete" disabled={busy} onClick={() => remove(m)}>
                <Trash2 size={16} />
              </button>
            </div>
          ))}
          <div className="modal-actions">
            <button className="btn sm" onClick={() => void addFile()}>
              <FilePlus2 size={14} /> Add model file…
            </button>
            <button className="btn sm primary" onClick={() => setTab("hub")}>
              <Download size={14} /> Download a model
            </button>
          </div>
        </div>
      )}

      {tab === "hub" && !repo && (
        <>
          <form
            className="row hub-search"
            onSubmit={(e) => {
              e.preventDefault();
              void search(query);
            }}
          >
            <input className="input grow" placeholder="Search models on Hugging Face (e.g. qwen coder, gemma)" value={query} onChange={(e) => setQuery(e.target.value)} autoFocus />
            <button className="btn" type="submit" disabled={searching}>
              <Search size={15} /> Search
            </button>
          </form>
          <small className="muted">GGUF models only, most downloaded first. Public models only — no account needed.</small>
          <div className="models-list">
            {searching && <p className="muted">Searching…</p>}
            {!searching && results?.length === 0 && <p className="muted">Nothing found.</p>}
            {!searching &&
              results?.map((r) => (
                <button key={r.id} className="model-row hub-row" disabled={r.gated || loadingRepo !== null} onClick={() => void openRepo(r.id)}>
                  <div className="grow min0">
                    <div className="model-name ellipsis">{r.id}</div>
                    <div className="small muted">
                      <Download size={12} /> {count(r.downloads)} · <Heart size={12} /> {count(r.likes)}
                      {r.gated ? " · needs a Hugging Face sign-in (not supported)" : ""}
                    </div>
                  </div>
                  {loadingRepo === r.id && <span className="small muted">Loading…</span>}
                </button>
              ))}
          </div>
        </>
      )}

      {tab === "hub" && repo && (
        <>
          <div className="row">
            <button className="btn sm" onClick={() => setRepo(null)}>
              <ArrowLeft size={14} /> Back
            </button>
            <span className="model-name grow ellipsis">{repo.id}</span>
          </div>
          <small className="muted">
            Pick one size. Smaller files are faster and lighter; bigger ones (Q6, Q8) answer a little better.
            {repo.free_disk_bytes !== null ? ` Free disk: ${gb(repo.free_disk_bytes)}.` : ""}
          </small>
          {repo.projectors.length > 0 && (
            <label className="check-row">
              <input type="checkbox" checked={projector} onChange={(e) => setProjector(e.target.checked)} />
              <ImageIcon size={15} /> Also download the picture reader, so the model can see screenshots ({gb(pickProjector(repo, null)?.size ?? 0)})
            </label>
          )}
          <div className="models-list">
            {repo.choices.length === 0 && <p className="muted">This repository has no GGUF model PhDeskAI can use.</p>}
            {repo.choices.map((c) => {
              const f = fit(c.main_size, repo.ram_bytes);
              const have = repo.installed.includes(c.key);
              return (
                <div key={c.key} className="model-row">
                  <div className="grow min0">
                    <div className="model-name ellipsis">{c.name}</div>
                    <div className="small muted">
                      {gb(c.size)}
                      {c.files.length > 1 ? ` · ${c.files.length} files` : ""}
                      {c.note ? ` · ${c.note}` : ""}
                      {f.text && (
                        <>
                          {" · "}
                          <span className={f.cls}>{f.text}</span>
                        </>
                      )}
                    </div>
                  </div>
                  {have ? (
                    <span className="badge">
                      <Check size={13} /> Downloaded
                    </span>
                  ) : (
                    <button className="btn sm primary" disabled={busy} onClick={() => void download(c)}>
                      <Download size={14} /> Download
                    </button>
                  )}
                </div>
              );
            })}
          </div>
        </>
      )}
    </Modal>
  );
}

/** The projector that goes with a choice: the only one, else F16/BF16 (best quality), else the smallest. */
function pickProjector(repo: HubRepo, _c: HubChoice | null) {
  const p = repo.projectors;
  if (p.length <= 1) return p[0] ?? null;
  return p.find((x) => /(^|[-_.])b?f16/i.test(x.path)) ?? [...p].sort((a, b) => a.size - b.size)[0]!;
}
