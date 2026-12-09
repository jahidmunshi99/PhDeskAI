#!/bin/bash
# Builds llama.cpp's llama-server from the pinned source and places it where Tauri bundles it
# (app/src-tauri/binaries/llama-server-<target triple>). Self-contained: Metal library embedded,
# no curl/OpenSSL, no web UI download.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SRC="$ROOT/third_party/llama.cpp"
TAG="v1.1.1"
COMMIT="1579b02545274244eb159d204218d8dfab37baf0"
# Tags can move: every source is checked against its exact commit, with no local changes, before a build
# that ends up signed inside BHAI.
verify_src() { # <dir> <commit>
  local got
  got=$(/usr/bin/git -C "$1" rev-parse HEAD)
  [ "$got" = "$2" ] || { echo "$1 is at $got, expected $2" >&2; exit 1; }
  [ -z "$(/usr/bin/git -C "$1" status --porcelain --untracked-files=no --ignore-submodules=none)" ] || { echo "$1 has local changes; refusing to build" >&2; exit 1; }
  if /usr/bin/git -C "$1" submodule status --recursive | /usr/bin/grep -q '^[+U-]'; then
    echo "$1: a submodule is not at its recorded commit" >&2; exit 1
  fi
}
if [ ! -d "$SRC/.git" ]; then
  /usr/bin/git clone --depth 1 --branch "$TAG" https://github.com/ggml-org/llama.cpp.git "$SRC"
fi
verify_src "$SRC" "$COMMIT"
# Few parallel compiles, low priority: an unlimited -j froze a 24 GB Mac (2026-12-09).
JOBS="${BHAI_BUILD_JOBS:-4}"
TRIPLE="$(rustc -vV | /usr/bin/sed -n 's/^host: //p')"
B="$SRC/build-$TRIPLE"
# Never publish this Mac's folder paths: C/C++ record source paths (asserts, logs); map the home folder away.
PREFIX_MAP="-ffile-prefix-map=$HOME=/build"
NOPATH=(-DCMAKE_C_FLAGS="$PREFIX_MAP" -DCMAKE_CXX_FLAGS="$PREFIX_MAP" -DCMAKE_OBJC_FLAGS="$PREFIX_MAP" -DCMAKE_OBJCXX_FLAGS="$PREFIX_MAP")
FLAGS=("${NOPATH[@]}" -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DLLAMA_CURL=OFF -DLLAMA_OPENSSL=OFF
  -DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF -DLLAMA_BUILD_UI=OFF -DLLAMA_USE_PREBUILT_UI=OFF -DLLAMA_BUILD_HTML=OFF)
case "$TRIPLE" in
  *apple-darwin) FLAGS+=(-DGGML_METAL=ON -DGGML_METAL_EMBED_LIBRARY=ON -DCMAKE_OSX_DEPLOYMENT_TARGET=13.3) ;;
esac
cmake -S "$SRC" -B "$B" "${FLAGS[@]}" >/dev/null
nice -n 19 cmake --build "$B" --config Release -j "$JOBS" --target llama-server >/dev/null
OUT="$ROOT/app/src-tauri/binaries"
mkdir -p "$OUT"
cp "$B/bin/llama-server" "$OUT/llama-server-$TRIPLE.new"
mv "$OUT/llama-server-$TRIPLE.new" "$OUT/llama-server-$TRIPLE"
echo "engine: $OUT/llama-server-$TRIPLE ($(git -C "$SRC" describe --tags 2>/dev/null || echo "$TAG"))"
otool -L "$OUT/llama-server-$TRIPLE" 2>/dev/null | /usr/bin/grep -v "/System/\|/usr/lib/" | tail -n +2 || true

# ---- whisper.cpp (voice input): whisper-cli, same self-contained build ----
WSRC="$ROOT/third_party/whisper.cpp"
WTAG="v1.9.6"
WCOMMIT="96ec4d9823e9d0211944172da35f9f29134af990"
if [ ! -d "$WSRC/.git" ]; then
  /usr/bin/git clone --depth 1 --branch "$WTAG" https://github.com/ggml-org/whisper.cpp.git "$WSRC"
