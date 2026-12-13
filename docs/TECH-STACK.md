# টেক স্ট্যাক

| স্তর | প্রযুক্তি | ভার্সন |
|---|---|---|
| ডেস্কটপ শেল | Tauri | 2.13 |
| UI | React + TypeScript + Vite | React 19, TS 5.7, Vite 7 |
| লজিক | Rust (tokio) | stable, edition 2021 |
| AI ইঞ্জিন | llama.cpp, whisper.cpp, stable-diffusion.cpp, Tesseract | `scripts/pins.env`-এ পিন করা |
| Chrome এক্সটেনশন | Manifest V3 JavaScript | — |
| বিল্ড ও রিলিজ | GitHub Actions | `.github/workflows/release.yml` |

## সিদ্ধান্ত: স্ট্যাক বদলানো হয়নি

প্রশ্ন ছিল: JavaScript/Next.js/React দিয়ে নতুন করে বানানো উচিত কিনা। উত্তর: না।

- **UI আগে থেকেই React + TypeScript।** UI-র সব কাজ React জানলেই করা যায়।
- **Next.js এখানে কাজে আসে না।** ডেস্কটপ অ্যাপে সার্ভার নেই; Next.js কেবল static export হিসেবে চলত, তখন
  SSR বা API routes কোনো কাজে লাগে না। Vite দ্রুততর ও সহজ।
- **Electron-এ নতুন করে লেখা ক্ষতিকর।** প্রায় ৫৪,০০০ লাইনের পরীক্ষিত Rust কোড আবার লিখতে হতো, অ্যাপের
  আকার অনেক বাড়ত (Electron নিজের Chromium বহন করে), RAM বেশি লাগত, নিরাপত্তা-বিভাজন দুর্বল হতো।
  AI ইঞ্জিনগুলো C++ বলে সেগুলো Electron-এও থাকত।
- **ভার্সনগুলো হালনাগাদ।** Tauri 2, React 19, Vite 7 এখনকার সর্বশেষ প্রজন্ম।

যা শিখলে সুবিধা হবে: নতুন ব্যাকএন্ড ফিচারের জন্য বেসিক Rust (struct, Result, async)। UI কাজের জন্য কিছু লাগবে না।
