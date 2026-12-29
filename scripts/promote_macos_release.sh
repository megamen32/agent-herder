#!/usr/bin/env bash
# Publish only the already-tested native archive matching an existing Linux release.
set -euo pipefail

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# The dev tag is immutable. The current public source is its release title and
# the marker published with the Linux archive, not the tag's initial commit.
case "${TRIGGER_WORKFLOW:-}" in
  'Dev channel')
    title=$(gh release view dev --repo "$GH_REPO" --json name --jq .name)
    sha=${title#dev }
    [[ "$sha" =~ ^[0-9a-f]{40}$ && "$title" == "dev $sha" ]] || exit 0
    runs=$(gh run list --repo "$GH_REPO" --workflow macos.yml --commit "$sha" \
        --status success --limit 10 --json databaseId --jq '.[].databaseId')
    ;;
  'Release')
    sha=${TRIGGER_SHA:-}
    [[ "$sha" =~ ^[0-9a-f]{40}$ ]] || exit 0
    runs=$(gh run list --repo "$GH_REPO" --workflow macos.yml --commit "$sha" \
        --status success --limit 10 --json databaseId --jq '.[].databaseId')
    ;;
  'macOS checks') runs=${TRIGGER_RUN:-} ;;
  *) runs=${MANUAL_RUN:-} ;;
esac

for run in $runs; do
    [[ "$run" =~ ^[0-9]+$ ]] || exit 1
    # A manual input or workflow_run from a fork/PR cannot promote anything.
    info=$(gh api "repos/$GH_REPO/actions/runs/$run")
    if ! jq -e --arg repo "$GH_REPO" \
      '.name=="macOS checks" and .conclusion=="success" and
       .head_repository.full_name==$repo and
       (.event=="push" or .event=="schedule" or .event=="workflow_dispatch")' \
      <<<"$info" >/dev/null; then
        echo "Run $run does not qualify for release publication"; continue
    fi
    sha=$(jq -r .head_sha <<<"$info")
    [[ "$sha" =~ ^[0-9a-f]{40}$ ]] || exit 1
    artifacts=$(gh api "repos/$GH_REPO/actions/runs/$run/artifacts" --jq \
      '.artifacts[]|select(.expired|not)|.name')
    for target in aarch64-apple-darwin x86_64-apple-darwin; do
        name="macos-release-$target"
        grep -Fxq "$name" <<<"$artifacts" || continue
        folder="$tmp/$run-$target"
        mkdir -p "$folder"
        gh run download "$run" --repo "$GH_REPO" -n "$name" -D "$folder"
        receipt=$(python3 scripts/macos_release_receipt.py "$folder" "$sha")
        [[ $(jq -r .target <<<"$receipt") == "$target" ]] || exit 1
        tag=$(jq -r .tag <<<"$receipt")
        version=$(jq -r .version <<<"$receipt")
        archive=$(jq -r .archive <<<"$receipt")
        checksum=$(jq -r .checksum <<<"$receipt")

        release_matches() {
            local proof=$1 title
            mkdir -p "$proof"
            # Old releases without these Linux-owned markers require a
            # separately reviewed manual publication, never an inferred match.
            gh release download "$tag" --repo "$GH_REPO" --pattern SOURCE_SHA \
                --pattern VERSION -D "$proof" >/dev/null 2>&1 || return 1
            [[ $(cat "$proof/SOURCE_SHA") == "$sha" && $(cat "$proof/VERSION") == "$version" ]] || return 1
            if [[ "$tag" == dev ]]; then
                title=$(gh release view dev --repo "$GH_REPO" --json name --jq .name) || return 1
                [[ "$title" == "dev $sha" ]] || return 1
            fi
        }
        if ! release_matches "$folder/proof"; then
            echo "No matching published Linux release for $version ($sha); retaining the Actions artifact"; continue
        fi
        names=$(gh release view "$tag" --repo "$GH_REPO" --json assets --jq '.assets[].name')
        if grep -Fxq "$archive" <<<"$names" && grep -Fxq "$checksum" <<<"$names"; then
            echo "Native artifact already attached for $tag $sha $target"; continue
        fi
        if grep -Fxq "$archive" <<<"$names" || grep -Fxq "$checksum" <<<"$names"; then
            echo "Incomplete existing native artifact pair; review required"; exit 1
        fi
        if ! release_matches "$folder/proof-after"; then
            echo "Release advanced during verification, no publication"; continue
        fi
        # The source-qualified filenames remain safe even if dev advances
        # immediately after this check. Never overwrite another release asset.
        gh release upload "$tag" "$folder/$archive" "$folder/$checksum" --repo "$GH_REPO"
    done
done
