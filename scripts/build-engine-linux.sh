#!/usr/bin/env bash
# Builds PhDeskAI's bundled engines for Linux (x86_64 or aarch64, whichever machine runs it) and places them where
# Tauri bundles them: app/src-tauri/binaries/<name>-<target triple>, plus llama.cpp's libraries in
# app/src-tauri/binaries/llama-libs/ (shipped as resources, see tauri.linux.conf.json).
#
# Same pinned sources and the same verify-the-commit rule as scripts/build-engine.sh (macOS); pins live in
# scripts/pins.env. GPU: Vulkan.
#   - llama-server: llama.cpp's dynamic-backend layout. The CPU code is built for every CPU generation
#     (libggml-cpu-*.so, the best one is picked at start) and the Vulkan backend is a separate
#     libggml-vulkan.so that is only used when it loads (no Vulkan driver = CPU, never a failed start).
#     The libraries go to /usr/lib/PhDeskAI/engines/llama (deb) or <AppDir>/usr/lib/PhDeskAI/engines/llama
#     (AppImage); llama-server finds the linked ones through its RUNPATH ($ORIGIN/../lib/PhDeskAI/engines/llama)
#     and the backends through its WORKING DIRECTORY: PhDeskAI must start it with that folder as current dir.
#   - whisper-cli, whisper-quantize, sd-cli: one static binary each (CPU + Vulkan inside; each project
#     vendors its own ggml, so their libraries could not share llama.cpp's folder). They need the system
#     Vulkan loader libvulkan.so.1 (the .deb depends on libvulkan1); with no GPU driver they run on the CPU.
#   - tesseract: static, no image libraries, no curl/archive (same as macOS).
#   - phdeskai-chrome-bridge: Rust.
#   - phdeskai-control (app control: AT-SPI2 + X11): Rust, tools/phdeskai-control-rs. phdeskai-ocr / phdeskai-pdf are macOS-only
#     (Linux reads pictures with Rust + tesseract and makes PDFs with Chrome); tauri.linux.conf.json leaves them out.
#
# Needs: git, cmake >= 3.22, a C/C++ compiler, python3, curl, sha256sum, readelf, cargo, and the Vulkan
# loader's development file (Debian/Ubuntu: apt install libvulkan-dev). Vulkan headers, SPIR-V headers and
# glslc are built from pinned sources into $PHDESKAI_TOOLS_DIR (no Vulkan SDK needed, nothing from a PPA).
#
# Environment (all optional):
#   PHDESKAI_BUILD_JOBS  parallel compile jobs (default 4: an unlimited -j froze a 24 GB Mac once)
#   PHDESKAI_SRC_DIR     where sources are cloned (default <repo>/third_party)
#   PHDESKAI_TOOLS_DIR   Vulkan build toolchain prefix (default $PHDESKAI_SRC_DIR/vk-toolchain-<triple>)
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
die() { echo "build-engine-linux: $*" >&2; exit 1; }
[ "$(uname -s)" = Linux ] || die "run this on Linux (macOS: scripts/build-engine.sh, Windows: scripts/build-engine-windows.ps1)"

# ---- pins (plain KEY=VALUE only, checked before use) ----
PINS="$ROOT/scripts/pins.env"
if grep -nvE '^(#.*|[A-Z0-9_]+=[A-Za-z0-9._-]+)?$' "$PINS" >&2; then die "pins.env has a line that is not KEY=VALUE"; fi
# shellcheck source-path=SCRIPTDIR source=pins.env
. "$PINS"

JOBS="${PHDESKAI_BUILD_JOBS:-4}"
case "$JOBS" in ''|*[!0-9]*) die "PHDESKAI_BUILD_JOBS must be a number" ;; esac
TRIPLE="$(rustc -vV | sed -n 's/^host: //p')"
case "$TRIPLE" in
  x86_64-unknown-linux-gnu|aarch64-unknown-linux-gnu) ;;
  *) die "unsupported host $TRIPLE" ;;
