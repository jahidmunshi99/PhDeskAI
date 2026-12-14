# নতুন ভার্সন রিলিজ করা

রিলিজ পুরোপুরি GitHub Actions করে (`.github/workflows/release.yml`)। একটি `vX.Y.Z` ট্যাগ পুশ করলেই macOS,
Windows ও Linux বিল্ড হয়, আপডেটের জন্য সাইন হয় এবং Releases পেজে প্রকাশ হয়।

## ধাপ

1. ভার্সন বাড়ান, তিন জায়গায় একই সংখ্যা:
   - `Cargo.toml` → `[workspace.package] version`
   - `app/src-tauri/tauri.conf.json` → `version`
   - `app/package.json` → `version` (তারপর `cd app && npm install --package-lock-only`)
2. কমিট ও পুশ করুন।
3. রিলিজ চালু করুন, দুটোর যেকোনো একভাবে:
   - **সবচেয়ে সহজ:** GitHub-এ **Actions › Release › Run workflow** চাপুন, তারপর সবুজ **Run workflow** ("publish" আগে থেকেই টিক দেওয়া থাকে)। এটা নিজেই
     `v<ভার্সন>` ট্যাগ বানিয়ে রিলিজ প্রকাশ করবে।
   - অথবা টার্মিনালে: `git tag v1.0.1 && git push origin v1.0.1`
4. **Actions** ট্যাবে "Release" ওয়ার্কফ্লো দেখুন (প্রায় ১–২ ঘণ্টা; Windows-এ Vulkan টুলচেইন প্রথমবার বেশি সময় নেয়)।
5. শেষ হলে https://github.com/jahidmunshi99/PhDeskAI/releases/latest-এ ফাইলগুলো আসবে।

শুধু পরীক্ষা: "publish"-এর টিক তুলে দিয়ে Run workflow চালালে শুধু Artifacts হিসেবে ফাইল পাবেন, রিলিজ হবে না।

## GitHub Secrets

Settings › Secrets and variables › Actions › **New repository secret**

| নাম | কী দেবেন | না দিলে |
|---|---|---|
| `UPDATE_SIGNING_KEY` | আপডেট-সাইনিং কী (৩২ বাইট, base64) | ইনস্টলার কাজ করবে, কিন্তু অ্যাপের ভেতরের আপডেটার নতুন ভার্সন ইনস্টল করবে না |
| `MACOS_CERT_P12` | (ঐচ্ছিক) কোড-সাইনিং সার্টিফিকেটের .p12, base64 | অ্যাপ ad-hoc সাইন হবে; প্রতি আপডেটে মাইক্রোফোন পারমিশন আবার চাইবে |
| `MACOS_CERT_PASSWORD` | (ঐচ্ছিক) ওই .p12-এর পাসওয়ার্ড | — |

### আপডেট-সাইনিং কী সম্পর্কে

- পাবলিক অংশ কোডে আছে: `crates/phdeskai-core/src/update_key.in`।
- প্রাইভেট অংশ **কখনো রিপোতে রাখবেন না**। শুধু GitHub Secret ও আপনার পাসওয়ার্ড ম্যানেজারে রাখুন।
- কী হারালে: নতুন কী বানাতে হবে (`cargo run -p phdeskai-core --example release_sign -- keygen <ফাইল>`), নতুন
  পাবলিক কী `update_key.in`-এ বসাতে হবে। পুরোনো ইনস্টলগুলো তখন অটো-আপডেট পাবে না; একবার হাতে নতুন ভার্সন
  ইনস্টল করতে হবে।
- রিলিজ জব সাইন করার পর অ্যাপের নিজের পাবলিক কী দিয়ে যাচাই করে; কী না মিললে রিলিজ থেমে যায়।

## স্থানীয়ভাবে Mac-এ বিল্ড

```bash
bash scripts/build-engine.sh          # ইঞ্জিন (প্রথমবার দীর্ঘ সময়)
cd app && npm ci && cd ..
bash scripts/release-macos.sh dist    # dist/PhDeskAI-x.y.z.pkg ও .dmg
```

নিজস্ব সার্টিফিকেট থাকলে `PHDESKAI_MAC_IDENTITY="<নাম বা SHA-1>"` দিন; আপডেট-সাইনিং কী
`~/.phdeskai-release/update-signing.key`-এ থাকলে (বা `PHDESKAI_UPDATE_KEY=<পাথ>`) `.sig` ফাইলও তৈরি হবে।

## ডেভেলপমেন্ট

```bash
bash scripts/build-engine.sh          # প্রথমবার: Tauri-র জন্য ইঞ্জিন বাইনারি লাগে (Windows: scripts/build-engine-windows.ps1)
cd app && npm ci && npx tauri dev     # অ্যাপ ডেভ মোডে, UI বদলালে সাথে সাথে রিলোড
cargo test -p phdeskai-core           # টেস্ট
```
