#!/usr/bin/env bash
# Update the vendored api.proto to Modal's current one.
set -euo pipefail

dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/packages/proto/proto"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
git clone --quiet --depth 1 https://github.com/modal-labs/modal-client "$tmp/modal-client"
cp "$tmp/modal-client/modal_proto/api.proto" "$tmp/modal-client/LICENSE" "$dir/"
sed -nE 's/^__version__ = "(.*)"$/\1/p' "$tmp/modal-client/py/modal_version/__init__.py" >"$dir/VERSION"
echo "api.proto is at modal-client $(cat "$dir/VERSION")"
