<p align="center"><img src="docs/brand/phdeskai-appicon.svg" alt="PhDeskAI" width="128"></p>

<h1 align="center">PhDeskAI</h1>

<p align="center">
  A free, open-source <b>local AI chat and coding agent</b> for <b>macOS, Windows and Linux</b>.<br>
  The model runs on your own computer — chat with it, or let it read, edit and test a project folder,<br>
  with every step shown and approved. No account, no cloud, no telemetry.
</p>

<p align="center">
  <a href="https://github.com/jahidmunshi99/PhDeskAI/releases/latest"><img src="https://img.shields.io/github/v/release/jahidmunshi99/PhDeskAI?label=latest&color=5E1F80" alt="Latest release"></a>
  <a href="https://github.com/jahidmunshi99/PhDeskAI/releases"><img src="https://img.shields.io/github/downloads/jahidmunshi99/PhDeskAI/total?color=5E1F80" alt="Downloads"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-5E1F80" alt="License: MIT"></a>
</p>

<p align="center">
  <a href="https://github.com/jahidmunshi99/PhDeskAI/releases/latest/download/PhDeskAI-Windows-x64.exe"><img src="docs/brand/download-windows.svg" alt="Download for Windows" height="56"></a>
  &nbsp;
  <a href="https://github.com/jahidmunshi99/PhDeskAI/releases/latest/download/PhDeskAI-macOS-Apple-Silicon.dmg"><img src="docs/brand/download-macos.svg" alt="Download for macOS, Apple silicon" height="56"></a>
  &nbsp;
  <a href="https://github.com/jahidmunshi99/PhDeskAI/releases/latest/download/PhDeskAI-Linux-x86_64.AppImage"><img src="docs/brand/download-linux.svg" alt="Download for Linux" height="56"></a>
</p>

<p align="center"><sub>Free · No account · No telemetry &nbsp;|&nbsp; <a href="#-first-launch">Install help</a> · <a href="https://github.com/jahidmunshi99/PhDeskAI/releases">All versions</a> · <a href="docs/INSTALL.md">বাংলায় ইনস্টল গাইড</a></sub></p>

<p align="center"><i>Maintained by <a href="https://github.com/jahidmunshi99">jahidmunshi99</a></i></p>

<p align="center">
  <img src="docs/screenshot-main.png" alt="PhDeskAI: chats on the left, the AI asking to approve a code change in the middle, the project's files on the right" width="900">
</p>

---

## 📦 Downloads

