#!/usr/bin/env bats

setup() {
    SCRIPT_DIR="$(cd "$(dirname "$BATS_TEST_FILENAME")" && pwd)"
    ENSURE_CXPAK="${SCRIPT_DIR}/../lib/ensure-cxpak"
    TEST_TMP="$(mktemp -d)"
    # Fixtures are derived from the script's own REQUIRED_VERSION so a release bump
    # can't silently turn "newer"/"older" fixtures into the wrong side of the pin.
    REQ="$(sed -n 's/^REQUIRED_VERSION="\(.*\)"$/\1/p' "${ENSURE_CXPAK}")"
    IFS=. read -r MAJ MIN PAT <<< "${REQ}"
    NEWER_PATCH="${MAJ}.${MIN}.$((PAT + 1))"
    NEWER_MINOR="${MAJ}.$((MIN + 1)).0"
    if [ "${PAT}" -gt 0 ]; then OLDER="${MAJ}.${MIN}.$((PAT - 1))"
    elif [ "${MIN}" -gt 0 ]; then OLDER="${MAJ}.$((MIN - 1)).0"
    else OLDER="$((MAJ - 1)).0.0"; fi
}

# Write a fake cxpak at $1 that reports version $2.
fake_cxpak() {
    mkdir -p "$(dirname "$1")"
    printf '#!/bin/sh\necho "cxpak %s"\n' "$2" > "$1"
    chmod +x "$1"
}

teardown() {
    rm -rf "${TEST_TMP}"
}

@test "returns path when cxpak is on PATH" {
    fake_cxpak "${TEST_TMP}/bin/cxpak" "${REQ}"

    PATH="${TEST_TMP}/bin:${PATH}" run "${ENSURE_CXPAK}"
    [ "$status" -eq 0 ]
    [[ "$output" == *"/cxpak" ]]
}

@test "accepts a newer patch version within the same major" {
    fake_cxpak "${TEST_TMP}/bin/cxpak" "${NEWER_PATCH}"

    # No brew on PATH: isolates the PATH-resolution comparison from the
    # auto-install fallback, per the #119 repro.
    PATH="${TEST_TMP}/bin:/usr/bin:/bin" run "${ENSURE_CXPAK}"
    [ "$status" -eq 0 ]
    [[ "$output" == *"${TEST_TMP}/bin/cxpak"* ]]
}

@test "accepts a newer minor version within the same major" {
    fake_cxpak "${TEST_TMP}/bin/cxpak" "${NEWER_MINOR}"

    PATH="${TEST_TMP}/bin:/usr/bin:/bin" run "${ENSURE_CXPAK}"
    [ "$status" -eq 0 ]
    [[ "$output" == *"${TEST_TMP}/bin/cxpak"* ]]
}

@test "rejects an older patch version within the same major" {
    fake_cxpak "${TEST_TMP}/bin/cxpak" "${OLDER}"

    PATH="${TEST_TMP}/bin:/usr/bin:/bin" run "${ENSURE_CXPAK}"
    [ "$status" -ne 0 ]
    [[ "$output" == *"not found"* ]]
}

@test "rejects a newer major version" {
    mkdir -p "${TEST_TMP}/bin"
    cat > "${TEST_TMP}/bin/cxpak" << 'SH'
#!/bin/sh
echo "cxpak 4.0.0"
SH
    chmod +x "${TEST_TMP}/bin/cxpak"

    PATH="${TEST_TMP}/bin:/usr/bin:/bin" run "${ENSURE_CXPAK}"
    [ "$status" -ne 0 ]
    [[ "$output" == *"not found"* ]]
}

@test "rejects an older major version" {
    mkdir -p "${TEST_TMP}/bin"
    cat > "${TEST_TMP}/bin/cxpak" << 'SH'
#!/bin/sh
echo "cxpak 2.9.9"
SH
    chmod +x "${TEST_TMP}/bin/cxpak"

    PATH="${TEST_TMP}/bin:/usr/bin:/bin" run "${ENSURE_CXPAK}"
    [ "$status" -ne 0 ]
    [[ "$output" == *"not found"* ]]
}

@test "rejects a missing binary exactly as before" {
    PATH="/usr/bin:/bin" run "${ENSURE_CXPAK}"
    [ "$status" -ne 0 ]
    [[ "$output" == *"not found"* ]]
}

