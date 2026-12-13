# PhDeskAI ইনস্টল করার নিয়ম

সব ফাইল পাওয়া যাবে: **https://github.com/jahidmunshi99/PhDeskAI/releases/latest**

| কম্পিউটার | কোন ফাইল নামাবেন |
|---|---|
| Mac (Apple silicon: M1/M2/M3/M4), macOS 13.3 বা নতুন | `PhDeskAI-x.x.x.pkg` (বা `.dmg`) |
| Windows 10/11 (64-bit) | `PhDeskAI-x.x.x-setup.exe` |
| Linux (x86_64) | `phdeskai_x.x.x_amd64.deb` বা `.AppImage` |

Intel প্রসেসরের Mac সাপোর্টেড নয় (AI ইঞ্জিন Apple-এর Metal GPU ব্যবহার করে)।

## macOS

অ্যাপটি Apple-এর পেইড সার্টিফিকেট দিয়ে notarize করা নয়, তাই প্রথমবার macOS একবার সতর্ক করবে।

1. `PhDeskAI-x.x.x.pkg` ডাবল-ক্লিক করুন। macOS বলবে যাচাই করা যায়নি, **Done** চাপুন।
2. **System Settings › Privacy & Security** খুলুন, নিচে স্ক্রল করে **Open Anyway** চাপুন।
3. ইনস্টলার খুলবে, ধাপগুলো অনুসরণ করুন। শেষে PhDeskAI `/Applications`-এ থাকবে ও চালু হবে।

`.dmg` ব্যবহার করলে: খুলে PhDeskAI আইকনটি Applications-এ টেনে আনুন, তারপর প্রথমবার উপরের ২ নম্বর ধাপ।
নিরাপত্তার জন্য `.pkg` ভালো: এতে অ্যাপটি সিস্টেমের মালিকানায় থাকে, অন্য কোনো প্রোগ্রাম ভেতরের ফাইল বদলাতে পারে না।

## Windows

1. ব্রাউজার "isn't commonly downloaded" বললে **Keep** বেছে নিন (Edge: **⋯ › Keep › Keep anyway**)।
2. `PhDeskAI-x.x.x-setup.exe` চালান। "Windows protected your PC" দেখালে **More info › Run anyway**।
3. অ্যাডমিন পাসওয়ার্ড লাগবে না; শুধু আপনার ইউজারের জন্য ইনস্টল হয়ে Start menu-তে আসবে।

## প্রথমবার চালানোর পর

- **Models** থেকে একটি মডেল নামান। আপনার RAM-এর চেয়ে বেশ ছোট মডেল বেছে নিন (৮ GB RAM-এ ১–৪B মডেল)।
- অথবা Settings-এ LM Studio, Ollama বা OpenAI-compatible কোনো সার্ভার যুক্ত করুন।
- পরের আপডেটগুলো অ্যাপের ভেতর থেকেই আসবে (রিলিজ সাইন করা থাকলে)।

## ফাইল যাচাই (ঐচ্ছিক)

প্রতিটি রিলিজে `SHA256SUMS` থাকে। macOS/Linux: `shasum -a 256 <ফাইল>`; Windows PowerShell:
`Get-FileHash <ফাইল>`। ফলাফল `SHA256SUMS`-এর লাইনের সাথে মিলতে হবে।
