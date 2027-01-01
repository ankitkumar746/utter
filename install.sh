#!/bin/bash
# Installs utter: ./install.sh in a terminal, in the folder you cloned. Safe to run again,
# after an update or after it stopped: what is already done is skipped.
#
# It only calls scripts/signing-setup.sh and scripts/bundle.sh, after checking the build
# tools, and then opens utter's window for the setup (or runs `utter setup`). Nothing here
# runs as root. get.sh, the one-line install, only downloads this folder and starts this
# script.
set -euo pipefail
umask 022
# With CDPATH set, `cd` could go to another folder.
unset CDPATH

cd "$(dirname "$0")"

# Tests set UTTER_TEST_DIR: every tool and every folder outside HOME then comes from there (a
# missing stand-in is an error), so a test can never reach this Mac's own.
T="${UTTER_TEST_DIR:-}"
if [[ -n "$T" && "$HOME/" != "$T"/* ]]; then
    echo "UTTER_TEST_DIR is set, but HOME is not inside it" >&2
    exit 1
fi
tool() { if [[ -n "$T" ]]; then echo "$T/bin/${1##*/}"; else echo "$1"; fi; }
SECURITY=$(tool /usr/bin/security)
SYSCTL=$(tool /usr/sbin/sysctl)
UNAME=$(tool /usr/bin/uname)
XCODE_SELECT=$(tool /usr/bin/xcode-select)
OPEN=$(tool /usr/bin/open)
BREW_PREFIX="${T:-/opt}/homebrew"
BREW="$BREW_PREFIX/bin/brew"
NAME="${UTTER_SIGN_IDENTITY:-utter-dev}"
KC="${UTTER_SIGN_KEYCHAIN:-$HOME/Library/Keychains/utter-signing.keychain-db}"

# scripts/bundle.sh looks at your own PATH, without the folders added below for the build.
export UTTER_USER_PATH="$PATH"
if [[ -n "$T" ]]; then PATH="$T/bin:$PATH"; fi
# The scripts then skip what is said and asked here.
export UTTER_INSTALLER=1

# shellcheck source=scripts/look.sh
source scripts/look.sh

stop() { printf '\n%s\n' "$*" >&2; exit 1; }
ask() {
    local a=""
    printf '%s [y/N] ' "$1"
    read -r a || echo
    [[ "$a" == [yY] || "$a" == [yY][eE][sS] ]]
}

# In a folder made by get.sh, `git pull` does not work, and get.sh has the newest release.
PULL=" To get the newest, run: git pull"
AGAIN="run ./install.sh again"
if grep -qs 'download = true' .git/config; then
    PULL=""
    AGAIN="run the install command again"
fi

[[ $# -eq 0 ]] || stop "install.sh takes no options. Run it as: ./install.sh"
[[ $EUID -ne 0 ]] || stop "Run this as yourself, not with sudo."
[[ -t 0 || -n "$T" ]] || stop "Run this in a terminal: it asks a few questions."

# How version A stands to version B: same, older, newer, or unknown.
compare() {
    local a b i number='^[0-9]{1,6}\.[0-9]{1,6}\.[0-9]{1,6}$'
    if [[ "$1" == "$2" ]]; then echo same; return; fi
    if ! [[ "$1" =~ $number && "$2" =~ $number ]]; then echo unknown; return; fi
    IFS=. read -r -a a <<<"$1"
    IFS=. read -r -a b <<<"$2"
    for i in 0 1 2; do
        if ((10#${a[i]} < 10#${b[i]})); then echo older; return; fi
        if ((10#${a[i]} > 10#${b[i]})); then echo newer; return; fi
    done
    echo same
}

# ---- Is utter already here? ----

HERE=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
FOUND=$(/bin/bash scripts/bundle.sh --installed)
if [[ -n "$FOUND" ]]; then
    # The newest one counts, if there are two.
    HAVE="" WHERE="" COPIES=0
    while IFS=$'\t' read -r version app; do
        COPIES=$((COPIES + 1))
        if [[ -z "$HAVE" || "$(compare "$version" "$HAVE")" == newer ]]; then
            HAVE=$version WHERE=$app
        fi
    done <<<"$FOUND"
    first="Reinstall $HERE"
    case "$(compare "$HAVE" "$HERE")" in
        same)
            echo "utter $HAVE is already installed: $WHERE"
            # The number changes only with a release; the code may differ in between.
            case "$(/bin/bash scripts/bundle.sh --code "$WHERE")" in
                newer)
                    echo "This folder has the same version number, but newer code."
                    first="Update to the newer version" ;;
                older)
                    echo "This folder has the same version number, but older code.$PULL"
                    first="Go back to this folder's older code (it may not understand newer settings)" ;;
                other)
                    echo "This folder has the same version number, but different code."
                    first="Install this folder's code instead" ;;
                *) echo "This folder has the same version." ;;
            esac ;;
        older)
            echo "utter $HAVE is installed: $WHERE"
            echo "This folder has a newer version: $HERE."
            first="Update to $HERE" ;;
        newer)
            echo "utter $HAVE is installed: $WHERE"
            echo "It is newer than the $HERE in this folder.$PULL"
            first="Reinstall: go back to the older $HERE (it may not understand newer settings)" ;;
        unknown)
            echo "utter $HAVE is installed: $WHERE"
            echo "This folder has $HERE." ;;
    esac
    if [[ $COPIES -gt 1 ]]; then
        echo "There are two copies of utter on this Mac. Installing leaves only one."
    fi
    printf '\n  1) %s\n  2) Uninstall utter\n  3) Quit\n\n' "$first"
    while true; do
        a=""
        printf 'What do you want to do? [1, 2 or 3; Return quits] '
        read -r a || { echo; a=3; }
        case "$a" in
            1) break ;;
            2) echo; exec /bin/bash scripts/uninstall.sh ;;
            "" | 3 | q | Q) echo "Nothing was changed."; exit 0 ;;
            *) echo "Please type 1, 2 or 3." ;;
        esac
    done
    cat <<TEXT