esac
SRCROOT="${PHDESKAI_SRC_DIR:-$ROOT/third_party}"
mkdir -p "$SRCROOT"
SRCROOT="$(cd "$SRCROOT" && pwd)"
TOOLS="${PHDESKAI_TOOLS_DIR:-$SRCROOT/vk-toolchain-$TRIPLE}"
OUT="$ROOT/app/src-tauri/binaries"
mkdir -p "$OUT"

verify_src() { # <dir> <commit>
  local got
  got=$(git -C "$1" rev-parse HEAD)
  [ "$got" = "$2" ] || die "$1 is at $got, expected $2"
  [ -z "$(git -C "$1" status --porcelain --untracked-files=no --ignore-submodules=none)" ] || die "$1 has local changes; refusing to build"
  if git -C "$1" submodule status --recursive | grep -q '^[+U]'; then die "$1: a submodule is not at its recorded commit"; fi
}
fetch_src() { # <dir> <url> <tag> <commit> [submodules]
  if [ ! -d "$1/.git" ]; then
    if [ "${5:-}" = submodules ]; then
      git clone --depth 1 --branch "$3" --recurse-submodules --shallow-submodules "$2" "$1"
    else
      git clone --depth 1 --branch "$3" "$2" "$1"
    fi
  fi
  verify_src "$1" "$4"
}
# Copy into place with a rename, so a half-written file is never bundled.
place() { # <file> <dest>
  cp "$1" "$2.new"
  chmod 0755 "$2.new"
  mv "$2.new" "$2"
}
# A shipped binary may only need these system libraries (anything else = a dependency the user may lack).
check_deps() { # <file> [extra allowed soname regex]
  local extra="${2:-^$}" needed bad
  needed=$(readelf -d "$1" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p')
  bad=$(printf '%s\n' "$needed" | grep -vE '^(libc\.so\.6|libm\.so\.6|libdl\.so\.2|libpthread\.so\.0|librt\.so\.1|ld-linux.*\.so\.[0-9]+|libgcc_s\.so\.1|libvulkan\.so\.1)$' | grep -vE "$extra" | grep -v '^$' || true)
  [ -z "$bad" ] || die "$(basename "$1") needs libraries PhDeskAI does not ship: $(echo "$bad" | tr '\n' ' ')"
}

# Never publish the build machine's folder paths: C/C++ record source paths (asserts, logs).
PREFIX_MAP="-ffile-prefix-map=$HOME=/home -ffile-prefix-map=$ROOT=/build -ffile-prefix-map=$SRCROOT=/src"
STATIC_RT="-static-libstdc++ -static-libgcc"
# arm64: Ubuntu 22.04's gcc 11 knows neither the newest Arm CPU variants llama.cpp builds (armv9.2-a+sme)
# nor Tesseract's dot-product code; clang 15 builds both. x86_64 keeps gcc.
ARM_CC=()
if [ "$(uname -m)" = aarch64 ]; then
  ARM_CC=(-DCMAKE_C_COMPILER=clang-15 -DCMAKE_CXX_COMPILER=clang++-15)
fi
COMMON=("${ARM_CC[@]}" -DCMAKE_BUILD_TYPE=Release -DCMAKE_POLICY_VERSION_MINIMUM=3.5 -DCMAKE_C_FLAGS="$PREFIX_MAP" -DCMAKE_CXX_FLAGS="$PREFIX_MAP")

# ---- Vulkan build toolchain: headers, SPIR-V headers, glslc (pinned; cached by marker) ----
STAMP="$TOOLS/.built-$VULKAN_SDK_TAG-$SHADERC_COMMIT"
if [ ! -f "$STAMP" ]; then
  VKS="$SRCROOT/vk-src"
  mkdir -p "$VKS" "$TOOLS"
  fetch_src "$VKS/Vulkan-Headers" https://github.com/KhronosGroup/Vulkan-Headers.git "$VULKAN_SDK_TAG" "$VK_HEADERS_COMMIT"
  fetch_src "$VKS/SPIRV-Headers" https://github.com/KhronosGroup/SPIRV-Headers.git "$VULKAN_SDK_TAG" "$SPIRV_HEADERS_COMMIT"
  fetch_src "$VKS/shaderc" https://github.com/google/shaderc.git "$SHADERC_TAG" "$SHADERC_COMMIT"
  for p in Vulkan-Headers SPIRV-Headers; do
    cmake -S "$VKS/$p" -B "$VKS/build-$p" -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$TOOLS" -DBUILD_TESTS=OFF >/dev/null
    cmake --install "$VKS/build-$p" >/dev/null
  done
  # shaderc pins glslang / SPIRV-Tools / SPIRV-Headers by commit in its DEPS file; git-sync-deps fetches those.
  python3 -I "$VKS/shaderc/utils/git-sync-deps"
  cmake -S "$VKS/shaderc" -B "$VKS/build-shaderc" -DCMAKE_BUILD_TYPE=Release -DSHADERC_SKIP_TESTS=ON -DSHADERC_SKIP_EXAMPLES=ON \
    -DSHADERC_SKIP_COPYRIGHT_CHECK=ON -DSPIRV_SKIP_TESTS=ON -DSPIRV_SKIP_EXECUTABLES=ON -DENABLE_GLSLANG_BINARIES=OFF >/dev/null
  nice -n 19 cmake --build "$VKS/build-shaderc" -j "$JOBS" --target glslc_exe >/dev/null
  mkdir -p "$TOOLS/bin"
  place "$VKS/build-shaderc/glslc/glslc" "$TOOLS/bin/glslc"
  touch "$STAMP"
fi
VK_LIB="$(gcc -print-file-name=libvulkan.so)"
[ -e "$VK_LIB" ] && [ "$VK_LIB" != libvulkan.so ] || die "the Vulkan loader's development file is missing (apt install libvulkan-dev)"
export VULKAN_SDK="$TOOLS"
VK=(-DVulkan_INCLUDE_DIR="$TOOLS/include" -DVulkan_LIBRARY="$VK_LIB" -DVulkan_GLSLC_EXECUTABLE="$TOOLS/bin/glslc" -DCMAKE_PREFIX_PATH="$TOOLS")
echo "vulkan: headers $VULKAN_SDK_TAG, glslc $("$TOOLS/bin/glslc" --version | head -1)"

# ---- llama.cpp: llama-server + its libraries (dynamic backends: all CPU variants + Vulkan) ----
SRC="$SRCROOT/llama.cpp"
fetch_src "$SRC" https://github.com/ggml-org/llama.cpp.git "$LLAMA_TAG" "$LLAMA_COMMIT"
B="$SRC/build-$TRIPLE"
# shellcheck disable=SC2016 # $ORIGIN is for the dynamic loader, not the shell
cmake -S "$SRC" -B "$B" "${COMMON[@]}" "${VK[@]}" -DBUILD_SHARED_LIBS=ON -DGGML_BACKEND_DL=ON -DGGML_CPU_ALL_VARIANTS=ON \
  -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF -DGGML_VULKAN=ON -DLLAMA_CURL=OFF -DLLAMA_OPENSSL=OFF -DLLAMA_BUILD_TESTS=OFF \
  -DLLAMA_BUILD_EXAMPLES=OFF -DLLAMA_BUILD_UI=OFF -DLLAMA_USE_PREBUILT_UI=OFF -DLLAMA_BUILD_HTML=OFF \
  -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON -DCMAKE_INSTALL_RPATH='$ORIGIN/../lib/PhDeskAI/engines/llama:$ORIGIN' >/dev/null
# Building llama-server builds ggml, which depends on every backend module (ggml_add_backend_library).
nice -n 19 cmake --build "$B" -j "$JOBS" --target llama-server >/dev/null
place "$B/bin/llama-server" "$OUT/llama-server-$TRIPLE"
LIBS="$OUT/llama-libs"
rm -rf "${LIBS:?}"
mkdir -p "$LIBS"
# One copy per library, named by its SONAME (what the loader asks for); backend modules have no SONAME.
for f in "$B"/bin/*.so*; do
  [ -L "$f" ] && continue
  so=$(readelf -d "$f" | sed -n 's/.*(SONAME).*\[\(.*\)\]/\1/p')
  place "$f" "$LIBS/${so:-$(basename "$f")}"
done
for need in libllama.so libggml.so libggml-base.so libggml-vulkan.so; do
  ls "$LIBS/$need"* >/dev/null 2>&1 || die "llama.cpp build lacks $need"
done
ls "$LIBS"/libggml-cpu-*.so >/dev/null 2>&1 || die "llama.cpp build lacks the CPU backends"
check_deps "$OUT/llama-server-$TRIPLE" '^lib(llama|llama-common|llama-server-impl|ggml|ggml-base|mtmd)\.so(\.[0-9]+)*$|^libstdc\+\+\.so\.6$'
for f in "$LIBS"/*; do check_deps "$f" '^lib(llama|llama-common|llama-server-impl|ggml|ggml-base|mtmd)\.so(\.[0-9]+)*$|^libstdc\+\+\.so\.6$'; done
echo "engine: $OUT/llama-server-$TRIPLE + $(find "$LIBS" -name '*.so*' | wc -l) libraries ($LLAMA_TAG)"

# ---- whisper.cpp (voice input): static whisper-cli + whisper-quantize, Vulkan inside ----
WSRC="$SRCROOT/whisper.cpp"
fetch_src "$WSRC" https://github.com/ggml-org/whisper.cpp.git "$WHISPER_TAG" "$WHISPER_COMMIT"
WB="$WSRC/build-$TRIPLE"
cmake -S "$WSRC" -B "$WB" "${COMMON[@]}" "${VK[@]}" -DBUILD_SHARED_LIBS=OFF -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF -DGGML_VULKAN=ON \
  -DWHISPER_BUILD_TESTS=OFF -DWHISPER_SDL2=OFF -DWHISPER_CURL=OFF -DCMAKE_EXE_LINKER_FLAGS="$STATIC_RT" >/dev/null
nice -n 19 cmake --build "$WB" -j "$JOBS" --target whisper-cli whisper-quantize >/dev/null
for b in whisper-cli whisper-quantize; do
  place "$WB/bin/$b" "$OUT/$b-$TRIPLE"
  check_deps "$OUT/$b-$TRIPLE"
done
echo "voice:  $OUT/whisper-cli-$TRIPLE + whisper-quantize ($WHISPER_TAG)"

# ---- stable-diffusion.cpp (pictures): static sd-cli, Vulkan inside, no network/video features ----
SSRC="$SRCROOT/stable-diffusion.cpp"
fetch_src "$SSRC" https://github.com/leejet/stable-diffusion.cpp.git "$SD_TAG" "$SD_COMMIT" submodules
SB="$SSRC/build-$TRIPLE"
cmake -S "$SSRC" -B "$SB" "${COMMON[@]}" "${VK[@]}" -DSD_BUILD_SHARED_LIBS=OFF -DBUILD_SHARED_LIBS=OFF -DSD_OPENSSL=OFF -DSD_WEBP=OFF \
  -DSD_WEBM=OFF -DSD_VULKAN=ON -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF -DCMAKE_EXE_LINKER_FLAGS="$STATIC_RT" >/dev/null
nice -n 19 cmake --build "$SB" -j "$JOBS" --target sd-cli >/dev/null
place "$SB/bin/sd-cli" "$OUT/sd-cli-$TRIPLE"
check_deps "$OUT/sd-cli-$TRIPLE"
echo "images: $OUT/sd-cli-$TRIPLE ($SD_TAG)"

# ---- phdeskai-chrome-bridge (Chrome native-messaging host): Rust, std only ----
RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/home --remap-path-prefix=$ROOT=/build" CARGO_BUILD_JOBS="$JOBS" \
  nice -n 10 cargo build --release -p phdeskai-bridge --manifest-path "$ROOT/Cargo.toml" >/dev/null
TD_RUST="$(cargo metadata --format-version 1 --no-deps --manifest-path "$ROOT/Cargo.toml" | python3 -I -c 'import json,sys;print(json.load(sys.stdin)["target_directory"])')"
place "$TD_RUST/release/phdeskai-chrome-bridge" "$OUT/phdeskai-chrome-bridge-$TRIPLE"
echo "chrome: $OUT/phdeskai-chrome-bridge-$TRIPLE"

# ---- phdeskai-control (app control: AT-SPI2 over D-Bus + X11): Rust, pure (no system libraries) ----
RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/home --remap-path-prefix=$ROOT=/build" CARGO_BUILD_JOBS="$JOBS" \
  nice -n 10 cargo build --release -p phdeskai-control-rs --target "$TRIPLE" --manifest-path "$ROOT/Cargo.toml" >/dev/null
place "$TD_RUST/$TRIPLE/release/phdeskai-control" "$OUT/phdeskai-control-$TRIPLE"
echo "control: $OUT/phdeskai-control-$TRIPLE"

# ---- tesseract (text in pictures, Bangla): static Leptonica with no image libraries, no curl/archive ----
TESS="$SRCROOT/tesseract"; LEPT="$SRCROOT/leptonica"
fetch_src "$TESS" https://github.com/tesseract-ocr/tesseract.git "$TESS_TAG" "$TESS_COMMIT"
fetch_src "$LEPT" https://github.com/DanBloomberg/leptonica.git "$LEPT_TAG" "$LEPT_COMMIT"
OB="$SRCROOT/build-ocr-$TRIPLE"; OP="$OB/prefix"
OCOMMON=("${COMMON[@]}" -DBUILD_SHARED_LIBS=OFF -DCMAKE_PREFIX_PATH="$OP" -DCMAKE_INSTALL_PREFIX="$OP")
cmake -S "$LEPT" -B "$OB/lept" "${OCOMMON[@]}" -DSW_BUILD=OFF -DBUILD_PROG=OFF -DENABLE_ZLIB=OFF -DENABLE_PNG=OFF -DENABLE_GIF=OFF \
  -DENABLE_JPEG=OFF -DENABLE_TIFF=OFF -DENABLE_WEBP=OFF -DENABLE_OPENJPEG=OFF >/dev/null
nice -n 19 cmake --build "$OB/lept" -j "$JOBS" >/dev/null
cmake --install "$OB/lept" >/dev/null
cmake -S "$TESS" -B "$OB/tess" "${OCOMMON[@]}" -DSW_BUILD=OFF -DBUILD_TRAINING_TOOLS=OFF -DDISABLE_ARCHIVE=ON -DDISABLE_CURL=ON \
  -DDISABLE_TIFF=ON -DGRAPHICS_DISABLED=ON -DOPENMP_BUILD=OFF -DENABLE_CCACHE=OFF -DBUILD_TESTS=OFF \
  -DLeptonica_DIR="$OP/lib/cmake/leptonica" -DCMAKE_EXE_LINKER_FLAGS="$STATIC_RT" >/dev/null
nice -n 19 cmake --build "$OB/tess" -j "$JOBS" --target tesseract >/dev/null
place "$OB/tess/bin/tesseract" "$OUT/tesseract-$TRIPLE"
check_deps "$OUT/tesseract-$TRIPLE"
echo "tess:   $OUT/tesseract-$TRIPLE"

# ---- tessdata (Apache-2.0), pinned by checksum ----
TD="$ROOT/app/src-tauri/tessdata"; mkdir -p "$TD"
for spec in "ben $TESSDATA_BEN_SET $TESSDATA_BEN_SHA256" "eng $TESSDATA_ENG_SET $TESSDATA_ENG_SHA256"; do
  read -r lang set sum <<<"$spec"
  f="$TD/$lang.traineddata"
  if [ ! -f "$f" ] || [ "$(sha256sum "$f" | cut -d' ' -f1)" != "$sum" ]; then
    curl -fsSL -o "$f.part" "https://github.com/tesseract-ocr/tessdata_$set/raw/main/$lang.traineddata"
    [ "$(sha256sum "$f.part" | cut -d' ' -f1)" = "$sum" ] || { rm -f "$f.part"; die "$lang.traineddata: wrong checksum"; }
    mv "$f.part" "$f"
  fi
done
echo "tessdata: $TD"
