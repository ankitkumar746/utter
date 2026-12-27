#!/bin/bash
# Downloads utter's newest release into ~/utter and starts its installer:
#
#   /bin/bash -c "$(curl -fsSL https://raw.githubusercontent.com/ankitkumar746/utter/main/get.sh)"
#
# Run it again to update. Set UTTER_SRC for another folder. It only downloads: what gets
# installed, and every question about it, is in install.sh.
set -euo pipefail
umask 022
unset CDPATH GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE

die() {
    printf '\n%s\n' "$*" >&2
    exit 1
}

# In a function, so that a download cut off half-way runs nothing.
main() {
    local repo=https://github.com/ankitkumar746/utter
    local git=/usr/bin/git curl=/usr/bin/curl xcode_select=/usr/bin/xcode-select
    # Tests set UTTER_TEST_DIR: the repository and these tools then come from there.
    local t="${UTTER_TEST_DIR:-}"
    if [[ -n "$t" ]]; then
        [[ "$HOME/" == "$t"/* ]] || die "UTTER_TEST_DIR is set, but HOME is not inside it"
        repo="$t/repo" curl="$t/bin/curl" xcode_select="$t/bin/xcode-select"
    fi
    local dir="${UTTER_SRC:-$HOME/utter}"

    [[ $EUID -ne 0 ]] || die "Run this as yourself, not with sudo."
    # Without the command line tools, macOS's git only opens a window that offers them.
    "$xcode_select" -p >/dev/null 2>&1 ||
        die "utter needs Apple's command line tools. Run this, wait until it is done, then try again:
  xcode-select --install"

    # GitHub answers this address with the newest release's page: .../releases/tag/v1.2.3
    local page tag
    page=$("$curl" -fsSL -o /dev/null -w '%{url_effective}' "$repo/releases/latest") ||
        die "Could not reach GitHub. Check your internet connection, then try again."
    tag="${page##*/}"
    [[ "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] ||
        die "GitHub did not say which release of utter is the newest. Try again later."

    # The mark tells a folder made here from a clone somebody made on their own.
    if [[ ! -e "$dir" ]]; then
        "$git" init -q "$dir" && "$git" -C "$dir" remote add origin "$repo" &&
            "$git" -C "$dir" config utter.download true ||
            die "Could not make the folder $dir."
    fi
    local mark= origin= head=
    if [[ -e "$dir/.git" ]]; then
        mark=$("$git" -C "$dir" config --local --get utter.download) || true
        # As written there: `remote get-url` would apply the user's own rewriting of addresses.
        origin=$("$git" -C "$dir" config --local --get remote.origin.url) || true
        head=$("$git" -C "$dir" rev-parse -q --verify HEAD) || true
    fi
    if [[ "$mark" != true && "$origin" != *[/:]ankitkumar746/utter && "$origin" != *[/:]ankitkumar746/utter.git ]]; then
        die "$dir is already there, and it is not a download of utter. Nothing was changed.
Move it away, or choose another folder by putting UTTER_SRC=<folder> before the command."
    elif [[ "$mark" != true ]] ||
        { [[ -n "$head" ]] && "$git" -C "$dir" symbolic-ref -q HEAD >/dev/null; }; then
        die "You cloned utter into $dir yourself, so nothing was changed there. To update it:
  cd \"$dir\" && git pull && ./install.sh"
    elif [[ -n "$head" ]] && {
        [[ -n "$("$git" -C "$dir" status --porcelain)" ]] ||
            ! "$git" -C "$dir" describe --tags --exact-match HEAD >/dev/null 2>&1
    }; then
        die "Files in $dir were changed. Nothing was updated, so that your changes stay.
If you changed nothing, an update was cut off: move the folder away, then try again."
    fi
    echo "Downloading utter ${tag#v} into $dir"
    # Without a HEAD, any files there are left from a first download that was cut off.
    local force=
    [[ -n "$head" ]] || force=-f
    { "$git" -C "$dir" fetch -q --depth 1 origin "refs/tags/$tag:refs/tags/$tag" &&
        "$git" -C "$dir" checkout -q $force --detach "$tag"; } ||
        die "The download failed. Try again."
    cd "$dir"
    exec ./install.sh
}

main
