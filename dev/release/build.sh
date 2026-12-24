#!/usr/bin/env bash
# Builds the release tarball in dist/, on the system it runs on: run it on
# Ubuntu 24.04 (dev/release/Containerfile, or the GitHub workflow), not on
# the host, or the binaries need the host's glibc.
#
# OpenSSL comes in through SQLCipher (vendored) and libstdc++ through ONNX
# Runtime (linked statically here), so what the binaries need from the system
# is only what a Wayland session has anyway; the check below keeps it so.
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
cd "$root"

max_glibc=2.39
version=${VERSION:-$(sed -n '/^\[workspace\.package\]/,/^\[workspace\]/ s/^version = "\(.*\)"/\1/p' Cargo.toml)}
arch=$(uname -m)
name=wayrecall-$version-linux-$arch
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$root/target/dist}

# ort-sys links the C++ standard library as it is told by ORT_CXX_STDLIB.
export ORT_CXX_STDLIB=static:-bundle=stdc++
export RUSTFLAGS="${RUSTFLAGS:-} -L native=$(dirname "$(g++ -print-file-name=libstdc++.a)")"

# TEST=1 first runs the tests of what links native code (SQLCipher with its
# OpenSSL, ONNX Runtime with its libstdc++), built the same way.
if [[ ${TEST:-} == 1 ]]; then
  cargo test --release --locked -p wayrecall-core -p wayrecall-index -p wayrecall-ocr
fi
cargo build --release --locked -p wayrecall -p wayrecall-app

bins=(wayrecall wayrecall-app)
allowed='^(libc|libm|libgcc_s|ld-linux-[a-z0-9_-]+|libz|libpipewire-0\.3|libasound)\.so'
fail=0
for b in "${bins[@]}"; do
  f=$CARGO_TARGET_DIR/release/$b
  while read -r lib; do
    if ! [[ $lib =~ $allowed ]]; then
      echo "$b needs $lib, which is not on the list of system libraries" >&2
      fail=1
    fi
  done < <(readelf -d "$f" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p')
  newest=$(objdump -T "$f" | grep -oE 'GLIBC_[0-9]+(\.[0-9]+)+' | sed 's/GLIBC_//' | sort -Vu | tail -1)
  if [[ $(printf '%s\n%s\n' "$newest" "$max_glibc" | sort -V | tail -1) != "$max_glibc" ]]; then
    echo "$b needs glibc $newest, more than $max_glibc" >&2
    fail=1
  fi
  echo "$b: glibc $newest; needs $(readelf -d "$f" | sed -n 's/.*(NEEDED).*\[\(.*\)\]/\1/p' | tr '\n' ' ')"
done
((fail == 0)) || exit 1

stage=$root/dist/$name
rm -rf "$stage" && mkdir -p "$stage"
for b in "${bins[@]}"; do
  install -m 755 "$CARGO_TARGET_DIR/release/$b" "$stage/$b"
  strip "$stage/$b"
done
install -m 755 dev/release/install.sh "$stage/install.sh"
install -m 644 dev/release/io.github.morrolinux.wayrecall.app.desktop "$stage/"
install -m 644 README.md LICENSE docs/MANUAL.md "$stage/"
python3 dev/release/licenses.py "$stage/THIRD-PARTY-LICENSES.txt"
tar -C "$root/dist" -czf "$root/dist/$name.tar.gz" "$name"
(cd "$root/dist" && sha256sum "$name.tar.gz" > "$name.tar.gz.sha256")
echo "dist/$name.tar.gz"
