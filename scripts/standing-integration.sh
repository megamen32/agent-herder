#!/usr/bin/env bash
# Build the joined commit locally; only the hosted preflight may admit it to integration.
set -euo pipefail

repo=$1; shift
stage=integration-preflight
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cd "$scratch"
git init -q
git config user.name merge-green
git config user.email merge-green@users.noreply.github.com
git config credential.helper ''
git config --add credential.helper '!gh auth git-credential'
git remote add origin "https://github.com/$repo.git"
# One snapshot. Fetch only the queue refs and the explicitly selected PR heads.
refs=$(git ls-remote --heads origin main integration "$stage")
ref() { awk -v ref="refs/heads/$1" '$2 == ref { print $1 }' <<<"$refs"; }
main=$(ref main); integration=$(ref integration); preflight=$(ref "$stage")
test -n "$main"
notes=() conflicts=() failures=()
complete=false

report() {
  jq -n --argjson complete "$complete" '$ARGS.positional | {complete: $complete, notes: map(select(startswith("note:"))|.[5:]),
    conflicts: map(select(startswith("conflict:"))|.[9:]|tonumber),
    failures: map(select(startswith("failure:"))|.[8:]|fromjson)}' --args \
    "${notes[@]}" "${conflicts[@]}" "${failures[@]}"
}

ancestor() { git merge-base --is-ancestor "$1" "$2"; }

