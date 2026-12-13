#!/usr/bin/env bash
#
# Signs the Windows and Linux builds that CI made for a tag, on THIS Mac (the update-signing key never
# leaves it), and attaches the signatures to the tag's DRAFT release.
#
#   scripts/release-all.sh vX.Y.Z [run-id]
#
# 1. finds the successful "Release (Windows + Linux)" run for the tag (or uses run-id) and checks it built
#    the tag's exact commit;
# 2. downloads only the run's SHA256SUMS (not the ~600 MB of installers), checks it equals the draft's
#    SHA256SUMS and that the draft's installers have exactly those digests (GitHub's sha256 of each asset);
# 3. signs every installer's name + SHA-256 with the BH family update key (the same message the app checks);
# 4. writes per-OS .sha256 files and, right before uploading, checks once more that each .sig verifies
#    against its SHA256SUMS line and the draft still holds those exact bytes (CI never replaces a draft's
#    asset); then uploads the .sig/.sha256 files to the draft release
#    and checks the draft's installers one last time.
# It never publishes a release and never deletes one.
set -euo pipefail
HERE=$(cd "$(dirname "$0")/.." && pwd)
REPO="${PHDESKAI_REPO:-jahidmunshi99/PhDeskAI}"
WORKFLOW=release.yml
die() { echo "release-all: $*" >&2; exit 1; }

