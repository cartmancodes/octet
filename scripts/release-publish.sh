#!/bin/sh
# Publishes the files in directory $2 as GitHub release $1 with gh. A tag
# with a "-" is a pre-release. If the release exists (a re-run), the files
# are added to it, and a file whose name the release already has is an
# error: a published asset is never replaced.
set -eu
tag=$1
dist=$2
repo=${GITHUB_REPOSITORY:?}
if gh release view "$tag" --repo "$repo" >/dev/null 2>&1; then
    have=$(gh release view "$tag" --repo "$repo" --json assets --jq '.assets[].name')
    for file in "$dist"/*; do
        name=${file##*/}
        if printf '%s\n' "$have" | grep -Fxq -- "$name"; then
            echo "::error::Release $tag already has an asset named $name; it is not replaced" >&2
            exit 1
        fi
    done
    gh release upload "$tag" "$dist"/* --repo "$repo"
    exit 0
fi
case $tag in
*-*) set -- --prerelease ;;
*) set -- ;;
esac
gh release create "$tag" "$dist"/* --repo "$repo" --title "Octet $tag" --generate-notes "$@"
