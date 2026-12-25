#!/bin/bash
# usage: packaging/notes.sh <version>   (a leading "v" is stripped)
# Prints what CHANGELOG.md says about the version: the notes of its release.
set -euo pipefail
cd "$(dirname "$0")/.."
V="${1:?usage: packaging/notes.sh <version>}"; V="${V#v}"
notes=$(awk -v heading="## $V" '$0 == heading {found = 1; next} /^## / {found = 0} found' CHANGELOG.md)
if [ -z "${notes//[[:space:]]/}" ]; then
    echo "CHANGELOG.md has nothing for $V" >&2
    exit 1
fi
printf '%s\n' "$notes" | sed '/./,$!d'
