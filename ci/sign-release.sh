#!/usr/bin/env bash
# Usage: ci/sign-release.sh <dir> <archive>...
#
# Writes <dir>/SHA256SUMS and, per archive, a keyless cosign bundle <archive>.sigstore.json.
# Exits non-zero unless <dir> holds exactly the named archives (*.tar.gz, *.zip) and every
# bundle verifies against this repository's release workflow on a v* tag.
set -euo pipefail

[ $# -ge 2 ] || { echo "usage: $0 <dir> <archive>..." >&2; exit 2; }
cd "$1"
shift
identity="^https://github\.com/${GITHUB_REPOSITORY}/\.github/workflows/release\.yml@refs/tags/v"

for archive in "$@"; do
  [ -s "$archive" ] || { echo "::error::release archive $archive is missing or empty"; exit 1; }
done
shopt -s nullglob
found=(*.tar.gz *.zip)
[ "${#found[@]}" -eq $# ] || { echo "::error::expected $# archives, found: ${found[*]}"; exit 1; }

sha256sum "$@" > SHA256SUMS
for archive in "$@"; do
  cosign sign-blob --yes --bundle "$archive.sigstore.json" "$archive"
  cosign verify-blob --bundle "$archive.sigstore.json" \
    --certificate-identity-regexp "$identity" \
    --certificate-oidc-issuer https://token.actions.githubusercontent.com "$archive"
done
