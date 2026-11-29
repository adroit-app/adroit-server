#!/usr/bin/env bash
# Put the release build into the tarball a GitHub Release carries for this
# system, in <dist>:
#
#   package.sh <version> <dist>
#
# The tarball unpacks into one folder named as it is, holding adroit-server
# and the licences every copy carries, and, when ADROIT_WEB names the folder
# Adroit Web was built into, that build as web/, which the gateway gives to
# browsers. The release runs this with the tag's
# version; CI runs it with a placeholder, so a release is never its first run.
set -euo pipefail
version=$1
dist=$2
root=$(cd "$(dirname "$0")/.." && pwd)
target="${CARGO_TARGET_DIR:-$root/target}"

case "$(uname -s)" in
Linux) system=linux ;;
Darwin) system=macos ;;
*) echo "no release tarball for $(uname -s)" >&2 && exit 1 ;;
esac
case "$(uname -m)" in
arm64 | aarch64) arch=aarch64 ;;
*) arch=$(uname -m) ;;
esac

binary="$target/release/adroit-server"
if [ "$system" = linux ] && readelf -l "$binary" | grep -q /nix/store; then
  echo "error: adroit-server refers into /nix/store; build it without the Nix shell" >&2
  exit 1
fi

name="adroit-server_${version}_${arch}-${system}"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
folder="$stage/$name"
mkdir -p "$folder/licenses/fonts" "$dist"
cp "$binary" "$folder/"
if [ -n "${ADROIT_WEB:-}" ]; then
  [ -f "$ADROIT_WEB/index.html" ] || { echo "error: $ADROIT_WEB holds no index.html" >&2 && exit 1; }
  cp -R "$ADROIT_WEB" "$folder/web"
fi
cp "$root/LICENSE" "$folder/licenses/"
cp "$root/assets/fonts/LICENSE" "$root/assets/fonts/OFL.txt" "$folder/licenses/fonts/"
tar -C "$stage" -czf "$dist/$name.tar.gz" "$name"
echo "$dist/$name.tar.gz"
