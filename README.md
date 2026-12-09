<h1 align="center">BHAI</h1>

<p align="center">
  A free, open-source <b>local AI chat and coding agent</b> for <b>macOS</b>.<br>
  The model runs on your own Mac — chat with it, or let it read, edit and test a project folder,<br>
  with every step shown and approved. No account, no cloud, no telemetry.
</p>

<p align="center"><i>Built and maintained by <a href="https://www.biswashost.com">BiswasHost</a> 🇧🇩</i></p>

<p align="center">
  <img src="docs/screenshot-main.png" alt="BHAI: chats on the left, the AI asking to approve a code change in the middle, the project's files on the right" width="900">
</p>

---

## 📦 Platforms

| OS | Download | Notes |
|----|----------|-------|
| 🍎 **macOS** 13.3+, Apple silicon | `.pkg` / `.dmg` | Signed with a BiswasHost certificate, not notarised — see [first launch](#-first-launch-on-macos) |
| 🪟 Windows / 🐧 Linux | — | Planned |

Everything is on the [**latest release**](https://github.com/wpexpertinbd/BHAI/releases/latest).

A local model needs memory: pick one clearly smaller than your Mac's RAM (a 35B "A3B" model at 3-bit runs
well on 24 GB).

## ✨ Features

**Chat and code**
- **Projects are folders.** BHAI sees a compact file tree plus your `AGENTS.md` / `CLAUDE.md`, and can list,
  read and search files.
- **Permission modes per chat** — Read only, Plan, Ask first, Accept edits, Auto, Bypass — changeable while
  it works. Every edit shows a diff; every command shows the full command line.
- Readable activity ("Read 3 files, ran 2 commands ›"), a queue for messages sent while it answers,
  stop / regenerate, thinking shown collapsed, a thinking-level picker, a context meter and **auto-compact**.
- Attach screenshots, pictures and files; **@-mention** project files; **voice input** (whisper, on-device).
- **Side panels** like a code editor: Changes (every file the AI changed, with diffs), Files, your own
  **Terminal** in the project folder, a **Side chat**, and **Background tasks** (dev servers and long builds the
  AI starts, with live output and Stop).
- **Memory and skills.** BHAI remembers how you work — global and per project — and shows "Saved to memory"
  with Undo. Skills are reusable instructions (`/name`), in the same SKILL.md format as Claude Code and Codex:
  import yours, or export them.
- **Your servers over SSH.** Add a server (use your own key or let BHAI make one) and ask "check disk space on
  s1". Every command asks first; anything that changes, deletes or restarts something asks every time.
- Search across all chats, a Projects page, chats grouped by date, and "send in a forked chat".

**Built-in engines**
- **llama.cpp** inside the app — no other AI app needed. Download models from Hugging Face inside BHAI
  (resumable, SHA-256 checked) or add a `.gguf` you already have.
- **Auto-tune** per model on your Mac (e.g. MTP speculative decoding when it is faster), a prompt cache in
  RAM and on disk so switching chats doesn't re-read the history.
- **Pictures** with stable-diffusion.cpp (Z-Image-Turbo): `/image a red fox in snow`.
- **Idle = released.** The model is unloaded after a few idle minutes (your setting) and on quit; RAM, CPU and
  GPU come back.
- Prefer your own server? Any OpenAI-compatible endpoint works (LM Studio, Ollama, …) under Advanced.

**Browser**
- A browser panel inside BHAI, with tabs, that the AI can use — opening new sites, clicking and typing ask
  first; page text is treated as untrusted.
- Or **BHAI for Chrome**: the AI works in one tab of your own Chrome, in a blue "BHAI" tab group, with your
  sign-ins. Settings › AI browser › *Set up Chrome…*.

**Everywhere**
- Menu-bar app: closing the window keeps BHAI in the menu bar; the Dock icon shows only while a window is open.
- Usage page (tokens per day, week, month, year), light and dark, resizable panels.
- **Updates itself** from GitHub Releases — nothing installs without your click (switch it off in Settings).

## 🍎 First launch on macOS

BHAI is signed but not notarised, so macOS stops the first launch:

1. Double-click **`BHAI-x.x.x.pkg`**. macOS says it can't check it — click **Done**.
2. Open **System Settings › Privacy & Security**, scroll down and click **Open Anyway**.
3. The installer opens; follow it. BHAI starts when it finishes.

You only do this once. Voice input asks for **Microphone** permission the first time you press the mic.

## 🧩 BHAI for Chrome

1. In BHAI: **Settings › AI browser › Your Chrome › Set up Chrome…** (registers BHAI with Chrome, Brave,
   Edge and Chromium).
2. In Chrome: `chrome://extensions` → turn on **Developer mode** → **Load unpacked** → press **⇧⌘G** and paste
   the folder BHAI shows.
3. Settings shows **Connected**. Chrome shows its "is debugging this browser" bar while BHAI works; **Cancel**
   stops BHAI until you click the extension icon.

## 🛠 How it works

- `crates/bhai-core` — all logic in Rust: store, path confinement, tools, shell, model streaming, the agent
  loop, approvals, engines, downloads, browser rules.
- `crates/bhai-bridge` — `bhai-chrome-bridge`, Chrome's native-messaging host (Chrome ⇄ BHAI's private socket).
- `app/src-tauri` — the Tauri 2 shell: windows, tray, the built-in browser, the Chrome link.
- `app/src` — the React view.
- `extension/` — BHAI for Chrome (Manifest V3).

Build: `scripts/build-engine.sh` (engines from pinned sources), then `scripts/release-macos.sh`.
Tests: `cargo test -p bhai-core`.

## 🙏 Third-party

llama.cpp, whisper.cpp and stable-diffusion.cpp (MIT) are built unchanged from pinned sources; their licences
ship in `BHAI.app/Contents/Resources/licenses`. Models are not bundled and keep their own licences.

## 📄 License
MIT — see [`LICENSE`](LICENSE). Not affiliated with any AI company — see [`DISCLAIMER.md`](DISCLAIMER.md).
Security: [`SECURITY.md`](SECURITY.md).

## ☕ Support

This project is free and open-source. If it made your work easier, you can **buy me a coffee** — it
genuinely helps me keep building and maintaining free tools like this. 🙏

- **bKash/Nagad** (Personal · *Send Money*): **`01710378396`**

ধন্যবাদ! / Thank you!

<p align="center">Made with care by <a href="https://www.biswashost.com">BiswasHost</a> 🇧🇩</p>
