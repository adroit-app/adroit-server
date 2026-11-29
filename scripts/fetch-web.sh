#!/usr/bin/env bash
# Fetch the Adroit Web release assets/web/RELEASE pins into <dir>, check it
# against the checksum the release attaches, and print the folder holding the
# page; print nothing when no release is pinned.
#
#   fetch-web.sh <dir>
set -euo pipefail
dir=$1
root=$(cd "$(dirname "$0")/.." && pwd)
tag=$(tr -d '[:space:]' < "$root/assets/web/RELEASE")
[ -n "$tag" ] || exit 0

name="adroit-web-$tag.tar.gz"
# ADROIT_WEB_BASE stands in for the release's download URL, as a test does.
base="${ADROIT_WEB_BASE:-https://github.com/adroit-app/adroit-web-client/releases/download/$tag}"
mkdir -p "$dir"
curl -fsSL -o "$dir/$name" "$base/$name"
curl -fsSL -o "$dir/$name.sha256" "$base/$name.sha256"
expected=$(cut -d' ' -f1 < "$dir/$name.sha256")
if command -v sha256sum > /dev/null; then
  actual=$(sha256sum "$dir/$name" | cut -d' ' -f1)
else
  actual=$(shasum -a 256 "$dir/$name" | cut -d' ' -f1)
fi
if [ "$expected" != "$actual" ]; then
  echo "error: $name does not match its checksum" >&2
  exit 1
fi
tar -xzf "$dir/$name" -C "$dir"
[ -f "$dir/adroit-web/index.html" ] || { echo "error: $name holds no adroit-web/index.html" >&2 && exit 1; }
echo "$dir/adroit-web"