This builds utter from the source in this folder, which can take several minutes. Your
settings, models and recent dictations stay. macOS may ask for the password of utter's
signing keychain. If this fails, the utter you have stays.
TEXT
else
cat <<TEXT

${BOLD}Install utter${OFF}
Hold a key, speak, let go, and your words are typed where your cursor is.

  ${BOLD}What happens now${OFF}
    1  Check the build tools (it asks before it installs any)
    2  Make a signing identity (you choose a password for it)
    3  Build utter from this folder (several minutes the first time, about 1 GB of disk)
    4  Put utter in your Applications folder, and add the \`utter\` command
    5  Open utter's window to set it up: macOS permissions, then the speech model

  ${BOLD}What macOS will ask you to allow${OFF}
    Microphone         to hear you while you dictate
    Input Monitoring   to notice the key you hold
    Paste for you      optional: to press ⌘V where your cursor is
                       (and ⌘Z, only if you turn on Quick actions)

  ${BOLD}Your privacy${OFF}
    Your speech and your text stay on this Mac. utter opens no network port, and goes
    online only to download the speech model. This installer also downloads build tools
    and the libraries utter is built from. utter is open source: all of it is in this
    folder.

TEXT
if ! ask "Continue?"; then
    echo "Nothing was changed."
    exit 0
fi
fi

# From here on, say how to go on when something stops it.
trap 'code=$?; if [[ $code -ne 0 ]]; then
    printf "\nThe install did not finish. When the problem above is solved, %s;\nwhat is already done is skipped.\n" "$AGAIN" >&2
fi' EXIT

# ---- 1. Tools ----

step 1 "Checking the tools"
[[ "$("$SYSCTL" -n hw.optional.arm64 2>/dev/null)" == 1 ]] ||
    stop "utter needs a Mac with Apple Silicon (M1 or later). This Mac has an Intel processor."
[[ "$("$UNAME" -m)" == arm64 ]] ||
    stop "This terminal runs in Intel mode (Rosetta). Open a normal Terminal window and run it there."
"$XCODE_SELECT" -p >/dev/null 2>&1 ||
    stop "Apple's command line tools are missing. Install them with: xcode-select --install"
[[ -x "$BREW" ]] ||
    stop "Homebrew is missing. It installs the build tools. Get it from https://brew.sh"

if ! command -v cmake >/dev/null && [[ ! -x "$BREW_PREFIX/bin/cmake" ]]; then
    ask "cmake (a build tool) is missing. Install it with Homebrew?" ||
        stop "utter cannot be built without cmake. To install it yourself: brew install cmake"
    "$BREW" install cmake
fi
command -v cmake >/dev/null || PATH="$PATH:$BREW_PREFIX/bin"

# Rust: on PATH, or where rustup or Homebrew's rustup puts it.
find_cargo() {
    local dir
    command -v cargo >/dev/null && return 0
    for dir in "$HOME/.cargo/bin" "$BREW_PREFIX/opt/rustup/bin"; do
        if [[ -x "$dir/cargo" ]]; then
            PATH="$dir:$PATH"
            return 0
        fi
    done
    return 1
}
if ! find_cargo; then
    ask "Rust (the language utter is written in) is missing. Install it with Homebrew?" ||
        stop "utter cannot be built without Rust. To install it yourself: brew install rustup"
    "$BREW" install rustup
    find_cargo || stop "Homebrew installed rustup, but cargo is not in $BREW_PREFIX/opt/rustup/bin."
fi
good "All there"

# ---- 2. Signing identity ----

step 2 "Signing identity"
if [[ -e "$KC" ]] && "$SECURITY" find-identity -p codesigning "$KC" | grep -F "\"$NAME\"" >/dev/null; then
    good "Already there"
else
    /bin/bash scripts/signing-setup.sh
fi

# ---- 3 and 4. Build and install ----

/bin/bash scripts/bundle.sh
APP=$(/bin/bash scripts/bundle.sh --where)

# ---- 5. Setup ----

trap - EXIT
# Said before the setup: Ctrl-C in the Terminal's one ends this script, too.
note=$(/bin/bash scripts/bundle.sh --path-help)
CMD=$(/bin/bash scripts/bundle.sh --command)
if [[ -n "$note" ]]; then echo; echo "$note" | indent; fi
step 5 "Setting up"
code=0
# As the window sees it: the `utter` command has its key, and a speech model was chosen.
again=""
if [[ -e "$HOME/.utter/clients/cli.token" ]] &&
    grep -Eqs '^[[:space:]]*model[[:space:]]*=' "$HOME/.utter/config.toml"; then again=1; fi
if [[ -n "$again" ]]; then
    # A new version checks the speech model once. The first dictation should not meet that.
    say "Checking the speech model…"
    checked=0
    env -u UTTER_HOME "$APP/Contents/MacOS/utter" service await-model || checked=$?
    case $checked in
        0) good "utter is ready to dictate" ;;
        3) aside "Your Mac seems busy: the check is taking longer than usual." "utter finishes it by itself." ;;
        4) aside "utter is not running. It checks the model when you start it." ;;
        *) aside "utter is not ready to dictate. To see why, run: $CMD status" ;;
    esac
fi
if [[ -z "$again" ]] || ask "${IN}utter is already set up. Go through the setup again?"; then
    # In utter's window; in the Terminal over SSH, where nobody would see one, or if it does
    # not open.
    if [[ -z "${SSH_CONNECTION:-}" ]] && "$OPEN" -n -a "$APP" --args window --page setup; then
        good "utter's window is open: go on there"
        if [[ -z "$again" ]]; then
            aside "If you close it, open utter from your Applications folder to go on."
        fi
    else
        aside "If you stop here, go on later with: $CMD setup"
        "$APP/Contents/MacOS/utter" setup || code=$?
    fi
fi
VERSION=$(/bin/bash scripts/bundle.sh --installed | awk -F '\t' 'NR == 1 { print $1 }')
if [[ $code -eq 0 ]]; then
    printf '\n%s✓%s %sutter %s is now installed%s\n' "$GREEN" "$OFF" "$BOLD" "$VERSION" "$OFF"
else
    printf '\nutter %s is now installed, but its setup is not finished. Go on with: %s setup\n' "$VERSION" "$CMD"
fi
exit $code
