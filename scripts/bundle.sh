#!/bin/bash
# Builds, signs and installs utter.app (`./install.sh` and `just install` run this).
#
#   scripts/bundle.sh                         build, sign, install, restart a running utter
#   scripts/bundle.sh --where                 only print where utter.app goes
#   scripts/bundle.sh --command               only print what to type to run utter
#   scripts/bundle.sh --installed             only list the installed utter.apps (version, tab, path)
#   scripts/bundle.sh --code APP              only say how this folder's code stands to APP's
#   scripts/bundle.sh --path-help             only say how to make `utter` found, if it is not
#   scripts/bundle.sh --assemble-only APP EXE VERSION
#                                             only lay out an unsigned bundle (for tests)
#
# utter.app goes to /Applications, or to ~/Applications when you cannot write there.
# Signing uses the identity from `signing-setup.sh`, in its own keychain; macOS asks for
# that keychain's password. Only codesign runs while the keychain is unlocked.
# UTTER_SIGN_IDENTITY and UTTER_SIGN_KEYCHAIN override the name and the keychain file.
# UTTER_USER_PATH is your shell's PATH when install.sh has added folders to it for the build.
set -euo pipefail
umask 022
# With CDPATH set, `cd` could go to another folder.
unset CDPATH

ROOT=$(cd "$(dirname "$0")/.." && pwd)