fi
verify_src "$WSRC" "$WCOMMIT"
WB="$WSRC/build-$TRIPLE"
WFLAGS=("${NOPATH[@]}" -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DWHISPER_BUILD_TESTS=OFF -DWHISPER_SDL2=OFF -DWHISPER_CURL=OFF)
case "$TRIPLE" in
  *apple-darwin) WFLAGS+=(-DGGML_METAL=ON -DGGML_METAL_EMBED_LIBRARY=ON -DCMAKE_OSX_DEPLOYMENT_TARGET=13.3) ;;
esac
cmake -S "$WSRC" -B "$WB" "${WFLAGS[@]}" >/dev/null
nice -n 19 cmake --build "$WB" --config Release -j "$JOBS" --target whisper-cli whisper-quantize >/dev/null
for b in whisper-cli whisper-quantize; do
  cp "$WB/bin/$b" "$OUT/$b-$TRIPLE.new"
  mv "$OUT/$b-$TRIPLE.new" "$OUT/$b-$TRIPLE"
done
echo "voice:  $OUT/whisper-cli-$TRIPLE + whisper-quantize ($WTAG; the quantizer shrinks the Bangla model built on the Mac)"

# ---- stable-diffusion.cpp (pictures): sd-cli, self-contained, no network/video features ----
SSRC="$ROOT/third_party/stable-diffusion.cpp"
STAG="master-1206-baf0da0"
SCOMMIT="baf0da07f2366407f088f8af3b4bd1538d7c5393"
if [ ! -d "$SSRC/.git" ]; then
  /usr/bin/git clone --depth 1 --branch "$STAG" --recurse-submodules --shallow-submodules https://github.com/leejet/stable-diffusion.cpp.git "$SSRC"
fi
verify_src "$SSRC" "$SCOMMIT"
SB="$SSRC/build-$TRIPLE"
SFLAGS=("${NOPATH[@]}" -DCMAKE_BUILD_TYPE=Release -DSD_BUILD_SHARED_LIBS=OFF -DBUILD_SHARED_LIBS=OFF -DSD_OPENSSL=OFF -DSD_WEBP=OFF -DSD_WEBM=OFF)
case "$TRIPLE" in
  *apple-darwin) SFLAGS+=(-DSD_METAL=ON -DGGML_METAL_EMBED_LIBRARY=ON -DCMAKE_OSX_DEPLOYMENT_TARGET=13.3) ;;
esac
cmake -S "$SSRC" -B "$SB" "${SFLAGS[@]}" >/dev/null
nice -n 19 cmake --build "$SB" --config Release -j "$JOBS" --target sd-cli >/dev/null
cp "$SB/bin/sd-cli" "$OUT/sd-cli-$TRIPLE.new"
mv "$OUT/sd-cli-$TRIPLE.new" "$OUT/sd-cli-$TRIPLE"
echo "images: $OUT/sd-cli-$TRIPLE ($STAG)"

# ---- bhai-chrome-bridge (BHAI for Chrome's native-messaging host): small Rust binary, std only ----
RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/build" CARGO_BUILD_JOBS="$JOBS" nice -n 10 cargo build --release -p bhai-bridge --manifest-path "$ROOT/Cargo.toml" >/dev/null
BB="$(cargo metadata --format-version 1 --no-deps --manifest-path "$ROOT/Cargo.toml" | /usr/bin/python3 -I -c 'import json,sys;print(json.load(sys.stdin)["target_directory"])')/release/bhai-chrome-bridge"
cp "$BB" "$OUT/bhai-chrome-bridge-$TRIPLE.new"
mv "$OUT/bhai-chrome-bridge-$TRIPLE.new" "$OUT/bhai-chrome-bridge-$TRIPLE"
echo "chrome: $OUT/bhai-chrome-bridge-$TRIPLE"

# ---- bhai-ocr (text in pictures for models that cannot see): macOS Vision, Swift, no home paths ----
case "$TRIPLE" in
  *apple-darwin)
    /usr/bin/xcrun swiftc -O -file-prefix-map "$HOME=/build" -debug-prefix-map "$HOME=/build" -target "${TRIPLE%%-*}-apple-macos13.3" \
      "$ROOT/tools/bhai-ocr/main.swift" -o "$OUT/bhai-ocr-$TRIPLE.new"
    mv "$OUT/bhai-ocr-$TRIPLE.new" "$OUT/bhai-ocr-$TRIPLE"
    echo "ocr:    $OUT/bhai-ocr-$TRIPLE"
    ;;
esac
