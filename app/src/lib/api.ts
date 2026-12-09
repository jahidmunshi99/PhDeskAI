import { Channel, invoke } from "@tauri-apps/api/core";
import type { AgentEvent, AppInfo, Chat, ChatMeta, Mode, EngineStatus, LocalModel, ModelInfo, Tune, Project, SettingsUpdate, SettingsView, Message, BrowserState, UsageSummary, ImageModelInfo, HubModel, HubRepo, UpdateView } from "./types";

// A dead bridge must be loud: in Tauri 2 a missing capability makes calls silently do nothing.
if (!(window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__) {
  console.error("BHAI: Tauri bridge missing — this page only works inside the app.");
}

export const api = {
  appInfo: () => invoke<AppInfo>("app_info"),
  getSettings: () => invoke<SettingsView>("get_settings"),
  saveSettings: (update: SettingsUpdate) => invoke<SettingsView>("save_settings", { update }),
  listModels: () => invoke<ModelInfo[]>("list_models"),
  engineStatus: () => invoke<EngineStatus>("engine_status"),
  unloadModel: () => invoke<boolean>("unload_model"),
  listLocalModels: () => invoke<LocalModel[]>("list_local_models"),
  tuneStatus: () => invoke<{ running: boolean; tune: Tune | null }>("tune_status"),
  tuneModel: () => invoke<Tune>("tune_model"),
  pickModelFile: () => invoke<LocalModel | null>("pick_model_file"),
  hubSearch: (query: string) => invoke<HubModel[]>("hub_search", { query }),
  hubFiles: (id: string) => invoke<HubRepo>("hub_files", { id }),
  hubDownload: (id: string, choice: string, projector: string | null) => invoke<LocalModel>("hub_download", { id, choice, projector }),
  updateInfo: () => invoke<UpdateView>("update_info"),
  updateCheck: () => invoke<void>("update_check"),
  updateSetAuto: (enabled: boolean) => invoke<void>("update_set_auto", { enabled }),
  updateInstall: () => invoke<void>("update_install"),
  updateOpenPage: () => invoke<void>("update_open_page"),
  cancelModelDownload: () => invoke<void>("cancel_model_download"),
  deleteModel: (path: string) => invoke<void>("delete_model", { path }),
  voiceStatus: () => invoke<{ ready: boolean; downloading: boolean; size: number }>("voice_status"),
  downloadVoiceModel: () => invoke<void>("download_voice_model"),
  cancelVoiceDownload: () => invoke<void>("cancel_voice_download"),
  transcribe: (wav: Uint8Array) => invoke<string>("transcribe", wav),
  listProjects: () => invoke<Project[]>("list_projects"),
  addProject: () => invoke<Project | null>("add_project"),
  removeProject: (id: string) => invoke<void>("remove_project", { id }),
  listChats: () => invoke<ChatMeta[]>("list_chats"),
  getChat: (id: string) => invoke<Chat>("get_chat", { id }),
  newChat: (projectId: string | null, mode?: Mode) => invoke<Chat>("new_chat", { projectId, mode: mode ?? null }),
  chromeState: () => invoke<import("./types").ChromeState>("chrome_state"),
  chromeSetup: () => invoke<{ browsers: string[]; extension_dir: string; extension_id: string }>("chrome_setup"),
  setChatEffort: (id: string, effort: string | null) => invoke<string | null>("set_chat_effort", { id, effort }),
  setChatOptions: (id: string, mode: Mode, effort: string | null) => invoke<Chat>("set_chat_options", { id, mode, effort }),
  renameChat: (id: string, title: string) => invoke<Chat>("rename_chat", { id, title }),
  deleteChat: (id: string) => invoke<void>("delete_chat", { id }),
  sendMessage: (
    chatId: string,
    text: string,
    images: string[],
    attachments: { name: string; text: string }[],
    mentions: string[],
    onEvent: (e: AgentEvent) => void,
  ) => {
    const ch = new Channel<AgentEvent>();
    ch.onmessage = onEvent;
    return invoke<Message>("send_message", { chatId, text, images, attachments, mentions, onEvent: ch });
  },
  regenerate: (chatId: string, onEvent: (e: AgentEvent) => void) => {
    const ch = new Channel<AgentEvent>();
    ch.onmessage = onEvent;
    return invoke<Chat>("regenerate", { chatId, onEvent: ch });
  },
  stop: (chatId: string) => invoke<void>("stop", { chatId }),
  runningChats: () => invoke<string[]>("running_chats"),
  browserLayout: (rect: { x: number; y: number; w: number; h: number; vh: number } | null) => invoke<void>("browser_layout", { rect }),
  browserGo: (url: string) => invoke<void>("browser_go", { url }),
  browserNav: (action: "back" | "forward" | "reload") => invoke<void>("browser_nav", { action }),
  browserClose: () => invoke<void>("browser_close"),
  saveImage: (url: string) => invoke<boolean>("save_image", { url }),
  imageModel: () => invoke<ImageModelInfo | null>("image_model"),
  setChatImage: (id: string, on: boolean, size: string) => invoke<Chat>("set_chat_image", { id, on, size }),
  usageSummary: () => invoke<UsageSummary>("usage_summary"),
  browserSaveScreenshot: () => invoke<boolean>("browser_save_screenshot"),
  browserOpenExternal: () => invoke<void>("browser_open_external"),
  browserCloseOthers: () => invoke<void>("browser_close_others"),
  browserClearData: () => invoke<void>("browser_clear_data"),
  browserNewTab: () => invoke<void>("browser_new_tab"),
  browserSelectTab: (id: number) => invoke<void>("browser_select_tab", { id }),
  browserCloseTab: (id: number) => invoke<void>("browser_close_tab", { id }),
  browserState: () => invoke<BrowserState>("browser_state"),
  answerApproval: (chatId: string, approvalId: string, decision: "allow" | "allow_all" | "allow_site" | "deny", reason?: string) =>
    invoke<void>("answer_approval", { chatId, approvalId, decision, reason: reason ?? null }),
  permissionState: (chatId: string) => invoke<{ edits: boolean; commands: boolean; bypass: boolean }>("permission_state", { chatId }),
  setPermission: (chatId: string, edits: boolean, commands: boolean, bypass: boolean) => invoke<void>("set_permission", { chatId, edits, commands, bypass }),
  compactChat: (chatId: string) => invoke<Chat>("compact_chat", { chatId }),
  findFiles: (projectId: string, query: string) => invoke<string[]>("find_files", { projectId, query }),
  captureScreenshot: () => invoke<string | null>("capture_screenshot"),
  openUrl: (url: string) => invoke<void>("open_url", { url }),
};

export function errText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  try {
    return JSON.stringify(e);
  } catch {
    return String(e);
  }
}
