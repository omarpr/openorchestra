#!/usr/bin/env bash
# Publish a released openOrchestra build to the Homebrew tap.
#
#   ./script/update-homebrew-cask.sh --check            # preflight only
#   ./script/update-homebrew-cask.sh --verify-dmg <dmg> # signature check only
#   ./script/update-homebrew-cask.sh <tag> [<dmg>]      # e.g. v1.0.0
#
# Renders packaging/homebrew/openorchestra.rb for <tag>, writes it to
# Casks/openorchestra.rb in the local checkout of the tap (`brew tap
# omarpr/tap` first), runs brew style + audit, then commits and pushes the tap.
# `make release` runs this after the GitHub Release is created. Run it by hand
# to backfill a tag, or to retry after a failed tap push.
#
# The sha256 is taken from the asset GitHub actually serves (downloaded with
# gh), never from a local file alone: a cask whose checksum matches a DMG that
# was rebuilt after upload fails for every user. When <dmg> is given, it must
# match the downloaded asset too. Before it is hashed, the downloaded DMG must
# carry a valid Developer ID signature from the release team, pass Gatekeeper
# and have its notarization ticket stapled: the cask never pins an image the
# release pipeline didn't sign.
#
# Env:
#   OO_HOMEBREW_TAP   tap name (default: omarpr/tap)
#   OO_TEAM_ID        the release team the DMG must be signed by (default: the
#                     one script/notarize-mac.sh asserts)
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TEMPLATE="$ROOT/packaging/homebrew/openorchestra.rb"
TAP="${OO_HOMEBREW_TAP:-omarpr/tap}"
CASK_NAME="openorchestra"
SOURCE_REPO="omarpr/openorchestra"
# Same default as script/notarize-mac.sh, which signs the release.
OO_TEAM_ID="${OO_TEAM_ID:-HLWNR3FFHW}"

say() { printf '\033[1;34m==>\033[0m %s\n' "$*"; }
die() { printf '\033[1;31merror:\033[0m %s\n' "$*" >&2; exit 1; }

usage() {
  sed -n '2,25p' "$0" | sed 's/^# \{0,1\}//'
}

# Refuse a DMG that isn't the release team's signed, notarized image.
verify_dmg() {
  local dmg="$1" team
  for cmd in codesign spctl xcrun; do
    command -v "$cmd" >/dev/null 2>&1 || die "$cmd is required"
  done
  [ -f "$dmg" ] || die "no such file: $dmg"
  codesign --verify --strict -- "$dmg" 2>/dev/null \
    || die "$dmg has no valid code signature"
  team="$(codesign -dv --verbose=2 -- "$dmg" 2>&1)" \
    || die "can't read the code signature of $dmg"
  team="$(printf '%s\n' "$team" | sed -n 's/^TeamIdentifier=//p')"
  [ "$team" = "$OO_TEAM_ID" ] \
    || die "$dmg is signed by team '${team:-none}', not the release team $OO_TEAM_ID"
  spctl -a -t open --context context:primary-signature -- "$dmg" 2>/dev/null \
    || die "Gatekeeper rejects $dmg"
  xcrun stapler validate -q -- "$dmg" >/dev/null 2>&1 \
    || die "$dmg has no stapled notarization ticket"
}

# Everything that can fail before touching the tap. Cheap, so package-mac.sh
# runs it before a long release build rather than after it.
preflight() {
  for cmd in brew gh git ruby shasum codesign spctl xcrun; do
    command -v "$cmd" >/dev/null 2>&1 || die "$cmd is required"
  done
  [ -f "$TEMPLATE" ] || die "cask template missing: $TEMPLATE"
  gh auth status >/dev/null 2>&1 || die "gh is not authenticated: run 'gh auth login'"

  # Homebrew downloads anonymously. A cask pointing at a private repo's
  # release passes every local check and then 404s for every user.
  local visibility
  visibility="$(gh repo view "$SOURCE_REPO" --json visibility --jq .visibility)"
  [ "$visibility" = "PUBLIC" ] \
    || die "$SOURCE_REPO is $visibility; Homebrew can't download its releases until it is public"

  TAP_DIR="$(brew --repository "$TAP" 2>/dev/null)" || true
  [ -n "${TAP_DIR:-}" ] && [ -d "$TAP_DIR/.git" ] \
    || die "tap $TAP is not checked out; run: brew tap $TAP"
  git -C "$TAP_DIR" remote get-url origin >/dev/null 2>&1 || die "tap $TAP has no origin remote"

  # Homebrew 7 won't load a cask from a third-party tap until it is trusted,
  # and `brew audit` below loads it by name. Checked here so a release fails
  # before the build, not after the GitHub Release is already public. (Users
  # are unaffected: `brew install --cask omarpr/tap/openorchestra` trusts the
  # cask it names.)
  local trusted
  trusted="$(brew trust --json=v1 2>/dev/null || true)"
  if ! printf '%s' "$trusted" | grep -qE "\"($TAP|$TAP/$CASK_NAME)\""; then
    die "Homebrew doesn't trust $TAP/$CASK_NAME yet; run once: brew trust --cask $TAP/$CASK_NAME"
  fi
  [ -z "$(git -C "$TAP_DIR" status --porcelain)" ] \
    || die "tap checkout $TAP_DIR has uncommitted changes; commit or discard them first"
}

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  usage
  exit 0
