import { useEffect, useRef, useState, type ReactNode } from "react";
import { ArrowUp, AtSign, Blocks, FileText, FolderOpen, ListPlus, Paperclip, Plus, ScanLine, SlidersHorizontal, Square, X } from "lucide-react";
import { VoiceButton } from "./VoiceButton";
import { ScreenPick } from "./ScreenPick";
import { PopMenu, type MenuBreak, type MenuItem } from "./PopMenu";
import { ConnectorTile } from "./ConnectorTile";
import { api, errText } from "../lib/api";
import { keys } from "../lib/platform";
import { dataUrlToScaled, fileToText, imageToDataUrl, isImage, uid } from "../lib/files";
import type { DraftFile, DraftImage, McpServer } from "../lib/types";
import { matchSlash, parseSlash, type SlashCmd } from "../lib/slash";

export interface Outgoing {
  text: string;
  images: string[];
  files: { name: string; text: string }[];
  mentions: string[];
}

interface Props {
  /** While answering: a message sent now waits here and goes out when the answer ends. */
  onQueue: (o: Outgoing) => void;
  queued: Outgoing[];
  onUnqueue: (index: number) => void;
  projectId: string | null;
  running: boolean;
  canCapture: boolean;
  visionOff: boolean;
  onSend: (o: Outgoing) => Promise<boolean>;
  onStop: () => void;
  onError: (msg: string) => void;
  onAddFolder: () => void;
  focusKey: string;
  /** The chat draws pictures: the message is the picture's description. */
  imageMode?: boolean;
  /** Takes @-mentions sent from the Files panel (the main chat's composer). */
  takesMentions?: boolean;
  /** Send in a forked chat (a copy of this conversation). */
  onFork?: (o: Outgoing) => Promise<boolean>;
  /** A suggested reply ("1/a, 2/b"), shown as ghost text while the box is empty: Tab or → takes it, Enter sends it. */
  suggestion?: string | null;
  /** The AI's guess at the user's next message: ghost text too, but only Tab or → takes it (Enter never sends it). */
  guess?: string | null;
  /** The `/` commands offered here (built-in ones and the user's skills). */
  commands?: SlashCmd[];
  /** Runs a window command (`kind: "local"`); returns whether it was done (the box is then cleared). */
  onCommand?: (name: string, arg: string) => boolean;
  /** The model, thinking and permission menus, in the bottom row. */
  /** Right after the + buttons (Code's start screen: the project folder). */
  lead?: ReactNode;
  bar?: ReactNode;
  /** What the empty box says. */
  placeholder?: string;
  /** The connectors that are on, each with its switch for this chat. */
  connectors?: { list: McpServer[]; off: string[]; onToggle: (id: string, on: boolean) => void; onManage: () => void };
  /** Text to put in the box (a start-screen button); each new object counts once. */
  fill?: { text: string } | null;
}

/** The @word being typed at the caret, if any. */
function mentionAt(text: string, caret: number): { start: number; query: string } | null {
  const before = text.slice(0, caret);
  const m = /(^|\s)@([^\s@]*)$/.exec(before);
  if (!m) return null;
  return { start: caret - m[2].length - 1, query: m[2] };
}

/** What was typed but not sent when a message box went away (Settings or Connectors was opened), by chat. */
const kept = new Map<string, { text: string; images: DraftImage[]; files: DraftFile[] }>();

