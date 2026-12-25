#!/usr/bin/env bash
#
# All install channels build the same grammar sources. This builds the crate as
# `cargo install` receives it, outside the repository, and parses with it.
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

cd "$repo"
rm -f target/packaged/package/*.crate
cargo package --no-verify --allow-dirty --target-dir target/packaged
mkdir "$work/crate" "$work/fixture"
tar -xzf - -C "$work/crate" --strip-components=1 <target/packaged/package/cxpak-*.crate
for internal in plans specs; do
    if [ -e "$work/crate/$internal" ]; then
        echo "the package contains the working documents in $internal/" >&2
        exit 1
    fi
done

cd "$work/crate"
cargo build --no-default-features --features lang-markdown,lang-scss \
    --target-dir "$repo/target/packaged"

cd "$work/fixture"
{
    echo "# nested-heading"
    echo
    for depth in $(seq 0 59); do
        printf '%*s- level %s\n' $((depth * 2)) '' "$depth"
    done
} >nested.md
{
    printf '# delimiter-heading\n\n['
    for n in $(seq 0 499); do
        printf 'line %s\n' "$n"
    done
    printf '](x://y)\n'
} >delimiters.md
printf '@mixin packaged-mixin {\n  color: red;\n}\n' >style.scss
git init -q .

if ! output=$("$repo/target/packaged/debug/cxpak" overview --tokens 50k --format markdown .); then
    echo "packaged build failed to parse the fixtures" >&2
    exit 1
fi
for symbol in nested-heading delimiter-heading packaged-mixin; do
    if ! grep -q -- "$symbol" <<<"$output"; then
        echo "packaged build did not report $symbol" >&2
        exit 1
    fi
done
echo "packaged build parsed the Markdown and SCSS fixtures"
