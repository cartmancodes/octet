#!/bin/sh
# Fails unless tag $1 (vX.Y.Z[-pre]) names the version in Cargo manifest $2
# and the commit the tag points at is on origin/master. The checkout needs
# the whole history and origin/master (actions/checkout with fetch-depth: 0):
# without them the check fails, never passes.
set -eu
tag=$1
manifest=$2
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$manifest" | head -n 1)
if [ "${tag#v}" != "$version" ]; then
    echo "::error::Tag $tag does not match $manifest version $version" >&2
    exit 1
fi
if ! commit=$(git rev-parse --verify --quiet "refs/tags/$tag^{commit}"); then
    echo "::error::Tag $tag is not a tag in this checkout" >&2
    exit 1
fi
if ! git rev-parse --verify --quiet refs/remotes/origin/master >/dev/null; then
    echo "::error::origin/master is not in this checkout, so $tag cannot be checked against it" >&2
    exit 1
fi
if ! git merge-base --is-ancestor "$commit" refs/remotes/origin/master; then
    echo "::error::Tag $tag points at $commit, which is not on origin/master" >&2
    exit 1
fi
echo "Tag $tag matches version $version and its commit is on origin/master"