| Your computer | Download | Size |
|---|---|---|
| 🪟 **Windows** 10/11, x64 (runs on Arm too) | [**PhDeskAI-Windows-x64.exe**](https://github.com/jahidmunshi99/PhDeskAI/releases/latest/download/PhDeskAI-Windows-x64.exe) | about 57 MB |
| 🍎 **macOS** 13.3+, Apple silicon (M1/M2/M3/M4) | [**PhDeskAI-macOS-Apple-Silicon.dmg**](https://github.com/jahidmunshi99/PhDeskAI/releases/latest/download/PhDeskAI-macOS-Apple-Silicon.dmg) | about 60 MB |
| 🐧 **Linux** x86_64 (Ubuntu 22.04+, Debian 12+ or similar) | [**PhDeskAI-Linux-x86_64.AppImage**](https://github.com/jahidmunshi99/PhDeskAI/releases/latest/download/PhDeskAI-Linux-x86_64.AppImage) | about 186 MB |

These links always download the newest version. The macOS `.pkg`, the Linux `.deb`, checksums and release notes are on the
[**latest release**](https://github.com/jahidmunshi99/PhDeskAI/releases/latest) page. Intel Macs are not supported.

The GPU is used where there is one: Metal on a Mac, Vulkan on Windows and Linux (no Vulkan driver = the CPU,
slower but it works). A local model needs memory: pick one clearly smaller than your RAM (a 35B "A3B" model
at 3-bit runs well on 24 GB; a 1–4B model runs on almost anything).

Every installer with a version in its name has a `.sig` next to it: PhDeskAI's updater installs only files signed with the PhDeskAI release key.

## 🚀 First launch

The apps are not signed with Apple or Microsoft certificates, so each system warns once.

**macOS**
1. Open the **`.dmg`** and drag PhDeskAI to **Applications**, then open it (or double-click the **`.pkg`**). macOS says it can't check it — click **Done**.
2. Open **System Settings › Privacy & Security**, scroll down and click **Open Anyway**.
3. PhDeskAI opens. With the `.pkg`, the installer opens instead; follow it and PhDeskAI starts when it finishes.

**Windows**
1. Your browser may say the file "isn't commonly downloaded" — choose **Keep** (Edge: **⋯ › Keep › Keep anyway**).
2. Run **`PhDeskAI-Windows-x64.exe`**. SmartScreen shows "Windows protected your PC" — click **More info › Run anyway**.
3. PhDeskAI installs for your user (no admin prompt) and appears in the Start menu.

**Linux**
- `.deb`: `sudo apt install ./phdeskai_x.x.x_amd64.deb`. PhDeskAI appears in your app menu.
- `.AppImage`: `chmod +x PhDeskAI-Linux-x86_64.AppImage` and run it. Ubuntu 24.04+ needs `sudo apt install libfuse2t64` first.

You only do this once; updates install from inside PhDeskAI. Voice input asks for the microphone the first time.

## ✨ Features

**Chat and code**
- **Projects are folders.** PhDeskAI sees a compact file tree plus your `AGENTS.md` / `CLAUDE.md`, and can list,
  read and search files — also PDF, Word, Excel, PowerPoint and ZIP files, and text in pictures (Bangla too).
- **Permission modes per chat** — Read only, Plan, Ask first, Accept edits, Auto, Bypass — changeable while
  it works. Every edit shows a diff; every command shows the full command line.
- Readable activity ("Read 3 files, ran 2 commands ›"), a queue for messages sent while it answers,
  stop / regenerate / edit / fork, thinking shown collapsed, a context meter and **auto-compact**.
- Attach screenshots, pictures and files; **@-mention** project files; **voice input** (whisper, on-device,
  English and Bangla); make Word, Excel, PDF or plain files to share.
- **Side panels**: Changes (every file the AI changed, with diffs), Files, your own **Terminal** in the project
  folder, a **Side chat**, **Background tasks**, and **dev servers** per project (start, stop, open in the browser).
- **Memory and skills.** PhDeskAI remembers how you work — global and per project — and shows "Saved to memory"
  with Undo. Skills are reusable instructions in the same SKILL.md format as Claude Code and Codex: import
  yours (or your Claude Code plugins), or export them.
- **Slash commands**: type `/` for the list (`/model`, `/think`, `/perm`, `/compact`, `/remember`, `/image` …).

**Models**
- **llama.cpp** inside the app — no other AI app needed. Download models from Hugging Face inside PhDeskAI
  (resumable, SHA-256 checked) or add a `.gguf` you already have.
- **Auto-tune** per model on your computer, a prompt cache in RAM and on disk so switching chats doesn't
  re-read the history. **Idle = released**: the model unloads after a few idle minutes and on quit.
- **API connections**: OpenAI, Claude API, Gemini, Grok, OpenRouter, DeepSeek, Mistral, Groq, LM Studio,
  Ollama or any OpenAI-compatible server — picked per chat, with a usage tab for each.
- **Claude Code, Codex and Gemini CLI** as the chat model, or ask them for a review with `/claude`,
  `/codex`, `/gemini` — they appear once installed and signed in, and follow the chat's permission mode.
- **Pictures**: `/image a red fox in snow` — on your computer (Z-Image-Turbo) or through an API connection.

**Tools**
- **Browser**: a panel inside PhDeskAI with tabs, that the AI can use (page sizes, light/dark, screenshots) — or
  **PhDeskAI for Chrome**, one tab of your own Chrome. Page text is always treated as untrusted.
- **Internet**: web search and page reading; each new site asks once per chat (or "Allow always").
- **App control**: the AI can look at and use other apps (macOS Accessibility, Windows UI Automation, Linux
  AT-SPI) — every click and every typing step asks, even in Bypass.
- **Mail** (IMAP: Gmail with an app password, your own domain …): list, search, read and write **drafts**.
  PhDeskAI never sends, deletes or moves mail, and reading never marks anything as read.
- **Connectors (MCP)**: online servers (sign-in in your browser) and local ones; anything that sends, posts,
  pays or deletes asks every time.
- **Your servers over SSH**: ask "check disk space on s1". Every command asks first; anything that changes,
  deletes or restarts something asks every time.

**Everywhere**
- Tray / menu-bar app: closing the window keeps PhDeskAI running; quitting stops the model.
- Usage page (tokens per day, week, month, year), **Backup & restore** to one password-locked file,
  light and dark, works on small windows too.
- **Updates itself** from GitHub Releases, signature-checked — nothing installs without your click.

## 📖 Using PhDeskAI

- **Chat or Code.** *New › Chat* is a plain chat. *New › Open folder* makes a project: the AI can read it, and —
  depending on the permission mode — edit files and run commands in it.
- **Permission modes** (menu under the message box): **Read only** reads; **Plan** reads and writes a plan,
  then *Start building*; **Ask first** asks before every edit and command; **Accept edits** edits freely,
  commands ask; **Auto** runs safe commands too, risky ones (delete, push, sudo, sending data …) ask — and once
  the chat has read outside text (web pages, mail, connectors) every command asks; **Bypass** asks only for the
  always-ask list (browser and app clicks, server changes, sending things).
- **Models**: *Settings › Models* to download or add one; the picker above the message box switches per chat.
  *Settings › API connections* for API keys. Keys stay in PhDeskAI's private files on your computer.
- **Handoff**: with several AIs working on one project, `/handoff` writes a short note of what was done and what
  is next; every AI reads it at the start.
- **Other AIs**: `/claude <task>`, `/codex <task>`, `/gemini <task>` run that CLI in the project, read-only unless
  you allow edits for that run. It uses that AI's own subscription.
- **Pictures**: `/image <description>`; put text you want on the picture in quotes — PhDeskAI writes it with a real
  font (Bangla works), and you can move and restyle it.
- **Skills**: `/name` runs a skill; *Settings › Memory & skills* to import, tick on/off, edit or export.
- **Backup & restore**: *Settings › Backup & restore* — everything except downloaded models, locked with your
  password. Restore applies at the next start.
- **Servers, Mail, Connectors**: each has its own page in Settings. Nothing is sent anywhere until you add it.

## 🧩 PhDeskAI for Chrome

1. In PhDeskAI: **Settings › AI browser › Your Chrome › Set up Chrome…** (registers PhDeskAI with Chrome, Brave,
   Edge and Chromium).
2. In Chrome: `chrome://extensions` → turn on **Developer mode** → **Load unpacked** → pick the folder PhDeskAI
   shows (on a Mac, press **⇧⌘G** in the picker and paste it).
3. Settings shows **Connected**. Chrome shows its "is debugging this browser" bar while PhDeskAI works; **Cancel**
   stops PhDeskAI until you click the extension icon.

## 🛠 How it works

- `crates/phdeskai-core` — all logic in Rust: store, path confinement, tools, shell rules, model streaming, the
  agent loop, approvals, engines, downloads, browser, mail and connector rules.
- `crates/phdeskai-bridge` — `phdeskai-chrome-bridge`, Chrome's native-messaging host (Chrome ⇄ PhDeskAI's private socket).
- `app/src-tauri` — the Tauri 2 shell: windows, tray, the built-in browser, the Chrome link.
- `app/src` — the React view. `extension/` — PhDeskAI for Chrome (Manifest V3). `tools/` — small helpers
  (picture text, PDF writer, app control on Windows/Linux).

Releases are built by GitHub Actions (`.github/workflows/release.yml`) for macOS, Windows and Linux when a
`vX.Y.Z` tag is pushed — see [`docs/RELEASING.md`](docs/RELEASING.md). Local Mac build: `scripts/build-engine.sh`
then `scripts/release-macos.sh`. Tests: `cargo test -p phdeskai-core`.

Project documentation (Bangla): [`docs/README.md`](docs/README.md) — architecture, code review, tech stack
and the release guide.

## 🙏 Third-party

llama.cpp, whisper.cpp, stable-diffusion.cpp (MIT) and Tesseract (Apache-2.0) are built unchanged from
pinned sources; their licences ship inside the app. Models are not bundled and keep their own licences.

## 📄 License
MIT — see [`LICENSE`](LICENSE); code PhDeskAI builds on: [`THIRD_PARTY_LICENSES`](THIRD_PARTY_LICENSES). Not affiliated with any AI company — see [`DISCLAIMER.md`](DISCLAIMER.md).
Security: [`SECURITY.md`](SECURITY.md).

## ⭐ Support

PhDeskAI is free and open-source. If it helps you, star the repository and report problems in
[Issues](https://github.com/jahidmunshi99/PhDeskAI/issues). ধন্যবাদ! / Thank you!

<p align="center">PhDeskAI · Made in Bangladesh 🇧🇩</p>
