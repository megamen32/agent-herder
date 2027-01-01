#!/bin/bash
# Shared native leg: GitHub and the SSH worker compile and test the same source.
set -euo pipefail
SOURCE_SHA="$(git rev-parse HEAD)"
test "$SOURCE_SHA" = "$(git rev-parse "$EXPECTED_SHA^{commit}")"
version_tag=""
if [[ "${GITHUB_REF:-}" == refs/tags/v* ]]; then
  version_tag="$GITHUB_REF_NAME"
fi
HERDER_RELEASE_VERSION="$(python3 scripts/herder_version.py build --head "$SOURCE_SHA" --tag "$version_tag")"
export HERDER_RELEASE_VERSION
case "${1:?build or test}" in
  build)
    args=(--source-sha "$SOURCE_SHA" --target "$TARGET" --web-dir dist/web-static
      --output "$RUNNER_TEMP/macos-release-$TARGET")
    if [[ "${GITHUB_REF:-}" == refs/tags/v* ]]; then args+=(--version "$GITHUB_REF_NAME"); fi
    if [[ "$ARCHIVE" != true ]]; then args+=(--check-only); fi
    npx --no-install vite build --config vite.config.ts
    time python3 scripts/package_macos.py "${args[@]}"
    ;;
  test)
    export CARGO_PROFILE_DEV_DEBUG=0
    if [[ "$NATIVE_HERDER" == true ]]; then
      time cargo test --profile "$PROFILE" --locked --target "$TARGET" --manifest-path crates/herder/Cargo.toml --test process_supervision
    fi
    if [[ "$NATIVE_WATCH" == true ]]; then
      time cargo test --profile "$PROFILE" --locked --target "$TARGET" --manifest-path crates/load-watch/Cargo.toml
    fi
    ;;
  *) exit 2 ;;
esac
