#!/usr/bin/env bash
set -euo pipefail

base=$(jq -er '.pull_request.base.sha' "$GITHUB_EVENT_PATH")
head=$(jq -er '.pull_request.head.sha' "$GITHUB_EVENT_PATH")
body=$(jq -r '.pull_request.body // ""' "$GITHUB_EVENT_PATH")

# Read the entire PR range, including merge commits, while excluding base history.
messages=$(git log --format=%B "${base}..${head}" --)
pattern='co-authored-by|generated[[:space:]]+with'
failed=0

if grep -qiE "$pattern" <<< "$messages"; then
  echo '::error::Remove attribution trailers and generation footers from PR commits.'
  failed=1
fi
if grep -qiE "$pattern" <<< "$body"; then
  echo '::error::Remove attribution trailers and generation footers from the PR description.'
  failed=1
fi

exit "$failed"
