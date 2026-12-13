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
# that ends up signed inside PhDeskAI.
verify_src() { # <dir> <commit>
  local got
  got=$(/usr/bin/git -C "$1" rev-parse HEAD)
  [ "$got" = "$2" ] || { echo "$1 is at $got, expected $2" >&2; exit 1; }
  [ -z "$(/usr/bin/git -C "$1" status --porcelain --untracked-files=no --ignore-submodules=none)" ] || { echo "$1 has local changes; refusing to build" >&2; exit 1; }
  # "+" = checked out at another commit, "U" = conflict. A submodule that is not checked out at all ("-",
  # e.g. a project's test data) has no files, so nothing of it can reach the build.
  if /usr/bin/git -C "$1" submodule status --recursive | /usr/bin/grep -q '^[+U]'; then
    echo "$1: a submodule is not at its recorded commit" >&2; exit 1
  fi
}
if [ ! -d "$SRC/.git" ]; then
  /usr/bin/git clone --depth 1 --branch "$TAG" https://github.com/ggml-org/llama.cpp.git "$SRC"
fi
verify_src "$SRC" "$COMMIT"
# Few parallel compiles, low priority: an unlimited -j froze a 24 GB Mac (2026-12-09).
JOBS="${PHDESKAI_BUILD_JOBS:-4}"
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

# ---- phdeskai-chrome-bridge (PhDeskAI for Chrome's native-messaging host): small Rust binary, std only ----
RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/build" CARGO_BUILD_JOBS="$JOBS" nice -n 10 cargo build --release -p phdeskai-bridge --manifest-path "$ROOT/Cargo.toml" >/dev/null
BB="$(cargo metadata --format-version 1 --no-deps --manifest-path "$ROOT/Cargo.toml" | /usr/bin/python3 -I -c 'import json,sys;print(json.load(sys.stdin)["target_directory"])')/release/phdeskai-chrome-bridge"
cp "$BB" "$OUT/phdeskai-chrome-bridge-$TRIPLE.new"
mv "$OUT/phdeskai-chrome-bridge-$TRIPLE.new" "$OUT/phdeskai-chrome-bridge-$TRIPLE"
echo "chrome: $OUT/phdeskai-chrome-bridge-$TRIPLE"

# ---- phdeskai-ocr (text in pictures for models that cannot see): macOS Vision, Swift, no home paths ----
case "$TRIPLE" in
  *apple-darwin)
    /usr/bin/xcrun swiftc -O -file-prefix-map "$HOME=/build" -debug-prefix-map "$HOME=/build" -target "${TRIPLE%%-*}-apple-macos13.3" \
      "$ROOT/tools/phdeskai-ocr/main.swift" -o "$OUT/phdeskai-ocr-$TRIPLE.new"
    mv "$OUT/phdeskai-ocr-$TRIPLE.new" "$OUT/phdeskai-ocr-$TRIPLE"
    echo "ocr:    $OUT/phdeskai-ocr-$TRIPLE"
    # phdeskai-pdf (make_file: HTML made from Markdown -> A4 PDF), same rules.
    /usr/bin/xcrun swiftc -O -file-prefix-map "$HOME=/build" -debug-prefix-map "$HOME=/build" -target "${TRIPLE%%-*}-apple-macos13.3" \
      "$ROOT/tools/phdeskai-pdf/main.swift" -o "$OUT/phdeskai-pdf-$TRIPLE.new"
    mv "$OUT/phdeskai-pdf-$TRIPLE.new" "$OUT/phdeskai-pdf-$TRIPLE"
    echo "pdf:    $OUT/phdeskai-pdf-$TRIPLE"
    # phdeskai-control (Mac app control: accessibility tree, approved clicks/typing, window pictures), same rules.
    /usr/bin/xcrun swiftc -O -file-prefix-map "$HOME=/build" -debug-prefix-map "$HOME=/build" -target "${TRIPLE%%-*}-apple-macos13.3" \
      "$ROOT/tools/phdeskai-control/main.swift" -o "$OUT/phdeskai-control-$TRIPLE.new"
    mv "$OUT/phdeskai-control-$TRIPLE.new" "$OUT/phdeskai-control-$TRIPLE"
    echo "control: $OUT/phdeskai-control-$TRIPLE"
    ;;