# Tests set UTTER_TEST_DIR: every tool and every folder outside HOME then comes from there (a
# missing stand-in is an error), so a test can never reach this Mac's own.
T="${UTTER_TEST_DIR:-}"
if [[ -n "$T" && "$HOME/" != "$T"/* ]]; then
    echo "UTTER_TEST_DIR is set, but HOME is not inside it" >&2
    exit 1
fi
tool() { if [[ -n "$T" ]]; then echo "$T/bin/${1##*/}"; else echo "$1"; fi; }
SECURITY=$(tool /usr/bin/security)
CODESIGN=$(tool /usr/bin/codesign)
GIT=$(tool /usr/bin/git)
LAUNCHCTL=$(tool /bin/launchctl)
LSREGISTER=$(tool /System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister)
SYSTEM_APPS="$T/Applications"
BREW_BIN="${T:-/opt}/homebrew/bin"
TARGET="${T:-$ROOT}/target"
USER_PATH="${UTTER_USER_PATH:-$PATH}"
if [[ -n "$T" ]]; then PATH="$T/bin:$PATH"; fi
ID=local.utter

# shellcheck source=scripts/look.sh
source "$ROOT/scripts/look.sh"
die() { printf '\nutter install: %s\n' "$*" >&2; exit 1; }
[[ $EUID -ne 0 ]] || die "run this as yourself, not with sudo"

ask() { # question → 0 for yes; no terminal means no
    local a=""
    [[ -t 0 || -n "$T" ]] || return 1
    printf '%s%s [y/N] ' "$IN" "$1"
    read -r a || echo
    [[ "$a" == [yY] || "$a" == [yY][eE][sS] ]]
}

# ---- The app ----

# What a build is made of, so that the same build is not signed twice.
build_id() { # EXE
    /usr/bin/shasum -a 256 < <(cat "$1" "$ROOT/packaging/Info.plist.in" \
        "$ROOT/packaging/AppIcon.icns" "$ROOT/packaging/utter.entitlements") | cut -d' ' -f1
}

# Which code this folder has: its commit, and a hash of the changes that are not committed.
# Empty when it is not a git folder. (Without .git, git is not even started: on a Mac
# without the command line tools that would open a window.)
source_id() {
    local commit changes
    [[ -e "$ROOT/.git" ]] || return 0
    commit=$("$GIT" -C "$ROOT" rev-parse --short=12 HEAD 2>/dev/null) || return 0
    if [[ -n "$("$GIT" -C "$ROOT" status --porcelain 2>/dev/null)" ]]; then
        changes=$({
            "$GIT" -C "$ROOT" diff --no-ext-diff --binary HEAD
            (cd "$ROOT" && "$GIT" ls-files -z --others --exclude-standard | xargs -0 cat)
        } 2>/dev/null | /usr/bin/shasum -a 256 | cut -c1-12)
        commit="$commit+$changes"
    fi
    echo "$commit"
}

# How this folder's code stands to the code APP was built from: same, newer, older, other, or
# unknown (this is not a git folder).
code_against() { # APP
    local file="$1/Contents/Resources/source-id" here there a b
    here=$(source_id)
    [[ -n "$here" ]] || { echo unknown; return; }
    # Only an installer older than this one leaves the file out.
    [[ -e "$file" ]] || { echo newer; return; }
    there=$(head -c 100 "$file" | head -n 1)
    [[ "$there" =~ ^[0-9a-f]{12,40}(\+[0-9a-f]{12})?$ ]] || { echo other; return; }
    a=${there%%+*} b=${here%%+*}
    if [[ "$there" == "$here" ]]; then
        echo same
    elif [[ "$a" == "$b" ]]; then
        echo other
    elif "$GIT" -C "$ROOT" merge-base --is-ancestor "$a" "$b" 2>/dev/null; then
        echo newer
    elif "$GIT" -C "$ROOT" merge-base --is-ancestor "$b" "$a" 2>/dev/null; then
        echo older
    else
        echo other
    fi
}

# Lays out APP (which must not exist) with EXE as its program, for VERSION.
assemble() {
    local app=$1 exe=$2 version=$3
    [[ -e "$app" ]] && die "$app already exists"
    [[ "$version" =~ ^[0-9A-Za-z.+-]+$ ]] || die "odd version: $version"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    sed "s/@VERSION@/$version/g" "$ROOT/packaging/Info.plist.in" > "$app/Contents/Info.plist"
    cp "$ROOT/packaging/AppIcon.icns" "$app/Contents/Resources/AppIcon.icns"
    build_id "$exe" > "$app/Contents/Resources/build-id"
    # "none": built in a folder without git, so nobody can tell later which code it is.
    echo "${SOURCE:-none}" > "$app/Contents/Resources/source-id"
    cp "$exe" "$app/Contents/MacOS/utter"
    chmod 755 "$app/Contents/MacOS/utter"
}

# Whether APP is utter.app (by its ID) and belongs to this user.
ours() {
    [[ -d "$1" && ! -L "$1" && -O "$1" ]] &&
        [[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$1/Contents/Info.plist" 2>/dev/null)" == "$ID" ]]
}
there() { [[ -e "$1" || -L "$1" ]]; }

# The version in APP's Info.plist, as one harmless word.
version_of() {
    local v
    v=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$1/Contents/Info.plist" 2>/dev/null) || v=""
    if [[ "$v" =~ ^[0-9A-Za-z.+-]+$ ]]; then echo "$v"; else echo "(unknown version)"; fi
}

# Sets APPS, and WHY when it is not /Applications.
choose_folder() {
    APPS=$SYSTEM_APPS WHY=""
    if [[ ! -d "$SYSTEM_APPS" || ! -w "$SYSTEM_APPS" ]]; then
        WHY="you cannot write to $SYSTEM_APPS"
    elif there "$SYSTEM_APPS/utter.app" && ! ours "$SYSTEM_APPS/utter.app"; then
        WHY="$SYSTEM_APPS/utter.app is another app, or another user's"
    fi
    [[ -z "$WHY" ]] || APPS="$HOME/Applications"
}

# An install cut off during the swap may have left only the old app: put it back. (The name
# has a number at the end when `.utter.app.old` was taken.) Succeeds when it did.
recover() { # folder
    local old
    if there "$1/utter.app"; then return 1; fi
    for old in "$1"/.utter.app.old "$1"/.utter.app.old.*; do
        if ours "$old"; then
            mv "$old" "$1/utter.app" && return 0
            echo "Could not put the older utter.app back; it is $old." >&2
        fi
    done
    return 1
}

# Removes what an install left beside utter.app, if it is this user's. What cannot be
# removed is only in the way of its name.
drop_leftovers() { # folder
    local part
    for part in "$1"/.utter.app.new "$1"/.utter.app.new.* "$1"/.utter.app.old "$1"/.utter.app.old.*; do
        if [[ -O "$part" ]]; then
            rm -rf "$part" || echo "Could not remove $part; remove it yourself." >&2
        fi
    done
}

# Says what is wrong with APP's signature, and fails. codesign itself checks that APP is
# intact and signed with this exact certificate: the text it can print about that
# (`-d -r-`) is written by whoever signed the app. Also needs hardened runtime.
check_signature() {
    local out sha1
    sha1=$(printf '%s' "$SHA1" | tr 'A-F' 'a-f')
    out=$("$CODESIGN" --verify --strict \
        "-R=identifier \"$ID\" and certificate leaf = H\"$sha1\"" "$1" 2>&1) ||
        { echo "the signature of $1 is not right: $out"; return 1; }
    # Captured first: `| grep -q` would end codesign early (SIGPIPE) and fail under pipefail.
    out=$("$CODESIGN" -dv "$1" 2>&1)
    if [[ "$out" != *"CodeDirectory v="*"(runtime)"* ]]; then
        echo "hardened runtime is not on"
        return 1
    fi
}

# ---- The `utter` command: a link into the app ----

# Whether LINK is utter's own: a link to utter.app in one of the two Applications folders.
own_link() {
    [[ -L "$1" ]] || return 1
    case "$(readlink "$1")" in
        "$SYSTEM_APPS/utter.app/Contents/MacOS/utter") return 0 ;;
        "$HOME/Applications/utter.app/Contents/MacOS/utter") return 0 ;;
    esac
    return 1
}

