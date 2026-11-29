#!/usr/bin/env bash
# Release helpers shared by CI and the release workflow.
#
#   release.sh version   the version in Cargo.toml
#   release.sh notes     that version's CHANGELOG.md section; fails if it has none
#   release.sh state     whether crates.io and GitHub already have that version,
#                        as key=value lines; needs GITHUB_REPOSITORY and gh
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
  state)
    status="$(curl --silent --show-error --retry 3 --output /dev/null --write-out '%{http_code}' \
      --user-agent "zenmanage-rust-release (https://github.com/${GITHUB_REPOSITORY})" \
      "https://crates.io/api/v1/crates/zenmanage/${version}")"
    case "$status" in
      200) published=true ;;
      404) published=false ;;
      *)
        # Anything else means we don't know, so nothing may be published.
        echo "crates.io answered ${status}; not publishing" >&2
        exit 1
        ;;
    esac
    if gh release view "v${version}" --repo "$GITHUB_REPOSITORY" > /dev/null 2>&1; then
      released=true
    else
      released=false
    fi
    printf 'version=%s\npublished=%s\nreleased=%s\n' "$version" "$published" "$released"
    ;;
  *)
    echo "usage: $0 version|notes|state" >&2
    exit 2
    ;;
esac