TAG="${1:-}"
[[ "$TAG" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "usage: scripts/release-all.sh vX.Y.Z [run-id]"
VER="${TAG#v}"
KEY="${BH_UPDATE_KEY:-$HOME/.bh-release/update-signing.key}"
[ -f "$KEY" ] || die "missing $KEY (the update signing key)"
command -v gh >/dev/null || die "gh (GitHub CLI) is needed"

FILES=("PhDeskAI-$VER-setup.exe" "PhDeskAI-$VER-x86_64.AppImage" "PhDeskAI-$VER-aarch64.AppImage" "phdeskai_${VER}_amd64.deb" "phdeskai_${VER}_arm64.deb")

# ---- the run that built this tag ----
TAG_SHA=$(gh api "repos/$REPO/commits/$TAG" -q .sha) || die "tag $TAG not found on $REPO"
RUN="${2:-}"
if [ -z "$RUN" ]; then
  RUN=$(gh run list --repo "$REPO" --workflow "$WORKFLOW" --branch "$TAG" --event push --status success \
    --json databaseId -q '.[0].databaseId')
  [ -n "$RUN" ] || die "no successful $WORKFLOW run for $TAG yet (gh run list --repo $REPO --workflow $WORKFLOW)"
fi
[[ "$RUN" =~ ^[0-9]+$ ]] || die "run id must be a number"
RUN_INFO=$(gh run view "$RUN" --repo "$REPO" --json headSha,conclusion,workflowName -q '"\(.headSha) \(.conclusion) \(.workflowName)"')
read -r RUN_SHA RUN_OK RUN_NAME <<<"$RUN_INFO"
[ "$RUN_SHA" = "$TAG_SHA" ] || die "run $RUN built $RUN_SHA, but $TAG is $TAG_SHA"
[ "$RUN_OK" = success ] || die "run $RUN ended with '$RUN_OK'"
echo "==> run $RUN ($RUN_NAME) built $TAG at $TAG_SHA"

# ---- the draft release must exist and stay a draft ----
is_draft() { [ "$(gh release view "$TAG" --repo "$REPO" --json isDraft -q .isDraft 2>/dev/null)" = true ]; }
is_draft || die "$TAG has no DRAFT release (CI makes one on the tag push); this script only changes drafts"

# ---- download + check ----
WORK=$(mktemp -d)
trap 'rm -rf "${WORK:?}"' EXIT
# Only the run's SHA256SUMS is downloaded (a few hundred bytes): a signature covers just the file name and its
# SHA-256, and GitHub reports the SHA-256 of every draft asset, so the 600 MB of installers never need to come
# to this Mac. The run's sums must equal the draft's SHA256SUMS asset, and every draft installer's digest must
# equal its line (draft_matches) - the same bytes the old full download proved.
gh run download "$RUN" --repo "$REPO" --name phdeskai-sha256sums --dir "$WORK/artifacts"
mkdir -p "$WORK/dist"
hits=$(find "$WORK/artifacts" -type f -name SHA256SUMS)
[ "$(printf '%s\n' "$hits" | grep -c .)" -eq 1 ] || die "expected one SHA256SUMS in run $RUN's artifacts"
cp "$hits" "$WORK/dist/SHA256SUMS"
gh release download "$TAG" --repo "$REPO" --pattern SHA256SUMS --dir "$WORK/draft"
cmp -s "$WORK/dist/SHA256SUMS" "$WORK/draft/SHA256SUMS" || die "the draft's SHA256SUMS differs from run $RUN's"
cd "$WORK/dist"
[ "$(awk '{print $2}' SHA256SUMS | sort)" = "$(printf '%s\n' "${FILES[@]}" | sort)" ] || die "SHA256SUMS does not list exactly the five installers"
awk 'NF != 2 || length($1) != 64 || $1 !~ /^[0-9a-f]+$/ {bad=1} END {exit bad}' SHA256SUMS || die "SHA256SUMS has a malformed line"
# The draft must hold the very same bytes (GitHub records a sha256 digest per asset).
draft_matches() {
  local assets f want got
  assets=$(gh release view "$TAG" --repo "$REPO" --json assets -q '.assets[] | "\(.name) \(.digest)"')
  for f in "${FILES[@]}"; do
    want=$(awk -v n="$f" '$2 == n {print $1}' SHA256SUMS)
    got=$(awk -v n="$f" '$1 == n {print $2}' <<<"$assets")
    [ "$got" = "sha256:$want" ] || die "the draft's $f is not the file CI checked (draft: ${got:-missing}, CI: sha256:$want)"
  done
}
draft_matches
echo "==> the draft's five installers match run $RUN's SHA256SUMS"

# ---- sign (the app refuses an installer without a valid signature) ----
export CARGO_BUILD_JOBS="${PHDESKAI_BUILD_JOBS:-4}"
(cd "$HERE" && nice -n 10 cargo run -q --release -p phdeskai-core --example release_sign -- sign-sums "$KEY" "$WORK/dist/SHA256SUMS" "$WORK/dist")
sums_of() { local f; for f in "$@"; do awk -v n="$f" '$2 == n' SHA256SUMS; done; }
sums_of "PhDeskAI-$VER-setup.exe" > "PhDeskAI-$VER-windows.sha256"
sums_of "PhDeskAI-$VER-x86_64.AppImage" "phdeskai_${VER}_amd64.deb" > "PhDeskAI-$VER-linux-x86_64.sha256"
sums_of "PhDeskAI-$VER-aarch64.AppImage" "phdeskai_${VER}_arm64.deb" > "PhDeskAI-$VER-linux-aarch64.sha256"
UPLOAD=("${FILES[@]/%/.sig}" "PhDeskAI-$VER-windows.sha256" "PhDeskAI-$VER-linux-x86_64.sha256" "PhDeskAI-$VER-linux-aarch64.sha256")
for f in "${UPLOAD[@]}"; do [ -s "$f" ] || die "$f was not written"; done

# ---- upload (only to a draft, everything checked again right before) ----
# Each .sig must verify against its SHA256SUMS line, and the draft must still hold those bytes. Together: every
# .sig uploaded verifies against the draft's asset of the same name. (CI's draft job never replaces an existing
# asset, so it cannot change after this check; the check after the upload would still catch it.)
(cd "$HERE" && nice -n 10 cargo run -q --release -p phdeskai-core --example release_sign -- verify-sums "$WORK/dist/SHA256SUMS" "$WORK/dist") || die "a signature does not match SHA256SUMS; nothing uploaded"
draft_matches
is_draft || die "$TAG stopped being a draft; nothing uploaded"
gh release upload "$TAG" --repo "$REPO" --clobber "${UPLOAD[@]}"
draft_matches
echo "==> uploaded to the draft $TAG:"
printf '   %s\n' "${UPLOAD[@]}"

cat <<EOF

Left to do (by hand; this script never publishes or deletes):
  1. macOS: scripts/build-engine.sh && scripts/release-macos.sh, then
     gh release upload $TAG --repo $REPO dist/PhDeskAI-$VER.pkg dist/PhDeskAI-$VER.dmg dist/PhDeskAI-$VER.pkg.sig dist/PhDeskAI-$VER.dmg.sig dist/PhDeskAI-$VER.sha256
  2. Read the draft's title and notes on GitHub, then publish it there yourself.
  3. After the new release is published and checked: delete the previous release + tag (family convention).
EOF