on_path() ( # folder → whether your shell's PATH has it
    set -f
    IFS=:
    for d in $USER_PATH; do
        [[ "$d" == /* && "$d" -ef "$1" ]] && exit 0
    done
    exit 1
)

# Links `utter` into the first folder that is on PATH and writable, else ~/.local/bin, and
# removes utter's own links elsewhere. Sets LINK (empty: no folder was free).
link_command() {
    local target="$APP/Contents/MacOS/utter" dirs dir
    dirs=("$BREW_BIN" "$HOME/.cargo/bin" "$HOME/.local/bin")
    LINK=""
    usable() { # folder → whether `utter` can go there; says so when a foreign file is in the way
        if ! there "$1/utter" || own_link "$1/utter"; then return 0; fi
        say "Left $1/utter alone: it is not utter's link."
        return 1
    }
    for dir in "${dirs[@]}"; do
        if on_path "$dir" && [[ -w "$dir" ]] && usable "$dir"; then
            LINK="$dir/utter"
            break
        fi
    done
    dir="$HOME/.local/bin"
    if [[ -z "$LINK" ]] && ! { on_path "$dir" && there "$dir/utter"; }; then
        mkdir -p "$dir" 2>/dev/null || true
        if [[ -w "$dir" ]] && usable "$dir"; then LINK="$dir/utter"; fi
    fi
    if [[ -n "$LINK" ]]; then
        # Atomic: there is always a whole link.
        ln -sfn "$target" "${LINK%/*}/.utter.link.$$"
        mv -f "${LINK%/*}/.utter.link.$$" "$LINK"
        good "The \`utter\` command is $LINK"
    fi
    for dir in "${dirs[@]}"; do
        if [[ "$dir/utter" != "$LINK" ]] && own_link "$dir/utter"; then
            if rm -f "$dir/utter" 2>/dev/null; then
                say "Removed the old link $dir/utter (in terminals already open, run: hash -r)."
            else
                say "Could not remove the old link $dir/utter; remove it yourself."
            fi
        fi
    done
}

# The installed link, whichever folder it is in (empty: none).
find_link() {
    local dir
    for dir in "$BREW_BIN" "$HOME/.cargo/bin" "$HOME/.local/bin"; do
        if own_link "$dir/utter"; then echo "$dir/utter"; return; fi
    done
}

# What typing `utter` starts in your shell (empty: nothing).
found_command() { (PATH=$USER_PATH; type -P utter) || true; }

# When `utter` alone would not start this utter: says what to do about it.
path_help() {
    local link first dir
    link=$(find_link)
    first=$(found_command)
    if [[ -z "$link" ]]; then
        echo "There is no \`utter\` command, because no folder for it was free. Type"
        echo "$APP/Contents/MacOS/utter instead."
    elif [[ "$first" == "$link" ]] || { [[ -n "$first" ]] && own_link "$first"; }; then
        return
    elif [[ -n "$first" ]]; then
        echo "Another program called utter comes first on your PATH: $first"
        echo "To run this one, type $link."
    else
        dir=${link%/*}
        [[ "$dir" == "$HOME"/* ]] && dir="\$HOME/${dir#"$HOME"/}"
        echo "Your terminal does not find the \`utter\` command yet. Run this line once, then open"
        echo "a new terminal window:"
        case "${SHELL##*/}" in
            zsh) echo "  echo 'export PATH=\"$dir:\$PATH\"' >> ~/.zshrc" ;;
            bash) echo "  echo 'export PATH=\"$dir:\$PATH\"' >> ~/.bash_profile" ;;
            fish) echo "  fish_add_path ${dir/#\$HOME/~}" ;;
            *) echo "  export PATH=\"$dir:\$PATH\"    (add it to your shell's startup file)" ;;
        esac
    fi
}

