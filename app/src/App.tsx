import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { listen } from "@tauri-apps/api/event";
import { Download, Folder, FolderOpen, MessageSquare, PanelLeft, PanelLeftOpen, PanelRight, RotateCcw } from "lucide-react";
import { ModelsDialog } from "./components/Models";
import { UpdateBanner } from "./components/Updates";
import { UsageDialog, UsageStrip } from "./components/Usage";
import { BrowserPane } from "./components/BrowserPane";
import { api, errText } from "./lib/api";
import type { AgentEvent, AppInfo, Chat, ImageModelInfo, ChatMeta, LiveRun, Message, Mode, ModelInfo, Project, SettingsView } from "./lib/types";
import { Sidebar, Wordmark } from "./components/Sidebar";
import { Splitter } from "./components/Splitter";
import { ActivityGroup, ApprovalCard, AssistantMessage, ToolCard, UserMessage } from "./components/Messages";
import { Composer, type Outgoing } from "./components/Composer";
import { ComposerBar, modeOf, type Permission } from "./components/ComposerBar";
import { Confirm, Modal, Rename, SettingsDialog } from "./components/Dialogs";

const emptyLive = (): LiveRun => ({ streaming: null, toolName: null, approvals: [], usage: null, notices: [], error: null, running: true });

type Dialog =
  | { kind: "settings" }
  | { kind: "usage" }
  | { kind: "models" }
  | { kind: "confirm"; title: string; text: string; action: string; danger?: boolean; onYes: () => void }
  | { kind: "rename"; chat: ChatMeta }
  | { kind: "image"; url: string }
  | null;

