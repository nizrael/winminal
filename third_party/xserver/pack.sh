#!/bin/bash
# Makes xserver.tar.xz from the installer of VcXsrv: only what is needed to show
# windows. Needs Docker (7-Zip) and curl.
set -euo pipefail
cd "$(dirname "$0")"
version=21.1.16.1
sum=dea6c7d67d3d15b4ed45c87b63a83c88f4aceaaef5425630f0e97a0bad70d620
base=https://github.com/marchaesen/vcxsrv
tmp=$(mktemp -d); trap 'rm -r "$tmp"' EXIT
curl -sSfL -o "$tmp/setup.exe" "$base/releases/download/$version/vcxsrv-64.$version.installer.noadmin.exe"
echo "$sum  $tmp/setup.exe" | sha256sum -c
curl -sSfL -o "$tmp/COPYING" https://raw.githubusercontent.com/marchaesen/vcxsrv/master/COPYING
docker run --rm -v "$tmp:/o" debian:stable-slim sh -c "apt-get update -q && apt-get install -qy --no-install-recommends 7zip && 7z x -y -o/o/all /o/setup.exe && chown -R $(id -u):$(id -g) /o/all" >/dev/null 2>&1
mkdir "$tmp/x"
for f in vcxsrv.exe xkbcomp.exe xkbdata protocol.txt libX11.dll libxcb.dll libXau.dll libcrypto-3-x64.dll freetype.dll zlib1.dll vcruntime140.dll; do
  cp -r "$tmp/all/$f" "$tmp/x/"
done
cp "$tmp/COPYING" "$tmp/x/"; cp README.md "$tmp/x/README.txt"
tar c --sort=name --owner=0 --group=0 --mtime=2025-03-10 --format=ustar -C "$tmp/x" . | xz -9e > xserver.tar.xz
ls -l xserver.tar.xz
