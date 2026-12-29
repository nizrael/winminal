#!/bin/bash
# Publishes the committed version from Cargo.toml as a GitHub release.
# Usage: release.sh <file with release notes>. Needs `gh` and the signing key.
set -euo pipefail
cd "$(dirname "$0")/.."
notes=$(realpath "$1"); key=${WINMINAL_KEY:-~/.config/winminal-release/key.pem}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[ -z "$(git status --porcelain)" ] || { echo "There are uncommitted changes" >&2; exit 1; }
public=$(openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | xxd -p -c 64)
grep -q "\"$public\"" src/update.rs || { echo "The key doesn't match src/update.rs" >&2; exit 1; }
scripts/build-windows.sh
tmp=$(mktemp -d); trap 'rm -r "$tmp"' EXIT
printf 'winminal %s %s\n' "$version" "$(sha256sum dist/winminal.exe | cut -d' ' -f1)" > "$tmp/text"
openssl pkeyutl -sign -rawin -inkey "$key" -in "$tmp/text" | xxd -p -c 128 > "$tmp/winminal.exe.sig"
cp dist/winminal.exe "$tmp/"
git push origin HEAD
# Published only after both files are uploaded.
gh release create "v$version" --draft --target "$(git rev-parse HEAD)" --title "Winminal $version" --notes-file "$notes" "$tmp/winminal.exe" "$tmp/winminal.exe.sig"
gh release edit "v$version" --draft=false --latest