export default function App() {
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [imageModel, setImageModel] = useState<ImageModelInfo | null>(null);
  useEffect(() => {
    api.imageModel().then(setImageModel).catch(() => {});
  }, []);
  // Sidebar on wide windows: expanded unless the user collapsed it (remembered).
  const [sideCollapsed, setSideCollapsed] = useState(() => localStorage.getItem("bhai.sidebar") === "collapsed");
  // Panel widths (drag the edges), remembered on this computer.
  const savedW = (k: string, d: number) => {
    const n = Number(localStorage.getItem(k));
    return Number.isFinite(n) && n > 0 ? n : d;
  };
  const [sideW, setSideW] = useState(() => savedW("bhai.sideW", 270));
  const [browserW, setBrowserW] = useState(() => savedW("bhai.browserW", 560));
  const [resizing, setResizing] = useState(false);
  const [winW, setWinW] = useState(() => window.innerWidth);
  useEffect(() => {
    const on = () => setWinW(window.innerWidth);
    window.addEventListener("resize", on);
    return () => window.removeEventListener("resize", on);
  }, []);
  useEffect(() => localStorage.setItem("bhai.sideW", String(sideW)), [sideW]);
  useEffect(() => localStorage.setItem("bhai.browserW", String(browserW)), [browserW]);
  const toggleSide = () =>
    setSideCollapsed((c) => {
      localStorage.setItem("bhai.sidebar", c ? "expanded" : "collapsed");
      return !c;
    });
  const [settings, setSettings] = useState<SettingsView | null>(null);
  const [projects, setProjects] = useState<Project[]>([]);
  const [chats, setChats] = useState<ChatMeta[]>([]);
  const [chat, setChat] = useState<Chat | null>(null);
  const [live, setLive] = useState<Record<string, LiveRun>>({});
  const [models, setModels] = useState<ModelInfo[] | null>(null);
  const [serverErr, setServerErr] = useState<string | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const [dialog, setDialog] = useState<Dialog>(null);
  const [drawer, setDrawer] = useState(false);
  const [browserOpen, setBrowserOpen] = useState(false);
  const [narrow, setNarrow] = useState(window.innerWidth < 760);
  const [perm, setPerm] = useState({ edits: false, commands: false, bypass: false });
  /** Messages typed while a chat was answering, sent one by one when it finishes (per chat). */
  const [queued, setQueued] = useState<Record<string, Outgoing[]>>({});
  const [compacting, setCompacting] = useState(false);
  const currentId = useRef<string | null>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const stick = useRef(true);

  const showError = useCallback((m: string) => {
    setToast(m);
    window.setTimeout(() => setToast((t) => (t === m ? null : t)), 6000);
  }, []);

  const refreshChats = useCallback(() => {
    api.listChats().then(setChats).catch((e) => showError(errText(e)));
  }, [showError]);

  const refreshModels = useCallback(() => {
    api
      .listModels()
      .then((m) => {
        setModels(m);
        setServerErr(null);
      })
      .catch((e) => {
        setModels(null);
        setServerErr(errText(e));
      });
  }, []);

  // ---- boot
  useEffect(() => {
    api.appInfo().then(setInfo).catch((e) => showError(errText(e)));
    api.getSettings().then(setSettings).catch((e) => showError(errText(e)));
    api.listProjects().then(setProjects).catch((e) => showError(errText(e)));
    refreshChats();
    refreshModels();
    const t = window.setInterval(refreshModels, 30_000);
    const onResize = () => setNarrow(window.innerWidth < 760);
    window.addEventListener("resize", onResize);
    // Suppress the webview's own context menu except in text fields and selections.
    const onCtx = (e: MouseEvent) => {
      const el = e.target as HTMLElement;
      if (el.closest("input, textarea") || (window.getSelection()?.toString() ?? "") !== "") return;
      e.preventDefault();
    };
    window.addEventListener("contextmenu", onCtx, true);
    return () => {
      window.clearInterval(t);
      window.removeEventListener("resize", onResize);
      window.removeEventListener("contextmenu", onCtx, true);
    };
  }, [refreshChats, refreshModels, showError]);

  // ---- theme (page tokens + native widgets + the OS titlebar)
  useEffect(() => {
    if (!settings) return;
    const apply = () => {
      const dark = settings.theme === "dark" || (settings.theme === "system" && window.matchMedia("(prefers-color-scheme: dark)").matches);
      document.documentElement.dataset.theme = dark ? "dark" : "light";
    };
    apply();
    void getCurrentWindow()
      .setTheme(settings.theme === "system" ? null : settings.theme)
      .catch(() => {});
    const mq = window.matchMedia("(prefers-color-scheme: dark)");
    mq.addEventListener("change", apply);
    return () => mq.removeEventListener("change", apply);
  }, [settings]);

  // ---- live events
  const patchLive = useCallback((id: string, f: (r: LiveRun) => LiveRun) => {
    setLive((all) => ({ ...all, [id]: f(all[id] ?? emptyLive()) }));
  }, []);

  const handlerFor = useCallback(
    (chatId: string) => (e: AgentEvent) => {
      switch (e.type) {
        case "started":
          // The model is answering, so "Loading the model…" is over.
          patchLive(chatId, (r) => ({ ...r, notices: r.notices.filter((n) => n !== "Loading the model…"), streaming: { id: e.message_id, role: "assistant", content: "", reasoning: "", created: Date.now() }, toolName: null }));
          break;
        case "reasoning":
          patchLive(chatId, (r) => (r.streaming?.id === e.message_id ? { ...r, streaming: { ...r.streaming, reasoning: (r.streaming.reasoning ?? "") + e.text } } : r));
          break;
        case "content":
          patchLive(chatId, (r) => (r.streaming?.id === e.message_id ? { ...r, streaming: { ...r.streaming, content: r.streaming.content + e.text } } : r));
          break;
        case "tool_name":
          patchLive(chatId, (r) => ({ ...r, toolName: e.name }));
          break;
        case "message":
          patchLive(chatId, (r) => (r.streaming?.id === e.message.id ? { ...r, streaming: null, toolName: null } : r));
          if (currentId.current === chatId && e.message.note !== "failed") {
            setChat((c) => {
              if (!c || c.id !== chatId) return c;
              const i = c.messages.findIndex((m) => m.id === e.message.id);
              const messages = i >= 0 ? c.messages.map((m, k) => (k === i ? e.message : m)) : [...c.messages, e.message];
              return { ...c, messages, updated: Date.now() };
            });
          }
          break;
        case "approval":
          patchLive(chatId, (r) => ({ ...r, approvals: [...r.approvals.filter((a) => a.approval_id !== e.approval_id), { approval_id: e.approval_id, kind: e.kind, summary: e.summary, diff: e.diff, command: e.command }] }));
          break;
        case "approval_cleared":
          patchLive(chatId, (r) => ({ ...r, approvals: r.approvals.filter((a) => a.approval_id !== e.approval_id) }));
          break;
        case "usage":
          patchLive(chatId, (r) => ({ ...r, usage: { estimated: e.estimated, limit: e.limit, model: e.model, vision: e.vision } }));
          break;
        case "notice":
          // Auto-compact is routine: a quiet status line while it runs, not a warning box.
          if (e.text.includes("auto-compact")) patchLive(chatId, (r) => ({ ...r, progress: "Making room: summarising older messages…" }));
          else patchLive(chatId, (r) => ({ ...r, notices: [...r.notices, e.text] }));
          break;
        case "progress":
          patchLive(chatId, (r) => ({ ...r, progress: e.text }));
          break;
        case "compacted":
          // Show the summary divider right away (the chat on disk now has the summary).
          if (currentId.current === chatId) api.getChat(chatId).then((c) => currentId.current === chatId && setChat(c)).catch(() => {});
          // The summary divider in the chat already says it; nothing else to show.
          patchLive(chatId, (r) => ({ ...r, progress: r.progress?.startsWith("Making room") ? undefined : r.progress }));
          break;
        case "error":
          patchLive(chatId, (r) => ({ ...r, error: e.text }));
          break;
        case "done":
          patchLive(chatId, (r) => ({ ...r, running: false, streaming: null, approvals: [], toolName: null }));
          refreshChats();
          if (currentId.current === chatId) {
            api.getChat(chatId).then((c) => currentId.current === chatId && setChat(c)).catch(() => {});
            api.permissionState(chatId).then((p) => currentId.current === chatId && setPerm(p)).catch(() => {});
          }
          break;
      }
    },
    [patchLive, refreshChats],
  );

  // ---- navigation
  const openChat = useCallback(
    async (id: string) => {
      try {
        const c = await api.getChat(id);
        currentId.current = id;
        setChat(c);
        stick.current = true;
        setDrawer(false);
        api.permissionState(id).then((p) => currentId.current === id && setPerm(p)).catch(() => {});
      } catch (e) {
        showError(errText(e));
      }
    },
    [showError],
  );

  const newChat = useCallback(
    async (projectId: string | null) => {
      try {
        const c = await api.newChat(projectId, projectId ? undefined : "chat");
        currentId.current = c.id;
        setChat(c);
        setDrawer(false);
        setPerm({ edits: false, commands: false, bypass: false });
        refreshChats();
      } catch (e) {
        showError(errText(e));
      }
    },
    [refreshChats, showError],
  );

  useEffect(() => {
    const k = (e: KeyboardEvent) => {
      // ⌘. shows or hides the side panel (the browser), as in Claude.
      if ((e.metaKey || e.ctrlKey) && e.key === "." && !e.shiftKey && !e.altKey) {
        e.preventDefault();
        setBrowserOpen((o) => !o);
      }
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "n") {
        e.preventDefault();
        void newChat(chat?.project_id ?? null);
      }
      // Esc stops the answer (unless a dialog is open; it closes that instead).
      if (e.key === "Escape" && stopRef.current && !document.querySelector(".modal-backdrop")) {
        e.preventDefault();
        stopRef.current();
      }
    };
    window.addEventListener("keydown", k);
    // "New Chat" in the menu-bar menu.
    const unB = listen("browser-reveal", () => setBrowserOpen(true));
    const un = listen("tray-new-chat", () => void newChat(chat?.project_id ?? null));
    const unU = listen("open-updates", () => setDialog({ kind: "settings" }));
    return () => {
      void unU.then((f) => f());
      window.removeEventListener("keydown", k);
      void un.then((f) => f());
      void unB.then((f) => f());
    };
  }, [chat?.project_id, newChat]);

  async function addProject() {
    try {
      const p = await api.addProject();
      if (p) {
        setProjects(await api.listProjects());
        await newChat(p.id);
      }
    } catch (e) {
      showError(errText(e));
    }
  }

  // ---- sending
  const run = chat ? live[chat.id] : undefined;
  const running = !!run?.running;
  const stopRef = useRef<(() => void) | null>(null);
  stopRef.current = running && chat ? () => void api.stop(chat.id) : null;

  async function send(o: Outgoing): Promise<boolean> {
    if (!chat) return false;
    const id = chat.id;
    setLive((all) => ({ ...all, [id]: emptyLive() }));
    stick.current = true;
    try {
      const msg = await api.sendMessage(id, o.text, o.images, o.files, o.mentions, handlerFor(id));
      setChat((c) => (c && c.id === id ? { ...c, messages: [...c.messages, msg], title: c.messages.length ? c.title : msg.content.slice(0, 60) || c.title } : c));
      refreshChats();
      return true;
    } catch (e) {
      setLive((all) => ({ ...all, [id]: { ...emptyLive(), running: false } }));
      showError(errText(e));
      return false;
    }
  }

  // A queued message goes out as soon as its chat is free again (and the chat is open).
  useEffect(() => {
    if (!chat || running) return;
    const next = queued[chat.id]?.[0];
    if (!next) return;
    setQueued((q) => ({ ...q, [chat.id]: (q[chat.id] ?? []).slice(1) }));
    void send(next);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [chat?.id, running, queued]);

  async function regenerate() {
    if (!chat) return;
    const id = chat.id;
    setLive((all) => ({ ...all, [id]: emptyLive() }));
    try {
      const c = await api.regenerate(id, handlerFor(id));
      // The run may already have finished and reloaded a newer copy: never go back to this snapshot.
      setChat((prev) => (prev && prev.id === id && prev.updated > c.updated ? prev : c));
    } catch (e) {
      setLive((all) => ({ ...all, [id]: { ...emptyLive(), running: false } }));
      showError(errText(e));
    }
  }

  async function saveImage(url: string) {
    try {
      if (await api.saveImage(url)) setToast("Picture saved.");
    } catch (e) {
      showError(errText(e));
    }
  }

  async function setImage(on: boolean, size: string) {
    if (!chat) return;
    try {
      const c = await api.setChatImage(chat.id, on, size);
      setChat((old) => (old && old.id === c.id ? { ...old, image_mode: c.image_mode, image_size: c.image_size } : old));
    } catch (e) {
      showError(errText(e));
    }
  }

  async function setOptions(mode: Mode, effort: string | null) {
    if (!chat) return;
    try {
      const c = await api.setChatOptions(chat.id, mode, effort);
      setChat((old) => (old && old.id === c.id ? { ...old, mode: c.mode, effort: c.effort } : old));
      refreshChats();
    } catch (e) {
      showError(errText(e));
    }
  }

  async function compact() {
    if (!chat) return;
    setCompacting(true);
    try {
      setChat(await api.compactChat(chat.id));
    } catch (e) {
      showError(errText(e));
    } finally {
      setCompacting(false);
    }
  }

  async function setPermission(p: Permission) {
    if (!chat) return;
    try {
      const id = chat.id;
      const apply = async () => {
        // Read only / Plan / the rest change the model's tools: only between answers (the menu says so).
        const mode = modeOf(p);
        if (mode !== chat.mode) {
          if (running) return;
          await setOptions(mode, chat.effort);
        }
        const next = { edits: p === "accept" || p === "auto" || p === "bypass", commands: p === "auto" || p === "bypass", bypass: p === "bypass" };
        // Counts at once, also for a card that is waiting now.
        await api.setPermission(id, next.edits, next.commands, next.bypass);
        if (currentId.current === id) setPerm(next);
      };
      if (p === "bypass" && !perm.bypass) {
        setDialog({
          kind: "confirm",
          title: "Bypass permissions?",
          text: "In this chat BHAI will run every edit and every command without asking, even risky ones (deleting files, sudo, git push, database drops). Browser sites, clicks and typing still ask. Use it only in a project you can restore.",
          action: "Bypass",
          danger: true,
          onYes: () => void apply().catch((e) => showError(errText(e))),
        });
        return;
      }
      await apply();
    } catch (e) {
      showError(errText(e));
    }
  }

  async function switchModel(value: string) {
    if (!settings) return;
    try {
      const { has_api_key: _k, ...rest } = settings;
      const builtin = settings.engine !== "external";
      const saved = await api.saveSettings({ ...rest, api_key: null, ...(builtin ? { local_model: value } : { model: value }) });
      setSettings(saved);
      refreshModels();
    } catch (e) {
      showError(errText(e));
    }
  }

  // ---- derived
  const project = chat?.project_id ? projects.find((p) => p.id === chat.project_id) ?? null : null;
  const activeModel = useMemo(() => {
    if (!models?.length) return null;
    return models.find((m) => m.id === settings?.model) ?? models[0]!;
  }, [models, settings?.model]);
  const answered = useMemo(() => new Set((chat?.messages ?? []).filter((m) => m.role === "tool" && m.tool_call_id).map((m) => m.tool_call_id!)), [chat?.messages]);
  const usage = run?.usage;
  const ctxLimit = usage?.limit ?? (settings?.context_override || activeModel?.context_length || 0);
  const runningSet = useMemo(() => new Set(Object.entries(live).filter(([, r]) => r.running).map(([k]) => k)), [live]);
  const lastAssistantId = useMemo(() => [...(chat?.messages ?? [])].reverse().find((m) => m.role === "assistant")?.id, [chat?.messages]);
  /** Messages with each run of tool steps folded into one readable activity line (silent "calling tools" turns fold in too). */
  const items = useMemo(() => {
    type Item = { kind: "msg"; m: Message; i: number } | { kind: "group"; tools: Message[]; thoughts: string; i: number; key: string; end: boolean };
    const out: Item[] = [];
    const msgs = chat?.messages ?? [];
    let tools: Message[] = [];
    let thoughts = "";
    let silent: { m: Message; i: number }[] = [];
    let start = -1;
    const flush = (end: boolean) => {
      if (tools.length) out.push({ kind: "group", tools, thoughts, i: start, key: tools[0]!.id, end });
      else for (const x of silent) out.push({ kind: "msg", ...x });
      tools = [];
      thoughts = "";
      silent = [];
      start = -1;
    };
    msgs.forEach((m, i) => {
      const isSilent = m.role === "assistant" && !m.content.trim() && !m.images?.length && !m.note && !(running && m.id === lastAssistantId);
      if (m.role === "tool" || isSilent) {
        if (start < 0) start = i;
        if (m.role === "tool") tools.push(m);
        else {
          silent.push({ m, i });
          if (m.reasoning?.trim()) thoughts += (thoughts ? "\n\n" : "") + m.reasoning.trim();
        }
        return;
      }
      flush(false);
      out.push({ kind: "msg", m, i });
    });
    flush(true);
    return out;
  }, [chat?.messages, running, lastAssistantId]);

  // ---- autoscroll (only while the reader is at the bottom)
  useEffect(() => {
    const el = scroller.current;
    if (el && stick.current) el.scrollTop = el.scrollHeight;
  }, [chat?.messages, run?.streaming?.content, run?.streaming?.reasoning, run?.approvals.length, run?.notices.length]);

  const sidebar = (
    <Sidebar
      projects={projects}
      chats={chats}
      currentId={chat?.id ?? null}
      running={runningSet}
      serverOk={models === null && !serverErr ? null : !serverErr}
      onOpen={(id) => void openChat(id)}
      onNewChat={(pid) => void newChat(pid)}
      onAddProject={() => void addProject()}
      onRemoveProject={(p) =>
        setDialog({
          kind: "confirm",
          title: `Remove ${p.name}?`,
          text: "The project is removed from BHAI's list. Its files are not touched, and its chats stay under Chats.",
          action: "Remove",
          onYes: () =>
            void api
              .removeProject(p.id)
              .then(() => api.listProjects().then(setProjects))
              .catch((e) => showError(errText(e))),
        })
      }
      onDeleteChat={(c) =>
        setDialog({
          kind: "confirm",
          title: "Delete this chat?",
          text: `“${c.title}” will be deleted. This cannot be undone. Project files are not touched.`,
          action: "Delete",
          danger: true,
          onYes: () =>
            void api
              .deleteChat(c.id)
              .then(() => {
                if (currentId.current === c.id) {
                  currentId.current = null;
                  setChat(null);
                }
                refreshChats();
              })
              .catch((e) => showError(errText(e))),
        })
      }
      onRenameChat={(c) => setDialog({ kind: "rename", chat: c })}
      onSettings={() => setDialog({ kind: "settings" })}
      onUsage={() => setDialog({ kind: "usage" })}
      onCollapse={narrow ? undefined : () => toggleSide()}
    />
  );

  return (
    <div
      className={`app ${narrow ? "narrow" : ""}`}
      style={
        {
          // The chat keeps at least 380 px: the panels shrink to fit a smaller window.
          "--side-w": `${Math.min(sideW, Math.max(200, winW - 380 - (browserOpen ? 320 : 0)))}px`,
          "--browser-w": `${Math.min(browserW, Math.max(320, winW - 380 - (sideCollapsed ? 0 : Math.min(sideW, 480))))}px`,
        } as React.CSSProperties
      }
    >
      {!narrow && !sideCollapsed && (
        <div className="side-wrap">
          {sidebar}
          <Splitter side="left" label="Resize sidebar" width={sideW} min={200} max={Math.min(480, winW - 380 - (browserOpen ? 320 : 0))} reset={270} onChange={setSideW} onDrag={setResizing} />
        </div>
      )}
      {narrow && drawer && (
        <div className="drawer-backdrop" onMouseDown={(e) => e.target === e.currentTarget && setDrawer(false)}>
          <div className="drawer">{sidebar}</div>
        </div>
      )}
      <main className="main">
        <UpdateBanner onOpen={() => setDialog({ kind: "settings" })} />
        <header className="topbar">
          {narrow ? (
            <button className="icon-btn" aria-label="Open projects and chats" onClick={() => setDrawer(true)}>
              <PanelLeft size={18} />
            </button>
          ) : (
            sideCollapsed && (
              <button className="icon-btn" aria-label="Show sidebar" title="Show sidebar" aria-expanded={false} onClick={() => toggleSide()}>
                <PanelLeftOpen size={18} />
              </button>
            )
          )}
          {chat ? (
            <>
              <div className="title-block">
                <button className="chat-title-btn" title="Rename" onClick={() => setDialog({ kind: "rename", chat: { id: chat.id, project_id: chat.project_id, title: chat.title, mode: chat.mode, updated: chat.updated } })}>
                  {chat.title}
                </button>
                <span className="muted small with-ico">
                  {project ? (
                    <>
                      <Folder size={13} /> {project.name}
                    </>
                  ) : chat.project_id ? (
                    "project removed"
                  ) : (
                    "no project · plain chat"
                  )}
                </span>
              </div>
            </>
          ) : (
            <div className="title-block">
              <Wordmark />
            </div>
          )}
          {!browserOpen && (
          <button
            className="icon-btn topbar-end"
            aria-label={browserOpen ? "Hide side panel" : "Show side panel"}
            aria-pressed={browserOpen}
            title={browserOpen ? "Hide side panel (⌘.)" : "Show side panel: browser (⌘.)"}
            onClick={() => setBrowserOpen(!browserOpen)}
          >
            <PanelRight size={18} />
          </button>
          )}
        </header>

        {serverErr && (
          <div className="banner">
            <span>{serverErr}</span>
            <button className="btn sm" onClick={refreshModels}>
              Retry
            </button>
            <button className="btn sm" onClick={() => setDialog({ kind: "settings" })}>
              Settings
            </button>
          </div>
        )}

        {!chat ? (
          <div className="welcome">
            <h1>
              <Wordmark />
            </h1>
            <p className="muted">Chat and code with your local model{activeModel ? ` · ${activeModel.id}` : ""}.</p>
            <UsageStrip onOpen={() => setDialog({ kind: "usage" })} />
            <div className="welcome-actions">
              <button className="btn primary lg" onClick={() => void addProject()}>
                <FolderOpen size={18} /> Open a project folder
              </button>
              <button className="btn lg" onClick={() => void newChat(null)}>
                <MessageSquare size={18} /> Start a plain chat
              </button>
            </div>
            {activeModel && (activeModel.context_length ?? 0) > 0 && (activeModel.context_length ?? 0) < 16384 && (
              <p className="warn small welcome-tip">
                Your model runs with a {Math.round((activeModel.context_length ?? 0) / 1024)}K context. Project work needs more room: use 32K or more.
              </p>
            )}
          </div>
        ) : (
          <>
            <div
              className="thread"
              ref={scroller}
              onScroll={(e) => {
                const el = e.currentTarget;
                stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 80;
              }}
            >
              <div className="thread-inner">
                {chat.messages.length === 0 && !running && (
                  <div className="empty-chat muted">
                    {project
                      ? chat.mode === "plan"
                        ? "Plan mode: BHAI looks around this project and writes a plan first; you start the work."
                        : chat.mode === "work"
                          ? `Work mode: BHAI can read, edit and run commands in this project. ${
                              perm.bypass
                                ? "Bypass permissions: nothing asks first."
                                : perm.commands
                                  ? "Auto: edits and everyday commands run; risky ones ask you first."
                                  : perm.edits
                                    ? "Edits run; every command asks you first."
                                    : "Every edit and command asks you first."
                            }`
                          : "Read only: BHAI can read this project but not change it."
                      : "Plain chat. Attach screenshots or files with the paperclip, paste, or drag them in."}
                  </div>
                )}
                {items.map((it) => {
                  if (it.kind === "group") {
                    return (
                      <div key={it.key}>
                        {chat.summary && chat.summary.upto === it.i && it.i > 0 && (
                          <div className="divider" title={chat.summary.text}>
                            Earlier messages summarised to save context
                          </div>
                        )}
                        <ActivityGroup tools={it.tools} thoughts={it.thoughts} live={running && it.end && !run?.streaming} />
                      </div>
                    );
                  }
                  const { m, i } = it;
                  return (
                  <div key={m.id}>
                    {chat.summary && chat.summary.upto === i && i > 0 && (
                      <div className="divider" title={chat.summary.text}>
                        Earlier messages summarised to save context
                      </div>
                    )}
                    {m.role === "user" ? (
                      <UserMessage m={m} onImage={(url) => setDialog({ kind: "image", url })} />
                    ) : m.role === "assistant" ? (
                      <AssistantMessage m={m} live={false} answeredCalls={answered} showPending={running && m.id === lastAssistantId && !run?.approvals.length} onImage={(url) => setDialog({ kind: "image", url })} onSaveImage={(url) => void saveImage(url)} />
                    ) : (
                      <ToolCard m={m} />
                    )}
                  </div>
                  );
                })}
                {chat.summary && chat.summary.upto >= chat.messages.length && <div className="divider">Conversation summarised — new messages build on the summary</div>}
                {run?.streaming && <AssistantMessage m={run.streaming as Message} live answeredCalls={answered} showPending={false} />}
                {run?.toolName && (
                  <div className="activity-head live-step">
                    <span className="spinner" aria-hidden />
                    {({ read_file: "Reading a file", list_files: "Looking at the folders", search: "Searching", edit_file: "Editing a file", write_file: "Writing a file", run_command: "Preparing a command", make_image: "Preparing the picture" } as Record<string, string>)[run.toolName] ?? (run.toolName.startsWith("browser_") ? "Using the browser" : "Working")}…
                  </div>
                )}
                {run?.approvals.map((a) => (
                  <ApprovalCard
                    key={a.approval_id}
                    a={a}
                    onAnswer={(d, reason) => {
                      void api
                        .answerApproval(chat.id, a.approval_id, d, reason)
                        .then(() => d === "allow_all" && setPerm((x) => ({ ...x, edits: true })))
                        .catch((e) => showError(errText(e)));
                    }}
                  />
                ))}
                {run?.running && run.progress && (
                  <div className="notice progress-line">
                    <span className="spinner-dot" /> {run.progress}
                  </div>
                )}
                {run?.notices.map((n, i) => (
                  <div key={i} className="notice notice-row">
                    <span className="grow">{n}</span>
                    {n.startsWith("Paused after") && !running && (
                      <button className="btn sm primary" onClick={() => void send({ text: "continue", images: [], files: [], mentions: [] })}>
                        Continue
                      </button>
                    )}
                  </div>
                ))}
                {chat.mode === "plan" && !running && chat.messages.length > 0 && chat.messages[chat.messages.length - 1]!.role === "assistant" && (
                  <div className="plan-go">
                    <span className="small muted grow">Happy with the plan?</span>
                    <button
                      className="btn sm primary"
                      onClick={() =>
                        void (async () => {
                          await setPermission("accept");
                          await send({ text: "The plan is approved. Build it now.", images: [], files: [], mentions: [] });
                        })()
                      }
                    >
                      Start building
                    </button>
                  </div>
                )}
                {run?.error && (
                  <div className="error-card">
                    <strong>Something went wrong.</strong> {run.error}
                    <div>
                      <button className="btn sm" onClick={() => void regenerate()}>
                        Try again
                      </button>
                    </div>
                  </div>
                )}
                {!running && !run?.error && chat.messages.length > 0 && chat.messages[chat.messages.length - 1]!.role !== "user" && (
                  <div className="after-actions">
                    <button className="link-btn" onClick={() => void regenerate()}>
                      <RotateCcw size={13} /> Regenerate
                    </button>
                  </div>
                )}
                {running && chat.messages[chat.messages.length - 1]?.role === "user" && !run?.streaming && <div className="typing pad-l"><span /><span /><span /></div>}
              </div>
            </div>
            <div className="composer-wrap">
              <Composer
                projectId={project?.id ?? null}
                running={running}
                canCapture={!!info?.can_capture}
                visionOff={activeModel?.vision === false}
                onSend={send}
                onQueue={(o) => setQueued((q) => ({ ...q, [chat.id]: [...(q[chat.id] ?? []), o] }))}
                queued={queued[chat.id] ?? []}
                onUnqueue={(i) => setQueued((q) => ({ ...q, [chat.id]: (q[chat.id] ?? []).filter((_, j) => j !== i) }))}
                onStop={() => void api.stop(chat.id)}
                onError={showError}
                onAddFolder={() => void addProject()}
                focusKey={chat.id}
                imageMode={!!chat.image_mode && !!imageModel}
              />
              <ComposerBar
                running={running}
                builtin={settings?.engine !== "external"}
                modelId={activeModel?.id ?? settings?.model ?? ""}
                localModel={settings?.local_model ?? ""}
                serverModels={models ?? []}
                onModel={(v) => void switchModel(v)}
                efforts={activeModel?.efforts ?? []}
                defaultEffort={activeModel?.default_effort ?? null}
                effort={chat.effort}
                onEffort={(e) => {
                  const id = chat.id;
                  // Counts from the next model call, also while answering.
                  api
                    .setChatEffort(id, e)
                    .then((eff) => setChat((old) => (old && old.id === id ? { ...old, effort: eff } : old)))
                    .catch((err) => showError(errText(err)));
                }}
                permission={project ? (chat.mode === "chat" ? "read" : chat.mode === "plan" ? "plan" : perm.bypass ? "bypass" : perm.commands ? "auto" : perm.edits ? "accept" : "ask") : null}
                onPermission={(p) => void setPermission(p)}
                used={usage?.estimated ?? null}
                limit={ctxLimit}
                canCompact={chat.messages.length > 1}
                compacting={compacting}
                onCompact={() => void compact()}
                onModelSettings={() => setDialog({ kind: "settings" })}
                onManageModels={() => setDialog({ kind: "models" })}
                imageModel={imageModel}
                imageMode={!!chat.image_mode && !!imageModel}
                imageSize={chat.image_size ?? ""}
                onImage={(on, size) => void setImage(on, size)}
              />
            </div>
          </>
        )}
      </main>
      {browserOpen && !narrow && (
        <Splitter side="right" label="Resize browser" width={browserW} min={320} max={Math.max(320, winW - 380 - (sideCollapsed ? 0 : Math.min(sideW, 480)))} reset={560} onChange={setBrowserW} onDrag={setResizing} />
      )}
      {browserOpen && <BrowserPane suspended={!!dialog || drawer || resizing} onHide={() => setBrowserOpen(false)} onError={showError} onConfirm={(title, text, action, onYes) => setDialog({ kind: "confirm", title, text, action, danger: true, onYes })} />}

      {toast && (
        <div className="toast" role="alert" onClick={() => setToast(null)}>
          {toast}
        </div>
      )}

      {dialog?.kind === "settings" && settings && (
        <SettingsDialog
          initial={settings}
          dataDir={info?.data_dir ?? ""}
          version={info?.version ?? ""}
          onSaved={(s) => {
            setSettings(s);
            refreshModels();
          }}
          onClose={() => setDialog(null)}
          onModels={() => setDialog({ kind: "models" })}
        />
      )}
      {dialog?.kind === "usage" && <UsageDialog onClose={() => setDialog(null)} />}
      {dialog?.kind === "models" && (
        <ModelsDialog
          activePath={settings?.local_model ?? ""}
          onUse={(path) => void switchModel(path)}
          onChanged={() => {
            void api.getSettings().then(setSettings);
            refreshModels();
          }}
          onClose={() => setDialog(null)}
        />
      )}
      {dialog?.kind === "confirm" && <Confirm {...dialog} onClose={() => setDialog(null)} />}
      {dialog?.kind === "rename" && (
        <Rename
          initial={dialog.chat.title}
          onClose={() => setDialog(null)}
          onSave={(t) => {
            const meta = dialog.chat;
            void api
              .renameChat(meta.id, t)
              .then((c) => {
                if (currentId.current === c.id) setChat((old) => (old ? { ...old, title: c.title } : old));
                refreshChats();
              })
              .catch((e) => showError(errText(e)));
          }}
        />
      )}
      {dialog?.kind === "image" && (
        <Modal title="Image" wide onClose={() => setDialog(null)}>
          <img className="lightbox" src={dialog.url} alt="" />
          <div className="modal-actions">
            <button className="btn primary" onClick={() => void saveImage(dialog.url)}>
              <Download size={16} /> Save…
            </button>
          </div>
        </Modal>
      )}
    </div>
  );
}
