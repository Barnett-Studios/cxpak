---
id: '0217'
title: Compile the vendored grammars in build.rs
status: PROPOSED
date: 2026-12-24
triggered_by: published crate built different grammar sources from the other install channels
loop: implementation
---

# ADR-0217: Compile the vendored grammars in build.rs

## Context

All install channels must build the same grammar sources. The Markdown and SCSS grammars carry
local changes under `vendor/`. `cargo publish` drops `[patch.crates-io]`, so wiring those copies in
as patches leaves `cargo install cxpak` building the unchanged packages from crates.io.

## Options considered

- **Option A — compile the vendored sources in cxpak's `build.rs`:** no extra crates to publish.
  cxpak takes over the compiler flags of both grammars and ships their generated sources.
- **Option B — publish the changed grammars as separate crates:** ordinary dependencies, and reusable
  by others. Adds crates that have to be named, owned and released.
- **Option C — wait for upstream releases:** no local build code, but the channels stay different for
  as long as upstream takes, and the Markdown grammar has no open issue tracker.

## Decision

Option A. `build.rs` compiles the sources for the `lang-markdown` and `lang-scss` features, and the
package carries them with their licences. The grammar hash covers their contents as well as the
`tree-sitter*` versions in `Cargo.lock`. CI builds the packaged crate outside the repository on
Linux and Windows and parses with it.

`vendor/esaxx-rs` stays a `[patch]`: it changes only the compilation of C++ that our features do
not compile.

## Consequences

### Positive
- What `cargo install` builds is checked on every change.

### Negative
- The published package is larger.
- Upgrading either grammar means copying sources and checking the flags by hand.

### Neutral
- The `lang-markdown` and `lang-scss` features keep their names.

## Revisit if

- Upstream releases contain both changes.
- A feature starts compiling the C++ in `esaxx-rs`.