export function Composer({ projectId, running, canCapture, visionOff, onSend, onStop, onError, onAddFolder, focusKey, imageMode, onQueue, queued, onUnqueue, takesMentions, onFork, suggestion, guess, commands, onCommand, lead, bar, placeholder, connectors, fill }: Props) {
  const [slash, setSlash] = useState<{ items: SlashCmd[]; index: number } | null>(null);
  const [text, setText] = useState(() => kept.get(focusKey)?.text ?? "");
  const [images, setImages] = useState<DraftImage[]>(() => kept.get(focusKey)?.images ?? []);
  const [files, setFiles] = useState<DraftFile[]>(() => kept.get(focusKey)?.files ?? []);
  const unsent = useRef({ key: focusKey, text, images, files });
  unsent.current = { key: focusKey, text, images, files };
  useEffect(() => {
    kept.delete(focusKey);
    return () => {
      const { key, ...d } = unsent.current;
      if (d.text || d.images.length || d.files.length) kept.set(key, d);
    };
  }, []);
  const [mentioned, setMentioned] = useState<Set<string>>(new Set());
  const [suggest, setSuggest] = useState<{ start: number; items: string[]; index: number } | null>(null);
  const [dragging, setDragging] = useState(false);
  const [busy, setBusy] = useState(false);
  const [picking, setPicking] = useState<string | null>(null);
  const ta = useRef<HTMLTextAreaElement>(null);
  // Voice transcripts inserted since the last send, to learn from what the user corrected.
  const voiceHeard = useRef<string[]>([]);
  const fileInput = useRef<HTMLInputElement>(null);
  const suggestSeq = useRef(0);

  useEffect(() => {
    ta.current?.focus();
  }, [focusKey]);

  // "Mention in chat" in the Files panel: adds @path at the end of the draft.
  useEffect(() => {
    if (!takesMentions) return;
    const on = (e: Event) => {
      const path = (e as CustomEvent<string>).detail;
      if (typeof path !== "string" || !path) return;
      setMentioned((m) => new Set(m).add(path));
      setText((t) => `${t}${t && !/\s$/.test(t) ? " " : ""}@${path} `);
      requestAnimationFrame(() => {
        const el = ta.current;
        if (el) {
          el.focus();
          el.setSelectionRange(el.value.length, el.value.length);
        }
      });
    };
    window.addEventListener("phdeskai-mention", on);
    return () => window.removeEventListener("phdeskai-mention", on);
  }, [takesMentions]);

  useEffect(() => {
    const el = ta.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = Math.min(el.scrollHeight, 260) + "px";
    el.style.overflowY = el.scrollHeight > 260 ? "auto" : "hidden"; // no scrollbar until it is needed
  }, [text]);

  useEffect(() => {
    if (!fill) return;
    if (fill.text) setText((t) => t || fill.text);
    requestAnimationFrame(() => {
      const el = ta.current;
      el?.focus();
      el?.setSelectionRange(el.value.length, el.value.length);
    });
  }, [fill]);

  const connectorItems = (): (MenuItem | MenuBreak)[] =>
    connectors
      ? [
          ...connectors.list.map((c) => ({
            key: `c-${c.id}`,
            label: c.name,
            icon: <ConnectorTile name={c.name} url={c.url} />,
            toggle: true,
            checked: !connectors.off.includes(c.id),
            // What the model may use is fixed while it answers.
            disabled: running,
            desc: running ? "After this answer" : undefined,
            onPick: () => connectors.onToggle(c.id, connectors.off.includes(c.id)),
          })),
          { key: "c-manage", label: connectors.list.length ? "Manage connectors" : "Add connectors", icon: <Blocks size={16} />, onPick: connectors.onManage },
        ]
      : [];

  async function addBlobs(list: File[]) {
    for (const f of list) {
      try {
        if (isImage(f)) {
          const url = await imageToDataUrl(f);
          setImages((x) => [...x, { id: uid(), url, name: f.name || "image" }]);
        } else {
          const t = await fileToText(f);
          setFiles((x) => [...x, { id: uid(), name: f.name, text: t }]);
        }
      } catch (e) {
        onError(errText(e));
      }
    }
  }

  async function addShot(png: string) {
    const url = await dataUrlToScaled(png);
    setImages((x) => [...x, { id: uid(), url, name: "Screenshot" }]);
  }

  async function capture() {
    try {
      const shot = await api.captureScreenshot();
      if (shot?.pick) {
        // Windows: the whole screen came back and the window covers it; the user picks the part (ScreenPick).
        setPicking(shot.url);
        return;
      }
      if (shot) await addShot(shot.url);
      ta.current?.focus();
    } catch (e) {
      onError(errText(e));
    }
  }

  async function picked(png: string | null) {
    setPicking(null);
    try {
      await api.captureRestore();
      if (png) await addShot(png);
    } catch (e) {
      onError(errText(e));
    }
    ta.current?.focus();
  }

  // The composer going away while the picture is shown must still give the window back.
  const pickingNow = useRef(false);
  pickingNow.current = picking !== null;
  useEffect(() => () => {
    if (pickingNow.current) void api.captureRestore().catch(() => {});
  }, []);

  async function updateSuggest(value: string, caret: number) {
    if (!projectId) return setSuggest(null);
    const m = mentionAt(value, caret);
    if (!m) return setSuggest(null);
    const seq = ++suggestSeq.current;
    try {
      const items = await api.findFiles(projectId, m.query);
      if (seq === suggestSeq.current) setSuggest(items.length ? { start: m.start, items, index: 0 } : null);
    } catch {
      setSuggest(null);
    }
  }

  function pick(path: string) {
    const el = ta.current;
    if (!el || !suggest) return;
    const caret = el.selectionStart;
    const next = text.slice(0, suggest.start) + "@" + path + " " + text.slice(caret);
    setText(next);
    setMentioned((s) => new Set(s).add(path));
    setSuggest(null);
    const pos = suggest.start + path.length + 2;
    requestAnimationFrame(() => {
      el.focus();
      el.setSelectionRange(pos, pos);
    });
  }

  /** Types an @ at the caret and opens the file suggestions. */
  function startMention() {
    const el = ta.current;
    if (!el) return;
    const pos = el.selectionStart;
    const pre = text.slice(0, pos);
    const next = pre + (pre && !/\s$/.test(pre) ? " @" : "@") + text.slice(pos);
    setText(next);
    const caret = next.length - (text.length - pos);
    requestAnimationFrame(() => {
      el.focus();
      el.setSelectionRange(caret, caret);
      void updateSuggest(next, caret);
    });
  }

  /** how: send now (or queue while answering), queue for later, or send in a forked chat. */
  /** Learns from voice text the user corrected before sending (whatever way it is sent). */
  function learnFrom(sent: string) {
    const heard = voiceHeard.current.join(" ").trim();
    voiceHeard.current = [];
    if (heard && heard !== sent) void api.learnVoice(heard, sent).catch(() => {});
  }

  /** The popup of `/` commands while the first word is being typed. */
  function updateSlash(value: string) {
    if (!commands?.length || !/^\/[\w-]*$/.test(value)) {
      setSlash(null);
      return;
    }
    const items = matchSlash(commands, value.slice(1));
    setSlash(items.length ? { items, index: 0 } : null);
  }

  /** Tab / click: put the command in the box. Enter: run it when it needs nothing more. */
  function pickSlash(c: SlashCmd, run: boolean) {
    setSlash(null);
    const needsArg = !!c.args && c.args.startsWith("<");
    if (run && !needsArg) {
      if (c.kind === "local" && onCommand) {
        if (onCommand(c.name, "")) setText("");
        return;
      }
      void send("send", `/${c.name}`);
      return;
    }
    const v = `/${c.name}${c.args ? " " : ""}`;
    setText(v);
    requestAnimationFrame(() => {
      ta.current?.focus();
      ta.current?.setSelectionRange(v.length, v.length);
    });
  }

  async function send(how: "send" | "queue" | "fork" = "send", typed?: string) {
    if (busy) return;
    const t = (typed ?? text).trim();
    if (!t && !images.length && !files.length) return;
    // A window command (/model, /perm auto …) acts here and is not sent.
    const sl = parseSlash(t);
    const cmd = sl && commands?.find((c) => c.kind === "local" && c.name === sl.name);
    if (sl && cmd && onCommand) {
      if (onCommand(sl.name, sl.arg)) {
        setText("");
        setSlash(null);
      }
      return;
    }
    learnFrom(t);
    const mentions = [...mentioned].filter((p) => text.includes("@" + p));
    if (how === "fork" && onFork) {
      setBusy(true);
      const ok = await onFork({ text: t, images: images.map((i) => i.url), files: files.map((f) => ({ name: f.name, text: f.text })), mentions });
      setBusy(false);
      if (ok) {
        setText("");
        setImages([]);
        setFiles([]);
        setMentioned(new Set());
      }
      return;
    }
    if (running || how === "queue") {
      onQueue({ text: t, images: images.map((i) => i.url), files: files.map((f) => ({ name: f.name, text: f.text })), mentions });
      setText("");
      setImages([]);
      setFiles([]);
      setMentioned(new Set());
      return;
    }
    setBusy(true);
    const ok = await onSend({ text: t, images: images.map((i) => i.url), files: files.map((f) => ({ name: f.name, text: f.text })), mentions });
    setBusy(false);
    if (ok) {
      unsent.current = { key: focusKey, text: "", images: [], files: [] };
      kept.delete(focusKey);
      setText("");
      setImages([]);
      setFiles([]);
      setMentioned(new Set());
    }
  }

  // Ghost text only while nothing is drafted and nothing is answering.
  const idle = !text && !images.length && !files.length && !running;
  const ghost = idle ? suggestion || guess || null : null;
  // Only an answer to the question card goes out on Enter; a guess has to be taken into the box first.
  const ghostSends = !!(ghost && suggestion);

  return (
    <div
      className={`composer ${dragging ? "dragging" : ""}`}
      onDragOver={(e) => {
        if (e.dataTransfer.types.includes("Files")) {
          e.preventDefault();
          setDragging(true);
        }
      }}
      onDragLeave={() => setDragging(false)}
      onDrop={(e) => {
        e.preventDefault();
        setDragging(false);
        void addBlobs([...e.dataTransfer.files]);
      }}
    >
      {picking && <ScreenPick url={picking} onDone={(png) => void picked(png)} />}
      {queued.length > 0 && (
        <div className="queued" aria-label="Queued messages">
          {queued.map((q, i) => (
            <div key={i} className="queued-item">
              <ListPlus size={14} className="muted" />
              <span className="grow ellipsis small">{q.text || `${q.images.length + q.files.length} attachment(s)`}</span>
              <span className="muted small">sends after this answer</span>
              <button className="icon-btn sm" aria-label="Remove queued message" title="Remove" onClick={() => onUnqueue(i)}>
                <X size={14} />
              </button>
            </div>
          ))}
        </div>
      )}
      {slash && (
        <div className="suggest slash-list" role="listbox" aria-label="Commands">
          {slash.items.map((c, i) => (
            <button
              key={c.name}
              role="option"
              aria-selected={i === slash.index}
              className={i === slash.index ? "active" : ""}
              onMouseDown={(e) => {
                e.preventDefault();
                pickSlash(c, false);
              }}
            >
              <span className="slash-name">/{c.name}{c.args ? <span className="muted"> {c.args}</span> : null}</span>
              <span className="slash-desc small muted">{c.desc}</span>
            </button>
          ))}
        </div>
      )}
      {suggest && (
        <div className="suggest" role="listbox">
          {suggest.items.map((p, i) => (
            <button
              key={p}
              role="option"
              aria-selected={i === suggest.index}
              className={i === suggest.index ? "active" : ""}
              onMouseDown={(e) => {
                e.preventDefault();
                pick(p);
              }}
            >
              {p}
            </button>
          ))}
        </div>
      )}
      {(images.length > 0 || files.length > 0) && (
        <div className="drafts">
          {images.map((i) => (
            <div key={i.id} className="draft-img">
              <img src={i.url} alt={i.name} />
              <button className="x" aria-label="Remove image" onClick={() => setImages((x) => x.filter((y) => y.id !== i.id))}>
                <X size={12} />
              </button>
            </div>
          ))}
          {files.map((f) => (
            <span key={f.id} className="chip">
              <FileText size={13} /> {f.name}
              <button className="x-inline" aria-label={`Remove ${f.name}`} onClick={() => setFiles((x) => x.filter((y) => y.id !== f.id))}>
                <X size={12} />
              </button>
            </span>
          ))}
        </div>
      )}
      {visionOff && images.length > 0 && <div className="warn small">This model is text-only and cannot see images.</div>}
        <textarea
          ref={ta}
          className="composer-input"
          aria-label="Message"
          rows={1}
          value={text}
          data-ghost={ghost ? "" : undefined}
          placeholder={ghost ? (ghostSends ? `${ghost}   — Tab to edit, ↵ to send` : `${ghost}   — Tab to use`) : imageMode ? "Describe the picture (“words in quotes” go on it), or ask a question…" : placeholder ?? (projectId ? "Ask, or describe a change…  (@ to mention a file)" : "Reply to PhDeskAI")}
          onChange={(e) => {
            setText(e.target.value);
            // A cleared draft is a new message, not a correction of what was spoken.
            if (!e.target.value.trim()) voiceHeard.current = [];
            void updateSuggest(e.target.value, e.target.selectionStart);
            updateSlash(e.target.value);
          }}
          onPaste={(e) => {
            const blobs = [...e.clipboardData.files];
            if (blobs.length) {
              e.preventDefault();
              void addBlobs(blobs);
            }
          }}
          onKeyDown={(e) => {
            if (slash && !e.nativeEvent.isComposing) {
              if (e.key === "ArrowDown" || e.key === "ArrowUp") {
                e.preventDefault();
                const n = slash.items.length;
                setSlash({ ...slash, index: (slash.index + (e.key === "ArrowDown" ? 1 : n - 1)) % n });
                return;
              }
              if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey)) {
                e.preventDefault();
                pickSlash(slash.items[slash.index]!, e.key === "Enter");
                return;
              }
              if (e.key === "Escape") {
                e.stopPropagation();
                setSlash(null);
                return;
              }
            }
            if (suggest) {
              if (e.key === "ArrowDown") {
                e.preventDefault();
                setSuggest({ ...suggest, index: (suggest.index + 1) % suggest.items.length });
                return;
              }
              if (e.key === "ArrowUp") {
                e.preventDefault();
                setSuggest({ ...suggest, index: (suggest.index - 1 + suggest.items.length) % suggest.items.length });
                return;
              }
              if (e.key === "Enter" || e.key === "Tab") {
                e.preventDefault();
                pick(suggest.items[suggest.index]!);
                return;
              }
              if (e.key === "Escape") {
                e.stopPropagation();
                setSuggest(null);
                return;
              }
            }
            // The suggested reply: Tab / → put it in the box; Enter sends it as it is.
            if (ghost && !e.nativeEvent.isComposing && !e.shiftKey && !e.metaKey && !e.ctrlKey && !e.altKey) {
              if (e.key === "Tab" || e.key === "ArrowRight") {
                e.preventDefault();
                setText(ghost);
                requestAnimationFrame(() => ta.current?.setSelectionRange(ghost.length, ghost.length));
                return;
              }
              if (e.key === "Enter" && ghostSends) {
                e.preventDefault();
                void send("send", ghost);
                return;
              }
            }
            if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "u") {
              e.preventDefault();
              fileInput.current?.click();
              return;
            }
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              // ⌥⌘↵ forked chat, ⌘↵ queue for later, ↵ send.
              void send((e.metaKey || e.ctrlKey) && e.altKey && onFork ? "fork" : (e.metaKey || e.ctrlKey) && running ? "queue" : "send");
            }
          }}
        />
      <div className="composer-row">
        <PopMenu
          label="Add"
          title={connectors ? "Add files, a folder or connectors" : "Add files, a screenshot or a folder"}
          triggerClass="icon-btn plus-btn"
          trigger={<Plus size={18} />}
          items={() => [
            { key: "files", label: "Add files or photos", icon: <Paperclip size={16} />, kbd: keys("⌘U"), onPick: () => fileInput.current?.click() },
            ...(canCapture ? [{ key: "shot", label: "Take a screenshot", icon: <ScanLine size={16} />, onPick: () => void capture() }] : []),
            ...(projectId ? [{ key: "mention", label: "Mention a project file", icon: <AtSign size={16} />, kbd: "@", onPick: startMention }] : []),
            { key: "folder", label: projectId ? "Open another folder" : "Add folder", desc: "Work on a project folder in a new chat", icon: <FolderOpen size={16} />, onPick: onAddFolder },
            ...(connectors ? [{ key: "c-sep", sep: true as const, heading: connectors.list.length ? "Connectors in this chat" : undefined }, ...connectorItems()] : []),
          ]}
        />
        {connectors && (
          <PopMenu label="Connectors in this chat" title="Connectors in this chat" heading="Connectors in this chat" triggerClass="icon-btn plus-btn" trigger={<SlidersHorizontal size={17} />} items={connectorItems} />
        )}
        {lead}
        <span className="grow" />
        {bar}
        <VoiceButton
          onError={onError}
          onText={(t) => {
            voiceHeard.current.push(t);
            const el = ta.current;
            const pos = el ? el.selectionStart : text.length;
            const pre = text.slice(0, pos);
            const glue = pre && !/\s$/.test(pre) ? " " : "";
            const next = pre + glue + t + text.slice(pos);
            setText(next);
            requestAnimationFrame(() => {
              el?.focus();
              const caret = (pre + glue + t).length;
              el?.setSelectionRange(caret, caret);
            });
          }}
        />
        {running && (text.trim() || images.length > 0 || files.length > 0) && (
          <div className="send-wrap">
            <button className="send-key" aria-label="Queue message" onClick={() => void send("queue")}>
              <ListPlus size={16} />
            </button>
            <div className="send-menu" role="menu" aria-label="Send options">
              <button role="menuitem" onClick={() => void send("queue")}>
                <span className="grow">Queue for later</span> <kbd>↵ {keys("⌘↵")}</kbd>
              </button>
              {onFork && (
                <button role="menuitem" onClick={() => void send("fork")}>
                  <span className="grow">Send in a forked chat</span> <kbd>{keys("⌥⌘↵")}</kbd>
                </button>
              )}
            </div>
          </div>
        )}
        {running ? (
          <button className="icon-btn stop-sq" aria-label="Stop" title="Stop (Esc)" onClick={onStop}>
            <Square size={12} fill="currentColor" />
          </button>
        ) : (
          !(text.trim() || images.length > 0 || files.length > 0) ? (
            <button className="send-key" aria-label="Send" disabled>
              <ArrowUp size={17} />
            </button>
          ) : (
            <div className="send-wrap">
              <button className="send-key" aria-label="Send" onClick={() => void send()} disabled={busy}>
                <ArrowUp size={17} />
              </button>
              <div className="send-menu" role="menu" aria-label="Send options">
                <button role="menuitem" onClick={() => void send()}>
                  <span className="grow">Send</span> <kbd>↵</kbd>
                </button>
                <button role="menuitem" onClick={() => void send("queue")} disabled title={`Queues while an answer is running (${keys("⌘↵")})`}>
                  <span className="grow">Queue for later</span> <kbd>{keys("⌘↵")}</kbd>
                </button>
                {onFork && (
                  <button role="menuitem" onClick={() => void send("fork")}>
                    <span className="grow">Send in a forked chat</span> <kbd>{keys("⌥⌘↵")}</kbd>
                  </button>
                )}
              </div>
            </div>
          )
        )}
        <input
          ref={fileInput}
          type="file"
          multiple
          hidden
          onChange={(e) => {
            void addBlobs([...(e.target.files ?? [])]);
            e.target.value = "";
          }}
        />
      </div>
    </div>
  );
}
