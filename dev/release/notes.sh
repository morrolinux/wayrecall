#!/usr/bin/env bash
# The notes of a release: the commits since the tag before it.
#   dev/release/notes.sh v0.3.0
set -euo pipefail
tag=$1 repo=https://github.com/${GITHUB_REPOSITORY:-morrolinux/wayrecall}
# A final release covers its candidates too.
skip=(); [[ $tag == *-* ]] || skip=(--exclude '*-*')
if before=$(git describe --tags --abbrev=0 --match 'v*' "${skip[@]}" "$tag^" 2>/dev/null); then
  echo "## Changes"
  echo
  git log --reverse --no-merges --format='- %s (%h)' "$before..$tag" | grep -vE '^- Version [0-9]' || true
  echo
  echo "**All the changes**: $repo/compare/$before...$tag"
else
  echo "The first release."
fi
cat <<END

## Install, or update

\`\`\`sh
tar xf wayrecall-${tag#v}-linux-x86_64.tar.gz
wayrecall-${tag#v}-linux-x86_64/install.sh
\`\`\`

For x86_64, with glibc 2.39 or later. To check that it was built here: \`gh attestation verify wayrecall-${tag#v}-linux-x86_64.tar.gz --repo ${GITHUB_REPOSITORY:-morrolinux/wayrecall}\`
END
