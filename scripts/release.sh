#!/usr/bin/env bash
set -euo pipefail

readonly ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
readonly SERVICE="amafu-website"
readonly ARCH="amd64"

HOST="${AMAFU_RELEASE_HOST:-}"
KEY="${AMAFU_RELEASE_KEY:-$HOME/.config/amafu/release.key}"
BASE_URL="${AMAFU_RELEASE_BASE_URL:-https://amafu.org}"
TRACK="stable"
VERSION=""
RELEASES_DIR=""
DOCS_DIR=""
DEPLOY_WEBSITE=0
UPLOAD=1
ALLOW_DIRTY=0
JOBS="${JOBS:-2}"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target/release-build}"

usage() {
  cat <<USAGE
Build a new Amafu release and publish it on the website.

usage: scripts/release.sh --host USER@HOST [options]

  --host USER@HOST       the machine that runs the website ($SERVICE service)
  --key FILE             the release signing key (default: $KEY)
  --base-url URL         the website's public address (default: $BASE_URL)
  --track stable|edge    stable gets the next YY.MM.N version, edge is named after the commit
  --version VERSION      use this version instead
  --releases-dir DIR     where the website keeps releases (default: read from the service)
  --docs-dir DIR         where the website reads docs (default: read from the service)
  --website              also deploy the website itself and sync docs/
  --no-upload            build and sign into dist/ only
  --allow-dirty          release uncommitted changes
  -h, --help             show this help

Make a signing key once with:
  amafu release create-key --private-key $KEY
Clusters and sticks trust the public half, which this script prints.
USAGE
}

say() { printf '\033[1m==> %s\033[0m\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --host) HOST="$2"; shift 2 ;;
    --key) KEY="$2"; shift 2 ;;
    --base-url) BASE_URL="${2%/}"; shift 2 ;;
    --track) TRACK="$2"; shift 2 ;;
    --version) VERSION="$2"; shift 2 ;;
    --releases-dir) RELEASES_DIR="$2"; shift 2 ;;
    --docs-dir) DOCS_DIR="$2"; shift 2 ;;
    --website) DEPLOY_WEBSITE=1; shift ;;
    --no-upload) UPLOAD=0; shift ;;
    --allow-dirty) ALLOW_DIRTY=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; exit 2 ;;
  esac
done

[[ "$TRACK" == "stable" || "$TRACK" == "edge" ]] || die "--track is stable or edge"
[[ -f "$KEY" ]] || die "no signing key at $KEY; make one with: amafu release create-key --private-key $KEY"
if ((UPLOAD)) || ((DEPLOY_WEBSITE)); then
  [[ -n "$HOST" ]] || die "give the website machine with --host, or build only with --no-upload"
fi
for tool in cargo sgdisk mformat mcopy python3 curl rsync ssh; do
  command -v "$tool" >/dev/null || die "$tool is missing"
done

remote() { ssh -o BatchMode=yes "$HOST" "$@"; }

service_argument() {
  remote "systemctl show $SERVICE -p ExecStart --value" | tr ' ' '\n' | grep -A1 -x -- "$1" | tail -1
}

find_remote_directories() {
  [[ -n "$RELEASES_DIR" ]] || RELEASES_DIR="$(service_argument --releases-dir)"
  [[ -n "$DOCS_DIR" ]] || DOCS_DIR="$(service_argument --docs-dir)"
  [[ -n "$RELEASES_DIR" ]] || die "cannot read the releases directory from $SERVICE on $HOST; pass --releases-dir"
}

check_tree() {
  if [[ -n "$(git -C "$ROOT" status --porcelain)" ]]; then
    ((ALLOW_DIRTY)) || die "the working tree has uncommitted changes; commit them or pass --allow-dirty"
    say "releasing uncommitted changes"
  fi
}

