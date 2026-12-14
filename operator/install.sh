#!/bin/sh
# Install an adjacent release archive or an explicitly selected GitHub release.
set -eu
umask 077
die() { printf '%s\n' "$*" >&2; exit 1; }
case $(uname -s) in
  Darwin) os=apple-darwin ;;
  Linux) os=unknown-linux-gnu ;;
  *) die "Use this installer on macOS or Linux." ;;
esac
case $(uname -m) in
  arm64|aarch64) arch=aarch64 ;;
  x86_64|amd64) arch=x86_64 ;;
  *) die "Unsupported processor." ;;
esac
dest=${NPN_INSTALL_DIR:-"$HOME/.local/bin"}
if [ "$(id -u)" = 0 ]; then dest=${NPN_INSTALL_DIR:-/usr/local/bin}; fi
mkdir -p "$dest"
work=$(mktemp -d "$dest/.npn-install.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' INT TERM
archive=npn-$arch-$os.tar.gz
source_dir=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
if [ -n "${NPN_REPO:-}${NPN_VERSION:-}" ]; then
  version=${NPN_VERSION:-latest}
  case "$version" in
    latest) release=latest/download ;;
    *) release=download/v${version#v} ;;
  esac
  for file in "$archive" SHA256SUMS.txt; do
    curl -fsSL --proto '=https' --retry 2 -o "$work/$file" \
      "https://github.com/${NPN_REPO:-bropump/npn-operator}/releases/$release/$file"
  done
  source_dir=$work
fi
[ -f "$source_dir/$archive" ] || die "Keep this installer beside $archive and SHA256SUMS.txt."
expected=${NPN_SHA256:-$(awk -v f="$archive" '$2==f || $2=="*"f {print $1}' "$source_dir/SHA256SUMS.txt")}
cp "$source_dir/$archive" "$work/verified.tar.gz"
if command -v shasum >/dev/null; then sum=$(shasum -a 256 "$work/verified.tar.gz"); else sum=$(sha256sum "$work/verified.tar.gz"); fi
[ "${sum%% *}" = "$expected" ] || die "Checksum mismatch. Existing installation unchanged."
# Extract named files to stdout only. Never unpack arbitrary paths or links.
extract() { tar -xOzf "$work/verified.tar.gz" "$1" >"$work/$1" && test -s "$work/$1"; }
extract npn || die "The archive does not contain npn."
policy=app.neiropay.npn-operator.policy
if [ "$os" = unknown-linux-gnu ]; then
  extract "$policy" || die "Linux package is missing the wallet authorization policy."
  dir="${XDG_DATA_HOME:-$HOME/.local/share}/npn-operator"
  if [ "$(id -u)" = 0 ]; then dir=/usr/share/polkit-1/actions; fi
  mkdir -p "$dir"
  install -m 0644 "$work/$policy" "$dir/$policy"
  if [ "$(id -u)" != 0 ]; then printf 'Desktop wallet approval requires sudo install -m 0644 "%s" /usr/share/polkit-1/actions/\n' "$dir/$policy"; fi
fi
[ ! -d "$dest/npn" ] || die "A directory occupies $dest/npn."
chmod 755 "$work/npn"
mv -f "$work/npn" "$dest/npn"
printf 'Installed NPN. Run "%s/npn" to start.\n' "$dest"
