#!/usr/bin/env bash
# Copies the installers of one version to names without the version, so the README's
# releases/latest/download/<name> links always give the newest release.
#
#   scripts/download-names.sh <version> <folder with the installers>
#
# Only a .dmg, an .AppImage and an .exe that does not end in -setup.exe: the in-app updater picks an installer by
# its ending (-setup.exe, .pkg, .deb, .rpm; see update.rs) and needs its .sig. These copies have no .sig, on purpose:
# a signature on a name without a version would also fit an older build.
set -euo pipefail
[ $# -eq 2 ] || { echo "usage: $0 <version> <folder>" >&2; exit 2; }
V=$1
cd "$2"
copy() {
  [ -f "$1" ] || { echo "::error::$1 is missing" >&2; exit 1; }
  cp -- "$1" "$2"
  echo "$2"
}
copy "PhDeskAI-$V-setup.exe"       PhDeskAI-Windows-x64.exe
copy "PhDeskAI-$V.dmg"             PhDeskAI-macOS-Apple-Silicon.dmg
copy "PhDeskAI-$V-x86_64.AppImage" PhDeskAI-Linux-x86_64.AppImage
