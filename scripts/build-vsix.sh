#!/usr/bin/env bash
# Cross-platform VSIX packaging entrypoint (delegates to Node.js scripts/build-vsix.mjs).
#
#   node scripts/build-vsix.mjs                        # Host-native VSIX
#   node scripts/build-vsix.mjs --target linux-x64     # Platform-specific VSIX
#   VSIX_TARGET=darwin-arm64 bash scripts/build-vsix.sh
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec node "${SCRIPT_DIR}/build-vsix.mjs" "$@"