@test "rejects a pre-release that is not an exact match" {
    fake_cxpak "${TEST_TMP}/bin/cxpak" "${REQ}-rc.1"

    # REQUIRED_VERSION is a plain release, not its "-rc.1" pre-release
    # pre-release string, so caret-range matching must not apply here —
    # only an exact string match would qualify, per Cargo's own
    # pre-release rule.
    PATH="${TEST_TMP}/bin:/usr/bin:/bin" run "${ENSURE_CXPAK}"
    [ "$status" -ne 0 ]
    [[ "$output" == *"not found"* ]]
}

@test "rejects a pre-release of a different minor, caret range notwithstanding" {
    fake_cxpak "${TEST_TMP}/bin/cxpak" "${NEWER_MINOR}-rc.1"

    PATH="${TEST_TMP}/bin:/usr/bin:/bin" run "${ENSURE_CXPAK}"
    [ "$status" -ne 0 ]
    [[ "$output" == *"not found"* ]]
}

@test "rejects a version string missing its patch component" {
    fake_cxpak "${TEST_TMP}/bin/cxpak" "${MAJ}.$((MIN + 1))"

    PATH="${TEST_TMP}/bin:/usr/bin:/bin" run "${ENSURE_CXPAK}"
    [ "$status" -ne 0 ]
    [[ "$output" == *"not found"* ]]
}

# A brew that treats Barnett-Studios/tap as untrusted, as Homebrew does by default
# from 6.0.0: a short name is refused, a full name is installed. Only `upgrade`
# replaces an installed version. $1 is the version already installed, empty for none.
fake_brew() {
    mkdir -p "${TEST_TMP}/bin" "${TEST_TMP}/prefix/bin"
    if [ -n "$1" ]; then fake_cxpak "${TEST_TMP}/prefix/bin/cxpak" "$1"; fi
    cat > "${TEST_TMP}/bin/brew" << SH
#!/bin/sh
cxpak="${TEST_TMP}/prefix/bin/cxpak"
case "\$1" in
    --prefix) echo "${TEST_TMP}/prefix"; exit 0 ;;
    install | upgrade) ;;
    *) exit 0 ;;
esac
[ "\$2" = "Barnett-Studios/tap/cxpak" ] || { echo "Error: untrusted tap" >&2; exit 1; }
[ "\$1" = install ] || [ -x "\$cxpak" ] || { echo "Error: not installed" >&2; exit 1; }
[ "\$1" = upgrade ] || [ ! -x "\$cxpak" ] || exit 0
printf '#!/bin/sh\necho "cxpak %s"\n' "${REQ}" > "\$cxpak"
chmod +x "\$cxpak"
SH
    chmod +x "${TEST_TMP}/bin/brew"
}

@test "installs through brew when the tap is not trusted" {
    fake_brew ""

    PATH="${TEST_TMP}/bin:/usr/bin:/bin" run "${ENSURE_CXPAK}"
    [ "$status" -eq 0 ]
    [[ "$output" == *"${TEST_TMP}/prefix/bin/cxpak"* ]]
}

@test "upgrades an old brew install when the tap is not trusted" {
    fake_brew "${OLDER}"

    PATH="${TEST_TMP}/bin:/usr/bin:/bin" run "${ENSURE_CXPAK}"
    [ "$status" -eq 0 ]
    [[ "$output" == *"${TEST_TMP}/prefix/bin/cxpak"* ]]
}

@test "prefers the PATH binary over the brew one" {
    fake_brew "${REQ}"
    fake_cxpak "${TEST_TMP}/bin/cxpak" "${REQ}"

    PATH="${TEST_TMP}/bin:/usr/bin:/bin" run "${ENSURE_CXPAK}"
    [ "$status" -eq 0 ]
    [ "$output" = "${TEST_TMP}/bin/cxpak" ]
}

@test "uses the brew binary when an older one shadows it on PATH" {
    fake_brew "${REQ}"
    fake_cxpak "${TEST_TMP}/bin/cxpak" "${OLDER}"

    PATH="${TEST_TMP}/bin:/usr/bin:/bin" run "${ENSURE_CXPAK}"
    [ "$status" -eq 0 ]
    [ "$output" = "${TEST_TMP}/prefix/bin/cxpak" ]
}
