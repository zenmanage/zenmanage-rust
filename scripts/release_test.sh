#!/usr/bin/env bash
# Tests release.sh against a throwaway project, with curl and gh stubbed out.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

mkdir -p "$work/scripts" "$work/bin"
cp "$here/release.sh" "$work/scripts/"
printf '[package]\nname = "zenmanage"\nversion = "9.8.7"\n\n[dependencies.serde]\nversion = "1"\n' > "$work/Cargo.toml"
printf '# Changelog\n\n## [9.8.7] - 2000-01-01\n\nNewest.\n\n## [9.8.6] - 1999-01-01\n\nOlder.\n' > "$work/CHANGELOG.md"

cat > "$work/bin/curl" <<'STUB'
#!/usr/bin/env bash
case "$*" in
  *https://crates.io/api/v1/crates/zenmanage/9.8.7*) printf '%s' "$STUB_STATUS" ;;
  *) echo "unexpected curl call: $*" >&2; exit 1 ;;
esac
STUB
cat > "$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
[ "$*" = "release view v9.8.7 --repo owner/repo" ] || { echo "unexpected gh call: $*" >&2; exit 2; }
exit "$STUB_GH"
STUB
chmod +x "$work/bin/curl" "$work/bin/gh"

export PATH="$work/bin:$PATH" GITHUB_REPOSITORY=owner/repo
release="$work/scripts/release.sh"
failures=0

expect() {
  if [ "$2" != "$3" ]; then
    printf 'FAIL: %s\n  expected: %q\n  actual:   %q\n' "$1" "$2" "$3" >&2
    failures=$((failures + 1))
  fi
}

expect "version" "9.8.7" "$("$release" version)"
expect "notes stop at the previous version" $'\nNewest.' "$("$release" notes)"

expect "new version" $'version=9.8.7\npublished=false\nreleased=false' \
  "$(STUB_STATUS=404 STUB_GH=1 "$release" state)"
expect "released version" $'version=9.8.7\npublished=true\nreleased=true' \
  "$(STUB_STATUS=200 STUB_GH=0 "$release" state)"
expect "published without a release" $'version=9.8.7\npublished=true\nreleased=false' \
  "$(STUB_STATUS=200 STUB_GH=1 "$release" state)"

for status in 000 403 429 500; do
  if output="$(STUB_STATUS=$status STUB_GH=1 "$release" state 2> /dev/null)"; then
    expect "crates.io $status stops the release" "a failure" "success"
  fi
  expect "crates.io $status reports no state" "" "$output"
done

printf '# Changelog\n\n## [Unreleased]\n' > "$work/CHANGELOG.md"
if "$release" notes > /dev/null 2>&1; then
  expect "a version without notes" "a failure" "success"
fi

if [ "$failures" -ne 0 ]; then
  exit 1
fi
echo "release.sh: all checks passed"