esac

# ---- tesseract (text in pictures in Bangla, which macOS Vision cannot read) ----
# Static Leptonica with no image libraries: phdeskai-ocr hands it greyscale PGM. Nothing from Homebrew, no curl/archive.
TESS="$ROOT/third_party/tesseract"; LEPT="$ROOT/third_party/leptonica"
[ -d "$TESS/.git" ] || /usr/bin/git clone --depth 1 --branch 5.5.5 https://github.com/tesseract-ocr/tesseract.git "$TESS"
[ -d "$LEPT/.git" ] || /usr/bin/git clone --depth 1 --branch 1.87.0 https://github.com/DanBloomberg/leptonica.git "$LEPT"
verify_src "$TESS" 4292f6890aa86ef64eba32090358f40f69dd6d28
verify_src "$LEPT" 13275a278eb55b5746e33f95fbf5a2c8f604b3ab
OB="$ROOT/third_party/build-ocr-$TRIPLE"; OP="$OB/prefix"
OCOMMON=(-DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DCMAKE_IGNORE_PREFIX_PATH=/opt/homebrew -DCMAKE_PREFIX_PATH="$OP"
  -DCMAKE_INSTALL_PREFIX="$OP" -DCMAKE_C_FLAGS="$PREFIX_MAP" -DCMAKE_CXX_FLAGS="$PREFIX_MAP")
case "$TRIPLE" in *apple-darwin) OCOMMON+=(-DCMAKE_OSX_DEPLOYMENT_TARGET=13.3) ;; esac
cmake -S "$LEPT" -B "$OB/lept" "${OCOMMON[@]}" -DSW_BUILD=OFF -DBUILD_PROG=OFF -DENABLE_ZLIB=OFF -DENABLE_PNG=OFF -DENABLE_GIF=OFF \
  -DENABLE_JPEG=OFF -DENABLE_TIFF=OFF -DENABLE_WEBP=OFF -DENABLE_OPENJPEG=OFF >/dev/null
nice -n 19 cmake --build "$OB/lept" -j "$JOBS" >/dev/null
cmake --install "$OB/lept" >/dev/null
cmake -S "$TESS" -B "$OB/tess" "${OCOMMON[@]}" -DBUILD_TRAINING_TOOLS=OFF -DDISABLE_ARCHIVE=ON -DDISABLE_CURL=ON -DDISABLE_TIFF=ON \
  -DGRAPHICS_DISABLED=ON -DOPENMP_BUILD=OFF -DENABLE_CCACHE=OFF -DBUILD_TESTS=OFF -DLeptonica_DIR="$OP/lib/cmake/leptonica" >/dev/null
nice -n 19 cmake --build "$OB/tess" -j "$JOBS" --target tesseract >/dev/null
cp "$OB/tess/bin/tesseract" "$OUT/tesseract-$TRIPLE.new" && mv "$OUT/tesseract-$TRIPLE.new" "$OUT/tesseract-$TRIPLE"
echo "tess:   $OUT/tesseract-$TRIPLE"
# Language data (Apache-2.0), pinned by checksum: Bangla from the accurate set, English from the small fast set.
TD="$ROOT/app/src-tauri/tessdata"; mkdir -p "$TD"
for spec in "ben best 1cd0129288d1f74f6661c35e638e487bd146a66bb732ecd9e011e48dcb0df623" \
            "eng fast 7d4322bd2a7749724879683fc3912cb542f19906c83bcc1a52132556427170b2"; do
  set -- $spec
  f="$TD/$1.traineddata"
  if [ ! -f "$f" ] || [ "$(/usr/bin/shasum -a 256 "$f" | cut -d' ' -f1)" != "$3" ]; then
    /usr/bin/curl -fsSL -o "$f.part" "https://github.com/tesseract-ocr/tessdata_$2/raw/main/$1.traineddata"
    [ "$(/usr/bin/shasum -a 256 "$f.part" | cut -d' ' -f1)" = "$3" ] || { rm -f "$f.part"; echo "$1.traineddata: wrong checksum" >&2; exit 1; }
    mv "$f.part" "$f"
  fi
done
echo "tessdata: $TD"
