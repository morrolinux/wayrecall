#!/usr/bin/env bash
# Sets the version, commits and tags. Pushing, which publishes, is left to you.
#   dev/release/release.sh 0.3.0
set -euo pipefail
cd "$(dirname "$0")/../.."

version=${1:?usage: dev/release/release.sh X.Y.Z[-rc1]}
die() { echo "$1" >&2; exit 1; }
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]] || die "not a version: $version"
[[ -z $(git status --porcelain) ]] || die "there are changes not committed"
[[ $(git branch --show-current) == main ]] || die "not on main"
git fetch -q --tags origin main
git merge-base --is-ancestor origin/main HEAD || die "origin/main has commits that are not here"
! git rev-parse -q --verify "refs/tags/v$version" >/dev/null || die "v$version already exists"

# No cargo needed: the crates of the workspace are the ones named wayrecall*.
sed -i "/^\[workspace\.package\]/,/^\[workspace\]/ s/^version = .*/version = \"$version\"/" Cargo.toml
sed -i "/^name = \"wayrecall/{n;s/^version = .*/version = \"$version\"/}" Cargo.lock
if ! git diff --quiet; then
  git commit -q -m "Version $version" Cargo.toml Cargo.lock
fi
git tag -a "v$version" -m "Wayrecall $version"
echo "tagged v$version. To publish it: git push origin main v$version"
