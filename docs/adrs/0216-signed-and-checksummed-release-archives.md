---
id: '0216'
title: Signed and checksummed release archives
status: ACCEPTED
date: 2026-12-23
triggered_by: Barnett-Studios/.github#25
loop: planning
---

# ADR-0216: Signed and checksummed release archives

## Context

A GitHub Release carries the binaries that users download and run. They need a way to detect a
corrupted download and a substituted one. A checksum published beside a file answers only the first:
whoever can replace the file can replace the checksum. How users verify a download is part of the
distribution contract, so it is a choice rather than an implementation detail.

## Options considered

- **Option A — one keyless cosign bundle per archive, plus `SHA256SUMS`:** a user downloads two files
  and runs one command. Costs one extra release asset and one transparency-log entry per archive.
- **Option B — sign `SHA256SUMS` only:** one signature and fewer assets, but a user downloads three
  files and runs two commands, and skipping the second leaves the archive unchecked.
- **Option C — checksums only:** nothing to install for the user, but no provenance.

## Decision

Option A. The release job signs each archive with keyless cosign, verifies each bundle against this
repository's release workflow identity, and uploads nothing unless every archive passes.
`SHA256SUMS` is unsigned and serves as an integrity check only.

The crate and the container image are published only after the release job succeeds, so a version whose
archives cannot be signed ships nowhere. A failed job is retried with "Re-run failed jobs".

## Consequences

### Positive
- A download is verifiable with one command, without a long-lived signing key.

### Negative
- A release depends on the Sigstore services being reachable at tag time.
- Verification needs cosign 3.

### Neutral
- Archive names are unchanged. The Homebrew formula hashes the build artifacts as before.

## Revisit if

- The number of release targets makes per-archive assets hard to navigate.
- GitHub's own artifact attestations become the expected way to verify a download.
