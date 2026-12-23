#!/bin/sh
# Install the newest FactoryOps release on Linux (x86-64 or 64-bit ARM, including
# Raspberry Pi OS 64-bit) or on an Apple silicon Mac.
#
#   curl -fsSL https://raw.githubusercontent.com/AngelP17/factoryops-console/main/install.sh | sh
#
# Puts `factoryops` in ~/.local/bin. Set FACTORYOPS_BIN to choose another folder.
set -eu

main() {
    base=${FACTORYOPS_BASE_URL:-https://github.com/AngelP17/factoryops-console/releases/latest/download}
    bin=${FACTORYOPS_BIN:-$HOME/.local/bin}

    case "$(uname -s) $(uname -m)" in
        "Linux x86_64") target=x86_64-unknown-linux-musl ;;
        "Linux aarch64" | "Linux arm64") target=aarch64-unknown-linux-musl ;;
        "Darwin arm64") target=aarch64-apple-darwin ;;
        *) fail "no download for $(uname -s) $(uname -m). Build from source with cargo." ;;
    esac
    name=factoryops-$target.tar.gz

    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    curl -fsSL "$base/$name" -o "$work/$name" || fail "could not download $name"
    curl -fsSL "$base/SHA256SUMS" -o "$work/SHA256SUMS" || fail "could not download SHA256SUMS"

    expected=$(awk -v name="$name" '$2 == name { print $1 }' "$work/SHA256SUMS")
    if command -v sha256sum >/dev/null 2>&1; then
        actual=$(sha256sum "$work/$name" | awk '{ print $1 }')
    else
        actual=$(shasum -a 256 "$work/$name" | awk '{ print $1 }')
    fi
    [ -n "$expected" ] && [ "$expected" = "$actual" ] || fail "checksum does not match, not installing"

    tar -xzf "$work/$name" -C "$work" factoryops
    mkdir -p "$bin"
    install -m 755 "$work/factoryops" "$bin/factoryops"
    echo "Installed $("$bin/factoryops" --version) to $bin/factoryops"
    case ":$PATH:" in
        *":$bin:"*) echo "Try it: factoryops demo" ;;
        *) echo "Try it: $bin/factoryops demo   ($bin is not on your PATH)" ;;
    esac
}

fail() {
    echo "factoryops install: $1" >&2
    exit 1
}

# Run only after the whole script has arrived, so a cut download does nothing.
main
