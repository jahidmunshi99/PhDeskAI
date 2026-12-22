# আর্কিটেকচার ও ফোল্ডার স্ট্রাকচার

PhDeskAI একটি [Tauri 2](https://tauri.app) ডেস্কটপ অ্যাপ: UI React-এ, সব লজিক Rust-এ, আর AI মডেল চলে
কম্পিউটারেই, আলাদা প্রসেস (sidecar) হিসেবে।

```
┌─────────────── PhDeskAI.app / PhDeskAI.exe ───────────────┐
│  React UI (app/src)  ── invoke() ──►  Tauri shell (Rust)   │
│                                        app/src-tauri       │
│                                            │               │
│                                   phdeskai-core (Rust)     │
│        এজেন্ট, টুল, পারমিশন, স্টোর, মডেল, ব্রাউজার, MCP     │
│                                            │               │
│   llama-server · whisper-cli · sd-cli · tesseract (sidecar)│
└────────────────────────────────────────────────────────────┘
         ▲ native messaging
   Chrome এক্সটেনশন (extension/) ◄── phdeskai-chrome-bridge
```

## ফোল্ডার

```
PhDeskAI/
├─ app/
│  ├─ src/                React + TypeScript UI (components/, lib/)
│  ├─ src-tauri/          Tauri শেল: উইন্ডো, ট্রে, কমান্ড, টার্মিনাল, আপডেটার, আইকন
│  └─ packaging/          macOS .pkg ইনস্টলারের পেজ ও স্ক্রিপ্ট
├─ crates/
│  ├─ phdeskai-core/      মূল লজিক (UI ছাড়াই টেস্ট করা যায়)
│  └─ phdeskai-bridge/    Chrome native-messaging হোস্ট
├─ extension/             PhDeskAI for Chrome (Manifest V3)
├─ tools/                 OCR, PDF, অ্যাপ-কন্ট্রোল হেল্পার (macOS: Swift, Windows/Linux: Rust)
├─ scripts/               ইঞ্জিন বিল্ড ও macOS প্যাকেজিং; pins.env-এ সোর্সের নির্দিষ্ট কমিট
├─ docs/                  এই ডকুমেন্টেশন ও লোগো (docs/brand)
└─ .github/workflows/     macOS + Windows + Linux রিলিজ বিল্ড
```

## গুরুত্বপূর্ণ মডিউল (crates/phdeskai-core/src)

| ফাইল | কাজ |
|---|---|
| `agent.rs`, `chat_agent.rs` | AI এজেন্ট লুপ: মডেলকে প্রশ্ন, টুল কল, অনুমোদন |
| `tools.rs`, `paths.rs` | ফাইল টুল; সব পাথ প্রজেক্ট ফোল্ডারের ভেতরে আটকানো |
| `shell.rs` | কমান্ড চালানোর নিয়ম (কোনটা জিজ্ঞেস করবে) |
| `engine.rs`, `llm.rs`, `model.rs` | লোকাল ইঞ্জিন চালানো, মডেল ডাউনলোড ও স্ট্রিমিং |
| `store.rs`, `memory.rs`, `backup.rs` | চ্যাট, সেটিংস, মেমোরি, এনক্রিপ্টেড ব্যাকআপ |
| `browser.rs`, `web.rs`, `web_render.rs` | বিল্ট-ইন ব্রাউজার ও ওয়েব পেজ পড়া |
| `mcp.rs`, `oauth.rs` | MCP কানেক্টর |
| `vault.rs` | কানেক্টরের সাইন-ইন কী এনক্রিপশন |
| `update.rs` | আপডেট চেক ও সাইনেচার যাচাই |

## ডেটা কোথায় থাকে

- macOS: `~/Library/Application Support/PhDeskAI`
- Windows: `%LOCALAPPDATA%\io.github.jahidmunshi99.phdeskai`
- Linux: `~/.local/share/PhDeskAI`

`PHDESKAI_DATA_DIR` এনভায়রনমেন্ট ভেরিয়েবল দিয়ে অন্য জায়গায় রাখা যায়।

## নতুন ফিচার যোগ করার ধরন

1. Rust-এ লজিক `phdeskai-core`-এ লিখুন ও টেস্ট দিন।
2. `app/src-tauri/src/lib.rs`-এ একটি `#[tauri::command]` দিয়ে UI-কে দিন (শুধু `main` উইন্ডো ডাকতে পারে)।
3. React থেকে `app/src/lib/api.ts`-এর মাধ্যমে `invoke()` করুন।
