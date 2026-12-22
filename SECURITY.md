# Security

PhDeskAI runs an AI model that can read your project, edit files, run commands and use a web browser, so
every one of those powers is fenced in and asks you first by default.

## Reporting a vulnerability

Please **do not** open a public issue for security problems. Report them privately through
GitHub's [private vulnerability reporting](https://github.com/jahidmunshi99/PhDeskAI/security/advisories/new) with
details and steps to reproduce. You'll get a response as soon as possible.

## How PhDeskAI protects you

- **Local by default.** The model runs on your Mac. No account, no telemetry. Network use: model and
  voice-model downloads from Hugging Face (only when you ask), the update check against GitHub Releases
  (can be switched off), and web pages you let the AI open.
- **Engines are inside the signed app.** Install with the **`.pkg`**: it puts PhDeskAI in `/Applications`
  owned by the system, so no program running as you can swap an engine or the Chrome helper. (A `.dmg`
  drag-install is owned by you, like any app copied by hand.) The text engine listens on `127.0.0.1`
  only, on a random port, behind a random key passed through the environment (not the command line),
  and PhDeskAI's own requests to it never go through a system proxy. Engines are stopped when idle, when
  PhDeskAI quits, and when PhDeskAI crashes.
- **Hardened runtime.** The app and every engine are signed with the hardened runtime: no injected
  libraries, no debugger attach, and only the Microphone entitlement.
- **Downloads are checked** — models and the voice model are written to a `.part` file and only used
  after their SHA-256 matches.
- **Updates are signed.** Every installer on GitHub has a PhDeskAI Ed25519 signature (the key never
  leaves the publisher's Mac). PhDeskAI checks it before it opens anything, so a file swapped into a
  release is refused. Nothing installs without your click in macOS Installer.
- **The file tools are confined to the project folder.** Paths are resolved (symlinks included) and
  refused when they leave it. Commands are NOT sandboxed: a command you allow runs with your rights.
- **Approvals.** Every file edit shows its whole diff (a change too large to show whole is refused) and
  every command shows the full command line before it runs, unless you pick a looser permission mode
  for that chat. Approval cards never take keyboard focus, so typing cannot approve one.
  - *Accept edits* applies edits without asking — except git settings and hooks, editor task files,
    `.envrc` and executable files, which always ask. Commands still ask.
  - *Auto* runs a command without asking only when it stays in the project and on this computer. It
    asks for paths outside the project, any network request to another computer, inline code
    (`python -c`), new packages (`npx`, `npm install <pkg>`), git settings and network, deleting/moving,
    `sudo`, variables, redirect-following downloads, running a file the chat itself wrote, and command
    text built at run time. It is a careful filter, not a sandbox: the project's own scripts (`npm test`)
    run as written — including tests the AI edited — and the step shows the real command.
  - *Bypass* runs everything except browser actions — use it only in a folder you can afford to lose.
- **Web pages are untrusted.** Page text goes to the model marked as untrusted. Opening or reading a new
  site, clicking and typing ask first, per chat; approvals are bound to the exact element. Password,
  token, one-time-code and card fields are never read or typed into.
- **PhDeskAI for Chrome** (optional) drives ONE tab, in a blue "PhDeskAI" tab group, with Chrome's own
  "is debugging this browser" bar visible. It never reads your other tabs. Pressing **Cancel** on that bar
  stops PhDeskAI until you click the extension icon. Chrome talks to PhDeskAI only through native messaging
  (allowed for this extension's fixed ID) and a private socket in PhDeskAI's owner-only data folder — no
  network port.
- **Private files.** Settings, chats, usage and caches live in `~/Library/Application Support/PhDeskAI`
  (folders `0700`, files `0600`). Connector sign-in keys are encrypted with a key kept in the system's
  password store (Keychain on macOS). On Linux without one, they stay in owner-only files. A damaged or
  unreadable settings file is reported, never overwritten with defaults.
- **macOS:** signed with one persistent signing certificate, so the Microphone permission survives
  updates. Not notarised.

## What PhDeskAI cannot protect against

A model can be wrong, or be steered by text it reads. Keep approvals on for anything you care about,
read the command before you allow it, and keep your projects in version control.
