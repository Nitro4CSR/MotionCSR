#!/bin/sh
# Version numbers of the GitHub releases (2026-12-20), from the git tags (a full clone: the
# workflows check out with fetch-depth 0).  Prints the version without the "v" of its tag.
#
#   sh tools/release/version.sh nightly          the nightly version of HEAD
#   sh tools/release/version.sh release X.Y.Z    checks a release version chosen by hand
#   sh tools/release/version.sh last             the newest release ("0.0.0" before the first)
#
# A release is vX.Y.Z.  A nightly is the next patch version and the number of commits since the
# newest release: v1.2.3 + 5 commits -> 1.2.4-nightly.5.  Motion CSR's update check orders them
# the same way (engine/csr2-core/src/bin/motion_csr/updates.rs): 1.2.3 < 1.2.4-nightly.5 < 1.2.4.
# "nightly" prints nothing when HEAD is the newest release itself (nothing new to build).
set -eu
fail() { printf 'ERROR: %s\n' "$1" >&2; exit 1; }

# the newest release tag: the highest vX.Y.Z (nightly tags have a suffix and are skipped)
last_tag() {
    git tag --list 'v*' | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sort -V | tail -n 1
}

case "${1:-}" in
last)
    t=$(last_tag)
    echo "${t#v}" | sed 's/^$/0.0.0/'
    ;;
nightly)
    t=$(last_tag)
    if [ -n "$t" ]; then
        git merge-base --is-ancestor "$t" HEAD || fail "the newest release $t is not part of this branch"
        n=$(git rev-list --count "$t..HEAD")
        base=${t#v}
    else
        n=$(git rev-list --count HEAD)
        base=0.0.0
    fi
    [ "$n" -gt 0 ] || exit 0
    major=${base%%.*}; rest=${base#*.}; minor=${rest%%.*}; patch=${rest#*.}
    echo "$major.$minor.$((patch + 1))-nightly.$n"
    ;;
release)
    v=${2:-}
    echo "$v" | grep -Eq '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$' \
        || fail "version '$v': use X.Y.Z (numbers only, e.g. 1.2.0)"
    major=${v%%.*}; rest=${v#*.}; minor=${rest%%.*}; patch=${rest#*.}
    # the Android version code holds at most 199.99.99 (android/build_apk.sh)
    [ "$major" -le 199 ] && [ "$minor" -le 99 ] && [ "$patch" -le 99 ] || fail "version '$v': at most 199.99.99"
    git rev-parse -q --verify "refs/tags/v$v" >/dev/null && fail "v$v exists already"
    last=$(last_tag)
    if [ -n "$last" ]; then
        newest=$(printf '%s\n%s\n' "${last#v}" "$v" | sort -V | tail -n 1)
        [ "$newest" = "$v" ] || fail "version $v is not newer than the newest release ${last#v}"
    fi
    echo "$v"
    ;;
*)
    fail "usage: version.sh nightly | release X.Y.Z | last"
    ;;
esac
