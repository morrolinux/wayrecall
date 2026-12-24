#!/usr/bin/env bash
# Installs a tarball in a folder of its own and sees that its programs start.
#   dev/release/smoke.sh dist/wayrecall-0.3.0-linux-x86_64.tar.gz
set -euo pipefail
tarball=$(realpath "$1"); name=$(basename "$tarball" .tar.gz)
version=${name#wayrecall-}; version=${version%-linux-*}
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
export HOME=$work/home; mkdir -p "$HOME"; unset BINDIR XDG_DATA_HOME
tar -C "$work" -xf "$tarball"
for f in README.md MANUAL.md LICENSE THIRD-PARTY-LICENSES.txt; do test -s "$work/$name/$f"; done
"$work/$name/install.sh"
said=$("$HOME/.local/bin/wayrecall" --version)
[[ $said == "wayrecall $version" ]] || { echo "the program says '$said', the tarball $version" >&2; exit 1; }
"$HOME/.local/bin/wayrecall-app" --help >/dev/null
test -s "$HOME/.local/share/applications/io.github.morrolinux.wayrecall.app.desktop"
echo "ok: $said"