fi

if [ "${1:-}" = "--verify-dmg" ]; then
  [ $# -eq 2 ] || { usage >&2; exit 2; }
  verify_dmg "$2"
  say "$2 is signed by team $OO_TEAM_ID and notarized"
  exit 0
fi

if [ "${1:-}" = "--check" ]; then
  preflight
  say "homebrew preflight passed ($TAP)"
  exit 0
fi

[ $# -ge 1 ] && [ $# -le 2 ] || { usage >&2; exit 2; }
TAG="$1"
LOCAL_DMG="${2:-}"

[[ "$TAG" =~ ^v([0-9]+\.[0-9]+\.[0-9]+)$ ]] \
  || die "tag must look like v<major>.<minor>.<patch>, e.g. v1.0.0 (got: $TAG)"
VERSION="${BASH_REMATCH[1]}"
ASSET="openOrchestra-$VERSION-universal.dmg"

preflight

say "fetching $ASSET from release $TAG"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
gh release download "$TAG" --repo "$SOURCE_REPO" --pattern "$ASSET" --dir "$WORK" \
  || die "release $TAG has no asset named $ASSET"
verify_dmg "$WORK/$ASSET"
SHA="$(shasum -a 256 "$WORK/$ASSET" | awk '{print $1}')"

if [ -n "$LOCAL_DMG" ]; then
  [ -f "$LOCAL_DMG" ] || die "no such file: $LOCAL_DMG"
  LOCAL_SHA="$(shasum -a 256 "$LOCAL_DMG" | awk '{print $1}')"
  [ "$LOCAL_SHA" = "$SHA" ] \
    || die "local $LOCAL_DMG does not match the uploaded asset (local $LOCAL_SHA, release $SHA)"
fi

say "updating $TAP to $VERSION"
git -C "$TAP_DIR" pull --ff-only --quiet
mkdir -p "$TAP_DIR/Casks"
CASK="$TAP_DIR/Casks/$CASK_NAME.rb"
sed -e "s/^  version \"VERSION\"$/  version \"$VERSION\"/" \
    -e "s/^  sha256 \"SHA256\"$/  sha256 \"$SHA\"/" "$TEMPLATE" > "$CASK"
grep -q -e '"VERSION"' -e '"SHA256"' "$CASK" && die "template placeholders were not all filled in"
ruby -c "$CASK" >/dev/null || die "rendered cask is not valid Ruby"

# On any failure below, put the tap back the way it was, so a retry starts
# from a clean checkout instead of tripping the dirty-tap preflight.
restore_tap() {
  git -C "$TAP_DIR" checkout --quiet -- "Casks/$CASK_NAME.rb" 2>/dev/null \
    || rm -f "$CASK"
}
trap 'restore_tap; rm -rf "$WORK"' ERR

brew style "$CASK"
brew audit --cask --online --strict "$TAP/$CASK_NAME"

git -C "$TAP_DIR" add -- "Casks/$CASK_NAME.rb"
trap - ERR
if git -C "$TAP_DIR" diff --cached --quiet; then
  say "tap already has $CASK_NAME $VERSION; nothing to commit"
else
  git -C "$TAP_DIR" commit --quiet -m "$CASK_NAME $VERSION"
fi
# Push even when there was nothing to commit: a previous run may have
# committed and then failed to push, and its commit is the one users need.
git -C "$TAP_DIR" push --quiet origin HEAD \
  || die "committed to $TAP_DIR but the push failed; retry with: git -C \"$TAP_DIR\" push origin HEAD"

say "published $CASK_NAME $VERSION to $TAP"
echo "    install with:  brew install --cask $TAP/$CASK_NAME"
