#!/bin/bash
# Runs all tests against a throwaway SSH server in Docker (127.0.0.1:2222).
# With --screen <dir> also drives the window and saves screenshots there.
set -euo pipefail
cd "$(dirname "$0")/.."
[ -f ~/.cargo/env ] && . ~/.cargo/env
name=winminal-test-sshd
docker build -q -t $name tests/server >/dev/null
docker run -d --rm --name $name -p 127.0.0.1:2222:22 $name >/dev/null
trap 'docker stop -t 1 $name >/dev/null' EXIT
cargo test
if [ "${1:-}" = --screen ]; then
  docker build -q -t winminal-screen tests/screen >/dev/null
  cargo build
  tests/screen/run.sh "$(realpath -m "$2")"
fi
