#!/usr/bin/env bash
# Release helpers shared by CI and the release workflow.
#
#   release.sh version   the version in Cargo.toml
#   release.sh notes     that version's CHANGELOG.md section; fails if it has none
set -euo pipefail

cd "$(dirname "$0")/.."

version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)"
if [ -z "$version" ]; then
  echo "No version found in Cargo.toml" >&2
  exit 1
fi

case "${1:-}" in
  version)
    echo "$version"
    ;;
  notes)
    if ! awk -v heading="## [${version}] - " '
      index($0, heading) == 1 { found = 1; next }
      found && /^## / { exit }
      found { print }
      END { exit !found }
    ' CHANGELOG.md; then
      echo "CHANGELOG.md has no '## [${version}] - YYYY-MM-DD' section" >&2
      exit 1
    fi
    ;;
  *)
    echo "usage: $0 version|notes" >&2
    exit 2
    ;;
esac