# What to type to run this utter: `utter`, or a full path when that is not found.
command_name() {
    local link
    link=$(find_link)
    if [[ -n "$link" && "$(found_command)" == "$link" ]]; then
        echo utter
    else
        echo "${link:-$APP/Contents/MacOS/utter}"
    fi
}

# ---- Run ----

if [[ "${1:-}" == "--assemble-only" ]]; then
    [[ $# -eq 4 ]] || die "usage: bundle.sh --assemble-only APP EXE VERSION"
    assemble "$2" "$3" "$4"
    exit 0
fi

SHELL="${SHELL:-/bin/zsh}"
IDENTITY="${UTTER_SIGN_IDENTITY:-utter-dev}"
KC="${UTTER_SIGN_KEYCHAIN:-$HOME/Library/Keychains/utter-signing.keychain-db}"
PLIST="$HOME/Library/LaunchAgents/$ID.plist"
SESSION_PLIST="$HOME/.utter/state/$ID.plist"
choose_folder
APP="$APPS/utter.app"
NEW="$APPS/.utter.app.new"
OLD="$APPS/.utter.app.old"
if [[ "$APPS" == "$SYSTEM_APPS" ]]; then OTHER_APPS="$HOME/Applications"; else OTHER_APPS=$SYSTEM_APPS; fi
OTHER="$OTHER_APPS/utter.app"

case "${1:-}" in
    "") ;;
    --where) echo "$APP"; exit 0 ;;
    --installed) # a line for each installed utter.app: version, tab, path
        for app in "$APP" "$OTHER"; do
            if ours "$app"; then printf '%s\t%s\n' "$(version_of "$app")" "$app"; fi
        done
        exit 0 ;;
    --code) [[ -n "${2:-}" ]] || die "usage: bundle.sh --code APP"; code_against "$2"; exit 0 ;;
    --path-help) path_help; exit 0 ;;
    --command) command_name; exit 0 ;;
    *) die "unknown option $1" ;;
esac

# 1. The folder must not be changeable by other users (the login service refuses).
# The admin group may change it, as it may /Applications: admins can become root anyway.
[[ -z "$WHY" ]] || printf '\n%s\n' "utter.app goes to $APPS: $WHY."
mkdir -p "$APPS"
if [[ -n "$(/usr/bin/find -L "$APPS" -maxdepth 0 \( -perm +002 -o \( -perm +020 ! -group admin \) \))" ]]; then
    ls -ld "$APPS"
    # Its owner's group keeps its access when that is `admin`.
    fix=go-w
    [[ "$(/usr/bin/stat -L -f %Sg "$APPS")" != admin ]] || fix=o-w
    [[ -O "$APPS" ]] || die "$APPS can be changed by other users; run \`sudo chmod $fix $APPS\` and try again"
    ask "Other users can change $APPS. Stop that (chmod $fix)?" ||
        die "not installed: $APPS can be changed by other users; run \`chmod $fix $APPS\` and try again"
    chmod "$fix" "$APPS"
fi
recover "$APPS" || true
if [[ -w "$OTHER_APPS" ]]; then recover "$OTHER_APPS" || true; fi
if there "$APP" && ! ours "$APP"; then
    die "$APP is another app, or another user's; move it away and try again"
fi

