#!/bin/sh
# Run install.sh against a pretend release built from this checkout.
set -eu
cd "$(dirname "$0")/.."
[ -x target/release/factoryops ] || cargo build --release --locked

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
case "$(uname -s) $(uname -m)" in
    "Linux x86_64") name=factoryops-x86_64-unknown-linux-musl.tar.gz ;;
    "Linux aarch64") name=factoryops-aarch64-unknown-linux-musl.tar.gz ;;
    "Darwin arm64") name=factoryops-aarch64-apple-darwin.tar.gz ;;
    *) echo "install test skipped on this platform"; exit 0 ;;
esac
tar -czf "$work/$name" -C target/release factoryops
if command -v sha256sum >/dev/null 2>&1; then
    (cd "$work" && sha256sum "$name" >SHA256SUMS)
else
    (cd "$work" && shasum -a 256 "$name" >SHA256SUMS)
fi

FACTORYOPS_BASE_URL="file://$work" FACTORYOPS_BIN="$work/bin" sh install.sh
"$work/bin/factoryops" --version >/dev/null

echo tampered >>"$work/$name"
if FACTORYOPS_BASE_URL="file://$work" FACTORYOPS_BIN="$work/bad" sh install.sh 2>/dev/null; then
    echo "FAIL: installed a file that did not match its checksum" >&2
    exit 1
fi
[ ! -e "$work/bad/factoryops" ]
echo "PASS: installs a good download and refuses a changed one"
