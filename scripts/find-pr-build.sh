#!/usr/bin/env bash
set -euo pipefail

artifact=$1
repo="repos/$GITHUB_REPOSITORY"
# Only consider the merged, same-repository PR that introduced this main commit.
head=$(gh api "$repo/commits/$GITHUB_SHA/pulls" |
    jq -r --arg sha "$GITHUB_SHA" --arg repo "$GITHUB_REPOSITORY" '
        first(.[] | select(.merged_at and .merge_commit_sha == $sha and
            .base.ref == "main" and .head.repo.full_name == $repo) | .head.sha) // empty')
[[ -n "$head" ]] || exit 0

runs=$(gh api --paginate -X GET "$repo/actions/workflows/ci.yml/runs" \
    -f event=pull_request -f status=success -f head_sha="$head" -F per_page=100 |
    jq -r --arg repo "$GITHUB_REPOSITORY" --arg head "$head" '
        .workflow_runs[] | select(.head_repository.full_name == $repo and
            .head_sha == $head and .event == "pull_request" and .conclusion == "success") | .id')
for run in $runs; do
    # The artifact name includes the tree of the actual checkout, which can
    # match main even when GitHub creates a different merge commit.
    artifacts=$(gh api --paginate -X GET "$repo/actions/runs/$run/artifacts" \
        -f name="$artifact" -F per_page=100)
    if jq -e --arg name "$artifact" '.artifacts[] | select(.name == $name and .expired == false)' \
        <<< "$artifacts" > /dev/null; then
        printf '%s\n' "$run"
        exit 0
    fi
done
