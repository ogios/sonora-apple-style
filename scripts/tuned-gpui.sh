#!/usr/bin/env bash
# Run Cargo against the tuned renderer without changing the workspace or its lockfile.
set -euo pipefail
cd "$(dirname "$0")/.."
rev=469cee3ae1d5b6156f77a36ec01c3a60b94b6997
grep -q "^gpui = .*rev = \"$rev\"" Cargo.toml || {
    echo 'Update the renderer patch for the new GPUI revision first.' >&2
    exit 1
}
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$work/vendor/gpui"
# A locked fetch already supplies the pinned checkout for offline package builds.
source_dir=
for repo in vendor/gpui "${CARGO_HOME:-$HOME/.cargo}"/git/checkouts/gpui-*/"${rev:0:7}"; do
    if git -C "$repo" cat-file -e "$rev^{commit}" 2>/dev/null; then
        source_dir=$repo
        break
    fi
done
if [[ -z $source_dir ]]; then
    source_dir=$work/source
    git clone --no-checkout https://github.com/sonorahq/gpui "$source_dir"
fi
git -C "$source_dir" archive "$rev" | tar -x -C "$work/vendor/gpui"
git -C "$work/vendor/gpui" apply "$PWD/scripts/gpui-renderer.patch"
for dir in assets crates scripts; do
    ln -s "$PWD/$dir" "$work/$dir"
done
cp Cargo.lock "$work/"
sed -E 's|^(gpui(_platform)?) = \{ git = "[^"]+", rev = "[^"]+"|\1 = { path = "vendor/gpui/crates/\1"|' Cargo.toml > "$work/Cargo.toml"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
cargo "$1" --manifest-path "$work/Cargo.toml" "${@:2}"