next_stable_version() {
  local prefix newest existing
  prefix="$(date -u +%y.%m)"
  existing="$(remote "ls -1 '$RELEASES_DIR' 2>/dev/null" || true)"
  newest="$(printf '%s\n' "$existing" | sed -n "s/^${prefix//./\\.}\.\([0-9]*\)$/\1/p" | sort -n | tail -1)"
  echo "$prefix.$(( ${newest:-0} + 1 ))"
}

choose_version() {
  if [[ -n "$VERSION" ]]; then
    return
  fi
  if [[ "$TRACK" == "edge" ]]; then
    VERSION="edge-$(git -C "$ROOT" rev-parse --short HEAD)"
  elif ((UPLOAD)); then
    VERSION="$(next_stable_version)"
  else
    VERSION="$(date -u +%y.%m).0"
  fi
}

feature_level() {
  sed -n 's/.*SUPPORTED_FEATURE_LEVEL: FeatureLevel = FeatureLevel(\([0-9]*\)).*/\1/p' "$ROOT/crates/domain/src/features.rs"
}

build() {
  say "building the node image (CARGO_BUILD_JOBS=$JOBS)"
  (cd "$ROOT" && nice -n 19 env CARGO_BUILD_JOBS="$JOBS" CARGO_TARGET_DIR="$TARGET_DIR" image/build release)
  say "building the amafu command"
  (cd "$ROOT" && nice -n 19 env CARGO_TARGET_DIR="$TARGET_DIR" cargo build -q --release -j "$JOBS" -p amafu-command-line)
}

package() {
  local release="$1" amafu="$TARGET_DIR/release/amafu" built="$ROOT/image/output/release"
  rm -rf "$release"
  mkdir -p "$release"
  cp "$built/node-image.tar" "$release/node-image.tar"
  say "signing $VERSION"
  "$amafu" release sign --private-key "$KEY" --bundle "$release/node-image.tar" --version "$VERSION" \
    --feature-level "$(feature_level)" --url "$BASE_URL/artifacts/$VERSION/node-image.tar" > "$release/node-image.json"
  "$amafu" release public-key --private-key "$KEY" > "$release/image-keys"
  say "building the USB installer"
  "$ROOT/image/installer" --image-directory "$built" --manifest "$release/node-image.json" \
    --image-keys "$release/image-keys" --output "$release/amafu-installer.img"
  (cd "$release" && sha256sum node-image.tar node-image.json amafu-installer.img > SHA256SUMS)
}

upload() {
  local release="$1" partial="$RELEASES_DIR/.$VERSION.partial"
  say "uploading $VERSION to $HOST:$RELEASES_DIR"
  remote "mkdir -p '$partial'"
  rsync -a --info=progress2 "$release/" "$HOST:$partial/"
  remote "mv '$partial' '$RELEASES_DIR/$VERSION'"
}

deploy_website() {
  say "building the website"
  (cd "$ROOT" && nice -n 19 env CARGO_TARGET_DIR="$TARGET_DIR" cargo build -q --release -j "$JOBS" -p amafu-website)
  say "deploying the website to $HOST"
  rsync -a "$TARGET_DIR/release/amafu-website" "$HOST:/tmp/amafu-website.new"
  remote "sudo install -m 0755 /tmp/amafu-website.new /usr/local/bin/amafu-website && rm /tmp/amafu-website.new && sudo systemctl restart $SERVICE"
  if [[ -n "$DOCS_DIR" ]]; then
    say "syncing docs to $HOST:$DOCS_DIR"
    rsync -a --delete "$ROOT/docs/" "$HOST:$DOCS_DIR/"
  fi
}

verify() {
  say "checking $BASE_URL"
  local listed
  for _ in $(seq 1 10); do
    listed="$(curl -fsS "$BASE_URL/api/releases?track=$TRACK&limit=200" || true)"
    if grep -q "\"version\":\"$VERSION\"" <<<"$listed"; then
      curl -fsS -o /dev/null -I -L "$BASE_URL/downloads/$TRACK/$VERSION/$ARCH/installer" \
        || die "$VERSION is listed but its installer does not download"
      return
    fi
    sleep 3
  done
  die "$BASE_URL does not list $VERSION"
}

main() {
  check_tree
  if ((UPLOAD)) || ((DEPLOY_WEBSITE)); then
    find_remote_directories
  fi
  choose_version
  if ((UPLOAD)); then
    remote "test ! -e '$RELEASES_DIR/$VERSION'" || die "$VERSION is published already on $HOST"
  fi
  local release="$ROOT/dist/$VERSION"
  say "releasing $VERSION ($TRACK) from $(git -C "$ROOT" rev-parse --short HEAD)"
  build
  package "$release"
  if ((DEPLOY_WEBSITE)); then
    deploy_website
  fi
  if ((UPLOAD)); then
    upload "$release"
    verify
  fi
  say "done: $VERSION"
  echo "  installer  $BASE_URL/downloads/$TRACK/$VERSION/$ARCH/installer"
  echo "  manifest   $BASE_URL/downloads/$TRACK/$VERSION/$ARCH/manifest"
  echo "  trusted key $(cat "$release/image-keys")"
  echo "  files      $release"
}

main
