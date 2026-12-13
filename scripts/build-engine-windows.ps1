#Requires -Version 7.2
<#
Builds PhDeskAI's bundled engines for Windows x64 (MSVC) and places them where Tauri bundles them:
app\src-tauri\binaries\<name>-x86_64-pc-windows-msvc.exe, plus the DLLs in app\src-tauri\binaries\llama-libs\
(shipped as resources at the install root, next to phdeskai.exe and llama-server.exe; see tauri.windows.conf.json).

Same pinned sources and the same verify-the-commit rule as scripts/build-engine.sh (macOS); pins live in
scripts\pins.env. GPU: Vulkan.
  - llama-server: llama.cpp's dynamic-backend layout. llama.dll / ggml.dll / ggml-base.dll / mtmd.dll are
    linked; every CPU generation gets its own ggml-cpu-*.dll (best one picked at start); ggml-vulkan.dll is
    only used when it loads. All of them sit next to llama-server.exe (Windows looks there first, and ggml
    searches the program's folder for backends), so PhDeskAI needs no change on Windows.
  - whisper-cli, whisper-quantize, sd-cli, tesseract: one static exe each (static CRT; CPU + Vulkan inside
    for the ggml ones; each project vendors its own ggml, so they could not share llama.cpp's DLLs).
  - vulkan-1.dll (Khronos loader, Apache-2.0, built from the pinned source) ships next to them, so the exes
    start even on a PC without a Vulkan driver (VMs, basic display adapter): no GPU found = CPU.
  - The MSVC runtime DLLs (msvcp140*, vcruntime140*) ship app-locally for llama.cpp's DLLs (Microsoft's
    supported "local deployment"): no Visual C++ Redistributable install needed.
  - phdeskai-chrome-bridge: Rust.
  - phdeskai-control (app control: UI Automation): Rust, tools/phdeskai-control-rs. phdeskai-ocr / phdeskai-pdf are macOS-only
    (Windows reads pictures with Rust + tesseract and makes PDFs with Edge/Chrome); tauri.windows.conf.json
    leaves them out.

Needs: Visual Studio 2022+ with the C++ workload, git, cmake >= 3.22, python 3, cargo. Vulkan headers,
SPIR-V headers, the loader and glslc are built from pinned sources into $env:PHDESKAI_TOOLS_DIR (no SDK installer).

Environment (all optional):
  PHDESKAI_BUILD_JOBS  parallel compile jobs (default 4)
  PHDESKAI_SRC_DIR     where sources are cloned (default <repo>\third_party). MSVC writes source paths into the
                   programs (asserts); /d1trimfile removes this prefix, and CI also uses a neutral C:\bhsrc.
  PHDESKAI_TOOLS_DIR   Vulkan build toolchain prefix (default $PHDESKAI_SRC_DIR\vk-toolchain-<triple>)
#>
[CmdletBinding()]
param()
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version 3
$PSNativeCommandUseErrorActionPreference = $false   # exit codes are checked by Invoke-Native

function Fail([string]$Message) { throw "build-engine-windows: $Message" }
if (-not $IsWindows) { Fail 'run this on Windows (macOS: scripts/build-engine.sh, Linux: scripts/build-engine-linux.sh)' }

# Runs a program and stops the build if it fails. Arguments are passed as one array (no PowerShell parameter binding).
function Invoke-Native([string]$Exe, [string[]]$ArgList, [switch]$Quiet) {
    if ($Quiet) { $out = & $Exe @ArgList 2>&1 } else { & $Exe @ArgList }
    if ($LASTEXITCODE -ne 0) {
        if ($Quiet) { $out | Select-Object -Last 60 | Out-Host }
        Fail "$Exe failed (exit $LASTEXITCODE): $($ArgList -join ' ')"
    }
}

$Root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path

# ---- pins (plain KEY=VALUE only, checked before use) ----
$Pins = @{}
foreach ($line in Get-Content (Join-Path $Root 'scripts\pins.env')) {
    if ($line -match '^(#.*)?$') { continue }
    if ($line -notmatch '^([A-Z0-9_]+)=([A-Za-z0-9._-]+)$') { Fail "pins.env has a line that is not KEY=VALUE: $line" }
    $Pins[$Matches[1]] = $Matches[2]
}
function Pin([string]$Name) { if (-not $Pins.ContainsKey($Name)) { Fail "pins.env lacks $Name" }; return $Pins[$Name] }

$Jobs = if ($env:PHDESKAI_BUILD_JOBS) { $env:PHDESKAI_BUILD_JOBS } else { '4' }
if ($Jobs -notmatch '^[0-9]+$') { Fail 'PHDESKAI_BUILD_JOBS must be a number' }
$Triple = (& rustc -vV | Select-String '^host: (.+)$').Matches[0].Groups[1].Value
if ($Triple -ne 'x86_64-pc-windows-msvc') { Fail "unsupported host $Triple (this script builds x86_64-pc-windows-msvc)" }
$SrcRoot = if ($env:PHDESKAI_SRC_DIR) { $env:PHDESKAI_SRC_DIR } else { Join-Path $Root 'third_party' }
New-Item -ItemType Directory -Force -Path $SrcRoot | Out-Null
$SrcRoot = (Resolve-Path $SrcRoot).Path.TrimEnd('\')
$Tools = if ($env:PHDESKAI_TOOLS_DIR) { $env:PHDESKAI_TOOLS_DIR } else { Join-Path $SrcRoot "vk-toolchain-$Triple" }
New-Item -ItemType Directory -Force -Path $Tools | Out-Null
$Tools = (Resolve-Path $Tools).Path.TrimEnd('\')
$Out = Join-Path $Root 'app\src-tauri\binaries'
New-Item -ItemType Directory -Force -Path $Out | Out-Null

# MSVC has no -ffile-prefix-map; /d1trimfile strips the source folder from __FILE__ (CMake adds CFLAGS/CXXFLAGS
# to its own defaults, so /EHsc etc. stay).
$env:CFLAGS = "/d1trimfile:$SrcRoot"
$env:CXXFLAGS = "/d1trimfile:$SrcRoot"

function Test-Src([string]$Dir, [string]$Commit) {
    $got = (& git -C $Dir rev-parse HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or $got -ne $Commit) { Fail "$Dir is at $got, expected $Commit" }
    $st = & git -C $Dir status --porcelain --untracked-files=no --ignore-submodules=none
    if ($LASTEXITCODE -ne 0 -or $st) { Fail "$Dir has local changes; refusing to build" }
    $sub = & git -C $Dir submodule status --recursive
    if ($LASTEXITCODE -ne 0) { Fail "${Dir}: git submodule status failed" }
    if ($sub | Where-Object { $_ -match '^[+U]' }) { Fail "${Dir}: a submodule is not at its recorded commit" }
}
# Clones with autocrlf off (the runner's global default converts line endings), then checks the exact commit.
function Get-Src([string]$Dir, [string]$Url, [string]$Tag, [string]$Commit, [switch]$Submodules) {
    if (-not (Test-Path (Join-Path $Dir '.git'))) {
        $a = @('-c', 'core.autocrlf=false', 'clone', '--depth', '1', '--branch', $Tag)
        if ($Submodules) { $a += @('--recurse-submodules', '--shallow-submodules') }
        Invoke-Native git ($a + @($Url, $Dir))
    }
    Test-Src $Dir $Commit
}
# The single built file with this name under a build folder (Release configuration).
function Find-Built([string]$BuildDir, [string]$Name) {
    $hits = @(Get-ChildItem -Path $BuildDir -Recurse -File -Filter $Name | Where-Object { $_.FullName -match '\\Release\\' -or $_.Directory.FullName -eq $BuildDir })
    if ($hits.Count -ne 1) { Fail "expected one $Name under $BuildDir, found $($hits.Count)" }
    return $hits[0].FullName
}
# Copy into place with a rename, so a half-written file is never bundled.
function Set-Placed([string]$From, [string]$To) {
    Copy-Item -LiteralPath $From -Destination "$To.new" -Force
    Move-Item -LiteralPath "$To.new" -Destination $To -Force
}
$Cfg = @('--config', 'Release', '-j', $Jobs)
$Common = @('-A', 'x64', '-DCMAKE_BUILD_TYPE=Release', '-DCMAKE_POLICY_VERSION_MINIMUM=3.5', '-DCMAKE_POLICY_DEFAULT_CMP0091=NEW')
$StaticCrt = @('-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded')

# ---- Visual Studio: dumpbin (dependency check) and the CRT redistributable folder ----
$VsWhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (-not (Test-Path $VsWhere)) { Fail 'vswhere.exe not found: install Visual Studio 2022+ with the C++ workload' }
$Vs = (& $VsWhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath | Select-Object -First 1)
if (-not $Vs) { Fail 'no Visual Studio with the C++ x64 tools' }
$DumpBin = @(Get-ChildItem (Join-Path $Vs 'VC\Tools\MSVC') -Recurse -File -Filter dumpbin.exe | Where-Object { $_.FullName -match '\\bin\\Hostx64\\x64\\' } |
    Sort-Object FullName -Descending)[0].FullName
$CrtDir = Get-ChildItem (Join-Path $Vs 'VC\Redist\MSVC') -Directory |
    Sort-Object { $v = [version]'0.0'; [void][version]::TryParse($_.Name, [ref]$v); $v } -Descending |
    ForEach-Object { Get-ChildItem (Join-Path $_.FullName 'x64') -Directory -Filter 'Microsoft.VC*.CRT' -ErrorAction SilentlyContinue } |
    Select-Object -First 1
if (-not $CrtDir) { Fail 'MSVC CRT redistributable folder (VC\Redist\MSVC\<ver>\x64\Microsoft.VC*.CRT) not found' }

# A shipped program may only need Windows' own DLLs and the ones PhDeskAI ships beside it.
$SystemDll = '^(kernel32|advapi32|user32|shell32|ole32|oleaut32|ws2_32|bcrypt|ntdll|shlwapi|gdi32|crypt32|secur32|iphlpapi|dbghelp|psapi|userenv|winmm|version|cfgmgr32|setupapi|ucrtbase|synchronization)\.dll$|^api-ms-win-.+\.dll$'
function Test-Deps([string]$File, [string]$AlsoAllowed = '^$') {
    $lines = & $DumpBin /nologo /dependents $File
    if ($LASTEXITCODE -ne 0) { Fail "dumpbin failed on $File" }
    $bad = foreach ($l in $lines) {
        if ($l -match '^\s+(\S+\.dll)\s*$') {
            $d = $Matches[1].ToLowerInvariant()
            if ($d -notmatch $SystemDll -and $d -notmatch $AlsoAllowed) { $d }
        }
    }
    if ($bad) { Fail "$(Split-Path $File -Leaf) needs DLLs PhDeskAI does not ship: $($bad -join ', ')" }
}
$Shipped = '^(vulkan-1|msvcp140(_\d+|_atomic_wait|_codecvt_ids)?|vcruntime140(_1)?|llama|llama-common|llama-server-impl|ggml|ggml-base|mtmd)\.dll$'

# ---- Vulkan build toolchain: headers, SPIR-V headers, loader, glslc (pinned; cached by marker) ----
$VkTag = Pin VULKAN_SDK_TAG; $ShadercCommit = Pin SHADERC_COMMIT
$Stamp = Join-Path $Tools ".built-$VkTag-$ShadercCommit"
if (-not (Test-Path $Stamp)) {
    $Vks = Join-Path $SrcRoot 'vk-src'
    New-Item -ItemType Directory -Force -Path $Vks | Out-Null
    Get-Src (Join-Path $Vks 'Vulkan-Headers') https://github.com/KhronosGroup/Vulkan-Headers.git $VkTag (Pin VK_HEADERS_COMMIT)
    Get-Src (Join-Path $Vks 'SPIRV-Headers') https://github.com/KhronosGroup/SPIRV-Headers.git $VkTag (Pin SPIRV_HEADERS_COMMIT)
    Get-Src (Join-Path $Vks 'Vulkan-Loader') https://github.com/KhronosGroup/Vulkan-Loader.git $VkTag (Pin VK_LOADER_COMMIT)
    Get-Src (Join-Path $Vks 'shaderc') https://github.com/google/shaderc.git (Pin SHADERC_TAG) $ShadercCommit
    foreach ($p in 'Vulkan-Headers', 'SPIRV-Headers') {
        Invoke-Native cmake @('-S', (Join-Path $Vks $p), '-B', (Join-Path $Vks "build-$p"), "-DCMAKE_INSTALL_PREFIX=$Tools", '-DBUILD_TESTS=OFF') -Quiet
        Invoke-Native cmake @('--install', (Join-Path $Vks "build-$p"), '--config', 'Release') -Quiet
    }
    Invoke-Native cmake (@('-S', (Join-Path $Vks 'Vulkan-Loader'), '-B', (Join-Path $Vks 'build-loader')) + $Common + $StaticCrt +
        @("-DCMAKE_INSTALL_PREFIX=$Tools", "-DCMAKE_PREFIX_PATH=$Tools", "-DVULKAN_HEADERS_INSTALL_DIR=$Tools", '-DBUILD_TESTS=OFF')) -Quiet
    Invoke-Native cmake (@('--build', (Join-Path $Vks 'build-loader')) + $Cfg) -Quiet
    Invoke-Native cmake @('--install', (Join-Path $Vks 'build-loader'), '--config', 'Release') -Quiet
    # shaderc pins glslang / SPIRV-Tools / SPIRV-Headers by commit in its DEPS file; git-sync-deps fetches those.
    Invoke-Native python @('-I', (Join-Path $Vks 'shaderc\utils\git-sync-deps'))
    Invoke-Native cmake (@('-S', (Join-Path $Vks 'shaderc'), '-B', (Join-Path $Vks 'build-shaderc')) + $Common + $StaticCrt +
        @('-DSHADERC_SKIP_TESTS=ON', '-DSHADERC_SKIP_EXAMPLES=ON', '-DSHADERC_SKIP_COPYRIGHT_CHECK=ON', '-DSPIRV_SKIP_TESTS=ON',
          '-DSPIRV_SKIP_EXECUTABLES=ON', '-DENABLE_GLSLANG_BINARIES=OFF')) -Quiet
    Invoke-Native cmake (@('--build', (Join-Path $Vks 'build-shaderc'), '--target', 'glslc_exe') + $Cfg) -Quiet
    New-Item -ItemType Directory -Force -Path (Join-Path $Tools 'bin') | Out-Null
    Set-Placed (Find-Built (Join-Path $Vks 'build-shaderc') 'glslc.exe') (Join-Path $Tools 'bin\glslc.exe')
    New-Item -ItemType File -Force -Path $Stamp | Out-Null
}
$VkDll = Join-Path $Tools 'bin\vulkan-1.dll'
$VkLib = Join-Path $Tools 'lib\vulkan-1.lib'
foreach ($f in $VkDll, $VkLib, (Join-Path $Tools 'bin\glslc.exe'), (Join-Path $Tools 'include\vulkan\vulkan.h')) {
    if (-not (Test-Path $f)) { Fail "Vulkan toolchain incomplete: $f missing (delete $Stamp to rebuild it)" }
}
$env:VULKAN_SDK = $Tools
$Vk = @("-DVulkan_INCLUDE_DIR=$Tools\include", "-DVulkan_LIBRARY=$VkLib",
        "-DVulkan_GLSLC_EXECUTABLE=$Tools\bin\glslc.exe", "-DCMAKE_PREFIX_PATH=$Tools")
Write-Host "vulkan: headers/loader $VkTag, glslc $((& (Join-Path $Tools 'bin\glslc.exe') --version | Select-Object -First 1))"

# Everything that goes to the install root beside the programs.
$Libs = Join-Path $Out 'llama-libs'
if (Test-Path $Libs) { Remove-Item -LiteralPath $Libs -Recurse -Force }
New-Item -ItemType Directory -Force -Path $Libs | Out-Null
Set-Placed $VkDll (Join-Path $Libs 'vulkan-1.dll')
foreach ($crt in Get-ChildItem $CrtDir.FullName -File | Where-Object { $_.Name -match '^(msvcp140.*|vcruntime140.*)\.dll$' }) {
    Set-Placed $crt.FullName (Join-Path $Libs $crt.Name)
}

# ---- llama.cpp: llama-server + its DLLs (dynamic backends: all CPU variants + Vulkan), shared CRT ----
$Src = Join-Path $SrcRoot 'llama.cpp'
Get-Src $Src https://github.com/ggml-org/llama.cpp.git (Pin LLAMA_TAG) (Pin LLAMA_COMMIT)
$B = Join-Path $Src "build-$Triple"
Invoke-Native cmake (@('-S', $Src, '-B', $B) + $Common + $Vk + @('-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreadedDLL',
    '-DBUILD_SHARED_LIBS=ON', '-DGGML_BACKEND_DL=ON', '-DGGML_CPU_ALL_VARIANTS=ON', '-DGGML_NATIVE=OFF', '-DGGML_OPENMP=OFF',
    '-DGGML_VULKAN=ON', '-DLLAMA_CURL=OFF', '-DLLAMA_OPENSSL=OFF', '-DLLAMA_BUILD_TESTS=OFF', '-DLLAMA_BUILD_EXAMPLES=OFF',
    '-DLLAMA_BUILD_UI=OFF', '-DLLAMA_USE_PREBUILT_UI=OFF', '-DLLAMA_BUILD_HTML=OFF')) -Quiet
# Building llama-server builds ggml, which depends on every backend module (ggml_add_backend_library).
Invoke-Native cmake (@('--build', $B, '--target', 'llama-server') + $Cfg) -Quiet
$server = Find-Built $B 'llama-server.exe'
Set-Placed $server (Join-Path $Out "llama-server-$Triple.exe")
foreach ($dll in Get-ChildItem (Split-Path $server) -File -Filter '*.dll') { Set-Placed $dll.FullName (Join-Path $Libs $dll.Name) }
foreach ($need in 'llama.dll', 'ggml.dll', 'ggml-base.dll', 'ggml-vulkan.dll') {
    if (-not (Test-Path (Join-Path $Libs $need))) { Fail "llama.cpp build lacks $need" }
}
if (-not (Get-ChildItem $Libs -Filter 'ggml-cpu-*.dll')) { Fail 'llama.cpp build lacks the CPU backends' }
Test-Deps (Join-Path $Out "llama-server-$Triple.exe") $Shipped
foreach ($dll in Get-ChildItem $Libs -File -Filter '*.dll') { Test-Deps $dll.FullName $Shipped }
Write-Host "engine: llama-server + $((Get-ChildItem $Libs -Filter '*.dll').Count) DLLs ($(Pin LLAMA_TAG))"

# ---- whisper.cpp (voice input): static whisper-cli + whisper-quantize, Vulkan inside ----
$WSrc = Join-Path $SrcRoot 'whisper.cpp'
Get-Src $WSrc https://github.com/ggml-org/whisper.cpp.git (Pin WHISPER_TAG) (Pin WHISPER_COMMIT)
$WB = Join-Path $WSrc "build-$Triple"
Invoke-Native cmake (@('-S', $WSrc, '-B', $WB) + $Common + $Vk + $StaticCrt + @('-DBUILD_SHARED_LIBS=OFF', '-DGGML_NATIVE=OFF',
    '-DGGML_OPENMP=OFF', '-DGGML_VULKAN=ON', '-DWHISPER_BUILD_TESTS=OFF', '-DWHISPER_SDL2=OFF', '-DWHISPER_CURL=OFF')) -Quiet
Invoke-Native cmake (@('--build', $WB, '--target', 'whisper-cli', 'whisper-quantize') + $Cfg) -Quiet
foreach ($b in 'whisper-cli', 'whisper-quantize') {
    $dest = Join-Path $Out "$b-$Triple.exe"
    Set-Placed (Find-Built $WB "$b.exe") $dest
    Test-Deps $dest '^vulkan-1\.dll$'
}
Write-Host "voice:  whisper-cli + whisper-quantize ($(Pin WHISPER_TAG))"

# ---- stable-diffusion.cpp (pictures): static sd-cli, Vulkan inside, no network/video features ----
$SSrc = Join-Path $SrcRoot 'stable-diffusion.cpp'
Get-Src $SSrc https://github.com/leejet/stable-diffusion.cpp.git (Pin SD_TAG) (Pin SD_COMMIT) -Submodules
$SB = Join-Path $SSrc "build-$Triple"
Invoke-Native cmake (@('-S', $SSrc, '-B', $SB) + $Common + $Vk + $StaticCrt + @('-DSD_BUILD_SHARED_LIBS=OFF', '-DBUILD_SHARED_LIBS=OFF',
    '-DSD_OPENSSL=OFF', '-DSD_WEBP=OFF', '-DSD_WEBM=OFF', '-DSD_VULKAN=ON', '-DGGML_NATIVE=OFF', '-DGGML_OPENMP=OFF')) -Quiet
Invoke-Native cmake (@('--build', $SB, '--target', 'sd-cli') + $Cfg) -Quiet
Set-Placed (Find-Built $SB 'sd-cli.exe') (Join-Path $Out "sd-cli-$Triple.exe")
Test-Deps (Join-Path $Out "sd-cli-$Triple.exe") '^vulkan-1\.dll$'
Write-Host "images: sd-cli ($(Pin SD_TAG))"

# ---- phdeskai-chrome-bridge (Chrome native-messaging host): Rust, std only ----
$oldFlags = $env:RUSTFLAGS
$env:RUSTFLAGS = "$oldFlags --remap-path-prefix=$($env:USERPROFILE)=/home --remap-path-prefix=$Root=/build".Trim()
$env:CARGO_BUILD_JOBS = $Jobs
Invoke-Native cargo @('build', '--release', '-p', 'phdeskai-bridge', '--manifest-path', (Join-Path $Root 'Cargo.toml')) -Quiet
$env:RUSTFLAGS = $oldFlags
$meta = (& cargo metadata --format-version 1 --no-deps --manifest-path (Join-Path $Root 'Cargo.toml')) | ConvertFrom-Json
Set-Placed (Join-Path $meta.target_directory 'release\phdeskai-chrome-bridge.exe') (Join-Path $Out "phdeskai-chrome-bridge-$Triple.exe")
Write-Host 'chrome: phdeskai-chrome-bridge'

# ---- phdeskai-control (app control: UI Automation): Rust ----
$oldFlags = $env:RUSTFLAGS
$env:RUSTFLAGS = "$oldFlags --remap-path-prefix=$($env:USERPROFILE)=/home --remap-path-prefix=$Root=/build".Trim()
$env:CARGO_BUILD_JOBS = $Jobs
Invoke-Native cargo @('build', '--release', '-p', 'phdeskai-control-rs', '--target', $Triple, '--manifest-path', (Join-Path $Root 'Cargo.toml')) -Quiet
$env:RUSTFLAGS = $oldFlags
Set-Placed (Join-Path $meta.target_directory "$Triple\release\phdeskai-control.exe") (Join-Path $Out "phdeskai-control-$Triple.exe")
Write-Host 'control: phdeskai-control'

# ---- tesseract (text in pictures, Bangla): static Leptonica with no image libraries, no curl/archive ----
$Tess = Join-Path $SrcRoot 'tesseract'; $Lept = Join-Path $SrcRoot 'leptonica'
Get-Src $Tess https://github.com/tesseract-ocr/tesseract.git (Pin TESS_TAG) (Pin TESS_COMMIT)
Get-Src $Lept https://github.com/DanBloomberg/leptonica.git (Pin LEPT_TAG) (Pin LEPT_COMMIT)
$OB = Join-Path $SrcRoot "build-ocr-$Triple"; $OP = Join-Path $OB 'prefix'
$OCommon = $Common + $StaticCrt + @('-DBUILD_SHARED_LIBS=OFF', "-DCMAKE_PREFIX_PATH=$OP", "-DCMAKE_INSTALL_PREFIX=$OP")
Invoke-Native cmake (@('-S', $Lept, '-B', (Join-Path $OB 'lept')) + $OCommon + @('-DSW_BUILD=OFF', '-DBUILD_PROG=OFF', '-DENABLE_ZLIB=OFF',
    '-DENABLE_PNG=OFF', '-DENABLE_GIF=OFF', '-DENABLE_JPEG=OFF', '-DENABLE_TIFF=OFF', '-DENABLE_WEBP=OFF', '-DENABLE_OPENJPEG=OFF')) -Quiet
Invoke-Native cmake (@('--build', (Join-Path $OB 'lept')) + $Cfg) -Quiet
Invoke-Native cmake @('--install', (Join-Path $OB 'lept'), '--config', 'Release') -Quiet
$LeptCfg = @(Get-ChildItem $OP -Recurse -File -Filter 'LeptonicaConfig.cmake')
if ($LeptCfg.Count -ne 1) { Fail 'Leptonica did not install its CMake config' }
Invoke-Native cmake (@('-S', $Tess, '-B', (Join-Path $OB 'tess')) + $OCommon + @('-DSW_BUILD=OFF', '-DBUILD_TRAINING_TOOLS=OFF',
    '-DDISABLE_ARCHIVE=ON', '-DDISABLE_CURL=ON', '-DDISABLE_TIFF=ON', '-DGRAPHICS_DISABLED=ON', '-DOPENMP_BUILD=OFF',
    '-DENABLE_CCACHE=OFF', '-DBUILD_TESTS=OFF', "-DLeptonica_DIR=$($LeptCfg[0].DirectoryName)")) -Quiet
Invoke-Native cmake (@('--build', (Join-Path $OB 'tess'), '--target', 'tesseract') + $Cfg) -Quiet
Set-Placed (Find-Built (Join-Path $OB 'tess') 'tesseract.exe') (Join-Path $Out "tesseract-$Triple.exe")
Test-Deps (Join-Path $Out "tesseract-$Triple.exe")
Write-Host 'tess:   tesseract'

# ---- tessdata (Apache-2.0), pinned by checksum ----
$Td = Join-Path $Root 'app\src-tauri\tessdata'
New-Item -ItemType Directory -Force -Path $Td | Out-Null
foreach ($spec in @(@('ben', (Pin TESSDATA_BEN_SET), (Pin TESSDATA_BEN_SHA256)), @('eng', (Pin TESSDATA_ENG_SET), (Pin TESSDATA_ENG_SHA256)))) {
    $lang, $set, $sum = $spec
    $f = Join-Path $Td "$lang.traineddata"
    if (-not (Test-Path $f) -or (Get-FileHash -Algorithm SHA256 $f).Hash.ToLowerInvariant() -ne $sum) {
        Invoke-WebRequest -UseBasicParsing -Uri "https://github.com/tesseract-ocr/tessdata_$set/raw/main/$lang.traineddata" -OutFile "$f.part"
        if ((Get-FileHash -Algorithm SHA256 "$f.part").Hash.ToLowerInvariant() -ne $sum) { Remove-Item -LiteralPath "$f.part"; Fail "$lang.traineddata: wrong checksum" }
        Move-Item -LiteralPath "$f.part" -Destination $f -Force
    }
}
Write-Host "tessdata: $Td"