if (( $# == 0 )) && [[ -z $integration && -z $preflight ]]; then
  complete=true
  report; exit 0
fi
git config remote.origin.promisor true
git config remote.origin.partialCloneFilter blob:none
mapfile -t heads < <(awk '{ print $2 }' <<<"$refs")
git fetch -q --no-tags --filter=blob:none origin "${heads[@]}"
if (( $# == 0 )) && { [[ -z $integration ]] || ancestor "$integration" "$main"; } &&
  { [[ -z $preflight ]] || ancestor "$preflight" "$main"; }; then
  complete=true
  report; exit 0
fi

# Never overwrite another writer. This command can be retried after a lost response: first read the receipt.
publish() {
  local tip=$1 branch=$2 expected=${3:-} actual
  actual=$(git ls-remote origin "refs/heads/$branch" | cut -f1)
  if [[ $actual == "$tip" ]]; then return 0; fi
  if [[ $actual != "$expected" ]]; then return 1; fi
  # The lease checks the exact object even in the race before the server sees the push.
  # The explicit ancestry check makes all updates fast-forwards.
  [[ -z $expected ]] || ancestor "$expected" "$tip" || return 1
  if git push --force-with-lease="refs/heads/$branch:$expected" origin "$tip:refs/heads/$branch" >&2; then
    return 0
  fi
  actual=$(git ls-remote origin "refs/heads/$branch" | cut -f1)
  [[ $actual == "$tip" ]]
}

# The file is an append-only ledger. Two branches may append to the same last line.
ledger=crates/herder/workflows/history.sha256
join() {
  if git merge -q --no-ff --no-commit "$1" >&2; then
    git commit -qm "$2"
    return
  fi
  if [[ $(git diff --name-only --diff-filter=U) == "$ledger" ]]; then
    { git show ":2:$ledger"; git show ":3:$ledger"; } | awk '!seen[$0]++' > "$ledger"
    git add -- "$ledger"
    git commit -qm "$2"
    return
  fi
  git merge --abort >&2
  return 1
}

remember_workflows() {
  local source hash
  [[ -f $ledger ]] || return 0
  for source in crates/herder/workflows/*.ts; do
    hash=$(sha256sum "$source" | cut -d' ' -f1)
    if ! grep -q "^$hash " "$ledger"; then
      printf '%s %s\n' "$hash" "$(basename "$source" .ts)" >> "$ledger"
    fi
  done
  git add -- "$ledger"
  git diff --cached --quiet || git commit -qm "Record joined workflow sources"
}

# A successful run must belong to this repo, this workflow, this event and this exact head.
run_of() {
  gh api "repos/$repo/actions/workflows/fleet-session.yml/runs?branch=$1&event=push&head_sha=$2&per_page=1" \
    | jq -c --arg repo "$repo" --arg branch "$1" --arg head "$2" '
      .workflow_runs[0] | select(.head_repository.full_name == $repo and .head_branch == $branch
        and .head_sha == $head and .event == "push")'
}

conclusion() { jq -r '.conclusion // "pending"' <<<"${1:-null}"; }

rejected() {
  case $(conclusion "$3") in
    failure|timed_out|action_required|startup_failure)
      failures+=("failure:$(jq -c --arg branch "$1" --arg sha "$2" '{branch:$branch,sha:$sha,url:.html_url}' <<<"$3")")
      ;;
  esac
}

sync_promotion() {
  local current id members body old
  current=$(gh api --method GET "repos/$repo/pulls" -f state=open -f base=main -f head="${repo%/*}:integration") || return 1
  id=$(jq -r '.[0].number // empty' <<<"$current")
  members=$(git log --first-parent --format=%s "$main..$integration" |
    sed -nE 's/^Join #([0-9]+)$/#\1/p' | sort -un -k1.2 | paste -sd, - | sed 's/,/, /g')
  if [[ -z $id ]]; then
    body=$(printf '%s\n\n%s\n\nJoins: %s' \
      'Requested: item agent-herder/standing-integration-branch, filed by claude-auto-merge ([project thread](https://claude.ai/code/project/chan_014JADyr4bYBVmxFEcaAgG3g)).' \
      'This PR is promoted automatically from checked integration, preserving the commits of its members.' "$members")
    gh api "repos/$repo/pulls" -f base=main -f head=integration -f title="Promote integration" -f body="$body" --silent || return 1
  else
    old=$(jq -r '.[0].body // ""' <<<"$current")
    body=$(sed -E '/^Joins:/Id' <<<"$old")
    body=$(printf '%s\n\nJoins: %s' "$body" "$members" | sed -z 's/\n\{3,\}/\n\n/g')
    if [[ $body != "$old" ]]; then
      gh api -X PATCH "repos/$repo/pulls/$id" -f body="$body" --silent || return 1
    fi
    if jq -e '.[0] | .draft or ([.title, (.labels[].name)] | join("\n") |
      test("\\b(do[ -]not|don.t|no)[ -]?merge\\b|\\bwip\\b|\\bhold\\b|не (сливать|вливать|мерж)"; "i"))
      or ((.body // "") | test("^[ >*_#-]*(do not|don.t) merge\\b"; "im"))' <<<"$current" >/dev/null; then
      return 1
    fi
  fi
  return 0
}

promotion_allowed=false
if [[ -n $integration ]] && ! ancestor "$integration" "$main"; then
  if sync_promotion; then promotion_allowed=true; fi
fi

start=${integration:-$main}
if ancestor "$start" "$main"; then start=$main; fi
if [[ -n $preflight ]] && ! ancestor "$preflight" "$start"; then start=$preflight; fi
git checkout -q --detach "$start"
# No need to keep moving the empty queue behind main. Do catch main up whenever there is work.
if (( $# )) || { [[ -n $integration ]] && ! ancestor "$integration" "$main"; } ||
  { [[ -n $preflight ]] && ! ancestor "$preflight" "$main"; }; then
  for next in "${integration:-$main}" "$main"; do
    if ! ancestor "$next" HEAD && ! join "$next" "Bring the current queue base forward"; then
      notes+=("note:resolve the base conflict on $stage without dropping any queued commits")
      report; exit 0
    fi
  done
  for pr in "$@"; do
    number=${pr%%:*}; sha=${pr#*:}
    if [[ ! $number =~ ^[0-9]+$ || ! $sha =~ ^[0-9a-f]{40}$ ]]; then exit 2; fi
    git fetch -q --no-tags origin "refs/pull/$number/head"
    if [[ $(git rev-parse FETCH_HEAD) != "$sha" ]] || ancestor "$sha" HEAD; then continue; fi
    if ! join "$sha" "Join #$number"; then conflicts+=("conflict:$number"); fi
  done
  remember_workflows
  joined=$(git rev-parse HEAD)
  if [[ $joined != "$preflight" ]] && ! ancestor "$joined" "${integration:-$main}"; then
    if publish "$joined" "$stage" "$preflight"; then
      notes+=("note:staged $joined for the joined build and unit tests")
    else
      notes+=("note:staging moved; reconcile on the next look")
    fi
    report; exit 0
  fi
fi

if [[ -n $preflight ]] && ! ancestor "$preflight" "${integration:-$main}"; then
  check=$(run_of "$stage" "$preflight")
  if [[ $(conclusion "$check") == success ]] && ancestor "$main" "$preflight"; then
    if publish "$preflight" integration "$integration"; then
      integration=$preflight
      sync_promotion || true
      notes+=("note:preflight passed, checking integration $integration")
    else
      notes+=("note:integration moved; reconcile on the next look")
    fi
    report; exit 0
  fi
  rejected "$stage" "$preflight" "$check"
  notes+=("note:preflight $(conclusion "$check") for $preflight")
fi

if [[ $promotion_allowed == true ]] && ancestor "$main" "$integration"; then
  check=$(run_of integration "$integration")
  rejected integration "$integration" "$check"
  if [[ $(conclusion "$check") == success ]]; then
    # The result has exactly the checked tree and retains both parents. A moving main
    # rejects the push rather than silently merging the checked head into a different tree.
    tip=$(git commit-tree "$integration^{tree}" -p "$main" -p "$integration" -m 'Promote checked integration')
    if [[ $(git ls-remote origin refs/heads/integration | cut -f1) == "$integration" ]] &&
      publish "$tip" main "$main"; then
      notes+=("note:promoted checked $integration to main as $tip")
    else
      notes+=("note:queue refs moved or GitHub refused promotion; main was not advanced by this attempt")
    fi
  else
    notes+=("note:full check $(conclusion "$check") for integration $integration")
  fi
fi
complete=true
report
