#!/bin/bash
# Prints the version after LAST: next-version.sh LAST alpha|beta|patch|minor|major
# An alpha or a beta is for the next patch. `patch`, `minor` and `major` make a complete version:
# 0.0.1-alpha.2 becomes 0.0.1, 0.1.0 or 1.0.0.
set -euo pipefail
[[ $1 =~ ^v?([0-9]+)\.([0-9]+)\.([0-9]+)(-(alpha|beta)\.([0-9]+))?$ ]] || { echo "not a version: $1" >&2; exit 1; }
major=${BASH_REMATCH[1]} minor=${BASH_REMATCH[2]} patch=${BASH_REMATCH[3]} early=${BASH_REMATCH[5]} n=${BASH_REMATCH[6]} end=
case $2 in
  alpha | beta)
    if [[ $early == "$2" ]]; then
      end=-$2.$((n + 1))
    else
      # Only a beta after an alpha is for the same version.
      if [[ $early != alpha ]]; then patch=$((patch + 1)); fi
      end=-$2.1
    fi ;;
  patch) if [[ -z $early ]]; then patch=$((patch + 1)); fi ;;
  minor) if [[ -z $early || $patch != 0 ]]; then minor=$((minor + 1)) patch=0; fi ;;
  major) if [[ -z $early || $minor$patch != 00 ]]; then major=$((major + 1)) minor=0 patch=0; fi ;;
  *) echo "not a kind of release: $2" >&2; exit 1 ;;
esac
echo "$major.$minor.$patch$end"
