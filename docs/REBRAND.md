# BHAI থেকে PhDeskAI: যা বদলানো হয়েছে

| বিষয় | আগে | এখন |
|---|---|---|
| নাম | BHAI | PhDeskAI |
| অ্যাপ আইডেন্টিফায়ার | `com.biswashost.bhai` | `io.github.jahidmunshi99.phdeskai` |
| GitHub রিপো | `wpexpertinbd/BHAI` | `jahidmunshi99/PhDeskAI` |
| Rust crate | `bhai-core`, `bhai-bridge`, `bhai-control-rs` | `phdeskai-core`, `phdeskai-bridge`, `phdeskai-control-rs` |
| সহায়ক টুল | `tools/bhai-*` | `tools/phdeskai-*` |
| এনভায়রনমেন্ট ভেরিয়েবল | `BHAI_*` | `PHDESKAI_*` |
| ব্যাকআপ ফাইলের চিহ্ন | `BHAIBAK1` | `PHDKBAK1` (৮ বাইট রাখতে হয়) |
| macOS ব্রাউজার প্রোফাইল আইডি | `BHAI-browser-v1` | `PhDk-browser-v1` (১৬ বাইট রাখতে হয়) |
| ভার্সন | 0.2.22 | 1.0.0 |
| লোগো | নীল চ্যাট-বাবল | ProgHive-এর সাদা { P } চিহ্ন, গাঢ় বেগুনি ব্যাকগ্রাউন্ডে |

## লোগো ফাইল

- `docs/brand/phdeskai-appicon.svg`: অ্যাপ আইকনের মূল ফাইল (১০২৪×১০২৪)
- `docs/brand/phdeskai-mark-white.svg`, `phdeskai-mark-black.svg`: শুধু চিহ্ন
- `scripts/AppIcon-1024.png` থেকে সব আইকন বানানো হয়: `cd app && npx tauri icon ../scripts/AppIcon-1024.png`
- ট্রে আইকন (`app/src-tauri/icons/tray.png`) কালো-স্বচ্ছ ৩৬×৩৬; macOS নিজেই রং মানিয়ে নেয়।

## লাইসেন্স

মূল প্রজেক্ট MIT লাইসেন্সে। MIT অনুযায়ী মূল কপিরাইট নোটিশ রাখা বাধ্যতামূলক, তাই `LICENSE`, `NOTICE.txt` ও
`DISCLAIMER.md`-এ BiswasHost-এর কপিরাইট রাখা হয়েছে, পাশে নতুন কপিরাইট যোগ হয়েছে। git হিস্ট্রিতেও মূল কমিটগুলো আছে।

## পুরোনো ইনস্টলের সাথে সম্পর্ক

আইডেন্টিফায়ার ও ডেটা ফোল্ডার নতুন, তাই একই কম্পিউটারে BHAI ও PhDeskAI আলাদাভাবে থাকতে পারে; PhDeskAI
BHAI-এর চ্যাট বা সেটিংস পড়বে না, আর BHAI-এর আপডেটও নেবে না।