# 2. The signing identity: exactly one, by its SHA-1 (no ad-hoc fallback).
[[ -e "$KC" ]] || die "no signing keychain at $KC; run \`./install.sh\` (or \`just signing-setup\`) first"
matches=$("$SECURITY" find-identity -p codesigning "$KC" | grep -F "\"$IDENTITY\"" || true)
[[ $(printf '%s\n' "$matches" | grep -c . || true) -eq 1 ]] ||
    die "expected one \"$IDENTITY\" in $KC; run \`./install.sh\` (or \`just signing-setup\`) first"
SHA1=$(printf '%s\n' "$matches" | awk '{print $2}')
[[ "$SHA1" =~ ^[0-9A-F]{40}$ ]] || die "could not read the identity's fingerprint"

# 3. Build (engine settings from the shell cleared, so the installed program is the tested one).
step 3 "Building utter"
aside "The first time takes several minutes."
SOURCE=$(source_id)
LOG="$TARGET/install-build.log"
mkdir -p "$TARGET"
minutes() { printf '%dm %02ds' $(($1 / 60)) $(($1 % 60)); }
# Shows for how long it has been building, in a terminal only.
CLOCK=""
start_clock() {
    [[ -t 1 ]] || return 0
    # (Ends by itself when this script is gone.)
    (while sleep 1 && kill -0 $$ 2>/dev/null; do printf '\r%sBuilding… %s ' "$IN" "$(minutes $SECONDS)"; done) &
    CLOCK=$!
}
stop_clock() {
    [[ -n "$CLOCK" ]] || return 0
    kill "$CLOCK" 2>/dev/null || true
    wait "$CLOCK" 2>/dev/null || true
    CLOCK=""
    printf '\r%40s\r' ""
}
trap stop_clock EXIT
trap 'stop_clock; exit 130' INT TERM HUP
SECONDS=0
start_clock
if ! (cd "$ROOT" && env -u TRANSCRIBE_DIR -u CMAKE_ARGS -u TRANSCRIBE_CMAKE_ARGS \
    cargo build --release --locked -p utter --bin utter --target-dir "$TARGET") > "$LOG" 2>&1; then
    stop_clock
    tail -n 40 "$LOG" >&2
    die "utter could not be built (see above; all of it is in $LOG)"
fi
stop_clock
trap - EXIT INT TERM HUP
good "Built in $(minutes $SECONDS)"

step 4 "Installing"
EXE="$TARGET/release/utter"
VERSION=$("$EXE" --version | awk '{print $2}')

if [[ -d "$APP" && "$(cat "$APP/Contents/Resources/build-id" 2>/dev/null)" == "$(build_id "$EXE")" ]] &&
    check_signature "$APP" >/dev/null; then
    # Nothing to sign, so no password.
    drop_leftovers "$APPS"
    good "This build is already installed: $APP (version $VERSION)"
else
    # 4. Assemble beside the old app, then sign. Only codesign runs while unlocked.
    drop_leftovers "$APPS"
    # A name still taken (another user's, or not removable) must not be written into.
    if there "$NEW"; then NEW="$NEW.$$"; fi
    if there "$OLD"; then OLD="$OLD.$$"; fi
    # On any failure or interruption: lock the keychain, put the old app back, and drop the
    # new one, in this order: a removal that fails must not keep the old app away.
    # UNCHECKED: the app in place is the new one, not yet checked there.
    UNCHECKED=0
    cleanup() {
        trap '' INT TERM HUP
        "$SECURITY" lock-keychain "$KC" 2>/dev/null || true
        if [[ $UNCHECKED == 1 ]] && there "$APP" && ! there "$NEW"; then
            mv "$APP" "$NEW" || true
        fi
        UNCHECKED=0
        if recover "$APPS"; then echo "The older utter.app is back in place." >&2; fi
        rm -rf "$NEW" || echo "Could not remove $NEW; remove it yourself." >&2
        return 0
    }
    trap cleanup EXIT
    trap 'cleanup; exit 130' INT TERM HUP
    assemble "$NEW" "$EXE" "$VERSION"
    say "macOS opens a window that asks for a password. Type the one you chose for utter's" \
        "signing keychain (\"$(basename "${KC%.keychain-db}")\"), not your Mac's."
    signing=$("$CODESIGN" --force --options runtime --entitlements "$ROOT/packaging/utter.entitlements" \
        --identifier "$ID" --keychain "$KC" --sign "$SHA1" "$NEW" 2>&1) ||
        die "$signing
utter.app was not signed (see above).
If you forgot the password of the signing keychain, delete that keychain:
  security delete-keychain \"$KC\"
Then run ./install.sh again and choose a new password. You then have to allow utter in macOS again."
    "$SECURITY" lock-keychain "$KC"

    # 5. Check it, swap it in, and check it there.
    problem=$(check_signature "$NEW") || die "$problem"
    if [[ -e "$APP" ]]; then
        mv "$APP" "$OLD" ||
            die "could not replace $APP. If macOS says your terminal may not change apps, allow it under System Settings > Privacy & Security > App Management, then try again"
    fi
    UNCHECKED=1
    mv "$NEW" "$APP" || die "could not move the new app into place"
    problem=$(check_signature "$APP") || die "$problem; not installed"
    UNCHECKED=0
    trap - EXIT INT TERM HUP
    drop_leftovers "$APPS"
    good "utter $VERSION is installed: $APP"
fi
"$LSREGISTER" -f "$APP"

# 6. The `utter` command. An older `cargo install` of utter from its folder made one, too.
if cargo install --list 2>/dev/null | grep -E '^utter v[^ ]+ \(/.*/crates/utter\):$' >/dev/null; then
    cargo uninstall utter >/dev/null 2>&1 || true
fi
link_command

# 7. Put the new build to use when utter is running; a stopped utter stays stopped.
# Either way the login entry now names this app.
utter() { env -u UTTER_HOME "$APP/Contents/MacOS/utter" "$@"; }
SET_UP=0 PROBLEM="" RUNNING=0
if [[ -d "$HOME/.utter" ]]; then SET_UP=1; fi
# (Captured first: `print | grep -q` can fail on SIGPIPE under pipefail.)
printed=$("$LAUNCHCTL" print "gui/$(id -u)/$ID" 2>/dev/null) || printed=""
if [[ "$printed" =~ $'\n'[[:space:]]*pid\ =\ [0-9]+ ]]; then
    RUNNING=1
    utter restart | indent || PROBLEM="utter did not restart (see above); try \`utter restart\`"
else
    if [[ -n "$printed" ]]; then
        # Loaded but not running (Quit or `utter stop`): unload the old build's entry,
        # so nothing starts it until you do.
        utter stop >/dev/null || true
    fi
    # Point the entries at the new app without starting it.
    utter service refresh | indent || PROBLEM="utter's login entry was not updated (see above)"
fi

# 8. Never two copies: the one in the other folder goes, once nothing starts it any more.
# (utter writes its real path there, escaped for XML: `xml_escape` in service.rs.)
entry_moved() {
    local p program
    program=$(cd "$APP/Contents/MacOS" && /bin/pwd -P)/utter
    program=$(printf '%s' "$program" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' \
        -e 's/"/\&quot;/g' -e "s/'/\&apos;/g")
    for p in "$PLIST" "$SESSION_PLIST"; do
        [[ ! -e "$p" ]] || grep -F "<string>$program</string>" "$p" >/dev/null || return 1
    done
}
if ours "$OTHER"; then
    if ! entry_moved; then
        say "Kept the old copy $OTHER: the login entry still starts it."
        [[ -n "$PROBLEM" ]] || PROBLEM="utter's login entry was not updated"
    elif [[ ! -w "$OTHER_APPS" ]]; then
        say "There is an old copy, $OTHER, that you cannot remove; ask this Mac's administrator to."
    else
        "$LSREGISTER" -u "$OTHER" || true
        if rm -rf "$OTHER"; then
            say "Removed the old copy $OTHER."
        else
            say "Could not remove the old copy $OTHER; drag it to the Trash."
        fi
    fi
fi
if [[ -w "$OTHER_APPS" ]]; then drop_leftovers "$OTHER_APPS"; fi
[[ -z "$PROBLEM" ]] || die "$PROBLEM"

# 9. What is next (install.sh goes on by itself).
[[ -z "${UTTER_INSTALLER:-}" ]] || exit 0
echo
path_help
CMD=$(command_name)
if [[ $SET_UP == 0 ]]; then
    echo "Installed. Next: $CMD setup"
elif [[ $RUNNING == 0 ]]; then
    echo "utter is not running; \`$CMD start\` starts the new build."
fi
