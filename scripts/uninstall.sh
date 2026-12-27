#!/bin/bash
# Removes utter (`utter uninstall`, `just uninstall`): the login service, the permissions
# macOS gave utter, the app, the `utter` command, and ~/.utter (models, settings, history,
# client tokens). Asks first, then asks about the signing keychain.
#
#   scripts/uninstall.sh          asks (no terminal: removes nothing)
#   scripts/uninstall.sh --yes    asks nothing, and keeps the signing keychain
#   scripts/uninstall.sh --yes --delete-keychain
#                                 asks nothing, and deletes it too, if it has utter's own name
#                                 (utter's window, which has a box to tick for it)
#
# The utter program carries this file, so it must not need any other file of the repo.
set -euo pipefail
umask 022
# With CDPATH set, `cd` could go to another folder.
unset CDPATH

# Tests set UTTER_TEST_DIR: every tool and every folder outside HOME then comes from there (a
# missing stand-in is an error), so a test can never reach this Mac's own.
T="${UTTER_TEST_DIR:-}"
if [[ -n "$T" && "$HOME/" != "$T"/* ]]; then
    echo "UTTER_TEST_DIR is set, but HOME is not inside it" >&2
    exit 1
fi
tool() { if [[ -n "$T" ]]; then echo "$T/bin/${1##*/}"; else echo "$1"; fi; }
LAUNCHCTL=$(tool /bin/launchctl)
TCCUTIL=$(tool /usr/bin/tccutil)
SECURITY=$(tool /usr/bin/security)
GETCONF=$(tool /usr/bin/getconf)
DEFAULTS=$(tool /usr/bin/defaults)
LSREGISTER=$(tool /System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister)
SYSTEM_APPS="$T/Applications"
BREW_BIN="${T:-/opt}/homebrew/bin"
PATH=/usr/bin:/bin:/usr/sbin:/sbin
ID=local.utter

APPS=("$SYSTEM_APPS" "$HOME/Applications")
LINKS=("$BREW_BIN/utter" "$HOME/.cargo/bin/utter" "$HOME/.local/bin/utter")
PLIST="$HOME/Library/LaunchAgents/$ID.plist"
SESSION_PLIST="$HOME/.utter/state/$ID.plist"
KC="${UTTER_SIGN_KEYCHAIN:-$HOME/Library/Keychains/utter-signing.keychain-db}"

YES=0
DELETE_KC=0
case "$#:$*" in
    0:) ;;
    1:--yes) YES=1 ;;
    "2:--yes --delete-keychain") YES=1 DELETE_KC=1 ;;
    *) echo "utter uninstall: the options are --yes (ask nothing, keep the signing keychain) and --yes --delete-keychain" >&2; exit 2 ;;
esac
if [[ $EUID -eq 0 ]]; then
    echo "utter uninstall: run this as yourself, not with sudo" >&2
    exit 1
fi

ask() { # question → 0 for yes; no terminal means no
    local a=""
    [[ -t 0 || -n "$T" ]] || return 1
    printf '%s [y/N] ' "$1"
    read -r a || echo
    [[ "$a" == [yY] || "$a" == [yY][eE][sS] ]]
}
there() { [[ -e "$1" || -L "$1" ]]; }
# Whether APP is utter.app (by its ID) and belongs to this user.
ours() {
    [[ -d "$1" && ! -L "$1" && -O "$1" ]] &&
        [[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$1/Contents/Info.plist" 2>/dev/null)" == "$ID" ]]
}
# Whether LINK is utter's own: a link to utter.app in one of the two Applications folders.
own_link() {
    [[ -L "$1" ]] || return 1
    case "$(readlink "$1")" in
        "${APPS[0]}/utter.app/Contents/MacOS/utter" | "${APPS[1]}/utter.app/Contents/MacOS/utter") return 0 ;;
    esac
    return 1
}
loaded() { "$LAUNCHCTL" print "gui/$(id -u)/$ID" >/dev/null 2>&1; }

# 1. Say what goes, and ask once.
APP=""
echo "This removes utter from this Mac:"
echo "  - its login service (utter stops now, and no longer starts at login)"
echo "  - the permissions you gave utter in macOS"
for dir in "${APPS[@]}"; do
    if ours "$dir/utter.app"; then
        APP="$dir/utter.app"
        echo "  - $dir/utter.app"
    fi
done
for link in "${LINKS[@]}"; do
    if own_link "$link"; then echo "  - the \`utter\` command, $link"; fi
done
if there "$HOME/.utter"; then
    echo "  - ~/.utter: speech models, settings, recent dictations, and the tokens of other apps"
fi
echo "  - the small files macOS keeps for it (caches and preferences)"
echo "It cannot be undone."
echo
if [[ $YES == 0 ]] && ! ask "Remove all of this?"; then
    if [[ ! -t 0 && -z "$T" ]]; then
        echo "Nothing was removed: there is no terminal to ask in. Add --yes to remove it without asking." >&2
        exit 1
    fi
    echo "Nothing was removed."
    exit 0
fi

LEFT=0 # 1: something could not be removed

# 2. The login service: its login entry, its this-session-only entry, or a loaded job.
if there "$PLIST" || there "$SESSION_PLIST" || loaded; then
    "$LAUNCHCTL" bootout "gui/$(id -u)/$ID" 2>/dev/null || true
    # utter may finish a job first (15 s), and launchd waits up to 30 s for it.
    for ((i = 0; i < 35; i++)); do
        loaded || break
        sleep 1
    done
    rm -f "$PLIST" "$SESSION_PLIST"
    if loaded; then
        echo "utter is still running; log out to end it."
        LEFT=1
    else
        echo "Stopped utter and removed its login service."
    fi
fi

# 3. The permissions. tccutil only knows an app that macOS can find, so when utter.app is
# already gone, an empty app with its ID stands in for a moment. It cannot be in the
# temporary folder: tccutil does not find apps there (tried on macOS 27.3).
STUB=""
remove_stub() {
    [[ -n "$STUB" ]] || return 0
    "$LSREGISTER" -u "$STUB/utter.app" 2>/dev/null || true
    rm -rf "$STUB"
    STUB=""
}
trap remove_stub EXIT
trap 'remove_stub; exit 130' INT TERM HUP
make_stub() {
    # (`set -e` does not work in here: the caller tests the result.)
    mkdir -p "$HOME/Library/Caches" || return 1
    STUB=$(mktemp -d "$HOME/Library/Caches/utter-uninstall.XXXXXX") || return 1
    mkdir -p "$STUB/utter.app/Contents/MacOS" || return 1
    cp /usr/bin/true "$STUB/utter.app/Contents/MacOS/utter" || return 1
    cat > "$STUB/utter.app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>$ID</string>
<key>CFBundleExecutable</key><string>utter</string>
<key>CFBundleName</key><string>utter</string>
<key>CFBundlePackageType</key><string>APPL</string>
</dict></plist>
PLIST
}
reset_permissions() {
    if [[ -z "$APP" ]]; then make_stub || return 1; fi
    "$LSREGISTER" -f "${APP:-$STUB/utter.app}" || return 1
    "$TCCUTIL" reset All "$ID" >/dev/null
}
RESET=1
if reset_permissions; then
    echo "Reset the permissions you gave utter."
else
    RESET=0 LEFT=1
fi
remove_stub

# 4. The app, and leftovers of an interrupted install.
for dir in "${APPS[@]}"; do
    app="$dir/utter.app"
    if ours "$app"; then
        "$LSREGISTER" -u "$app" 2>/dev/null || true
        if [[ -w "$dir" ]] && rm -rf "$app"; then
            echo "Removed $app."
        else
            echo "Could not remove $app; drag it to the Trash."
            LEFT=1
        fi
    elif there "$app"; then
        echo "Left $app alone: it is another app, or another user's."
    fi
    for part in "$dir"/.utter.app.new "$dir"/.utter.app.new.* "$dir"/.utter.app.old "$dir"/.utter.app.old.*; do
        if [[ -O "$part" && -w "$dir" ]] && ! rm -rf "$part"; then
            echo "Could not remove $part."
            LEFT=1
        fi
    done
done

# 5. The command (only utter's own links).
for link in "${LINKS[@]}"; do
    if own_link "$link"; then
        if rm -f "$link"; then echo "Removed $link."; else LEFT=1; fi
    elif [[ "$link" == "$HOME/.cargo/bin/utter" ]] && there "$link"; then
        echo "Left $link alone: it is not a link to utter.app (an older \`cargo install\`?)."
        echo "Remove it with: cargo uninstall utter   (or rm $link)"
    elif there "$link"; then
        echo "Left $link alone: it is not utter's link."
    fi
done

# 6. utter's own folder: models, settings, recent dictations, client tokens (the user's
# decision 2026-12-11: uninstall removes everything).
if [[ -L "$HOME/.utter" ]]; then
    echo "~/.utter is a link to $(readlink "$HOME/.utter"): removed the link, not that folder."
    rm -f "$HOME/.utter"
elif there "$HOME/.utter"; then
    if rm -rf "$HOME/.utter"; then
        echo "Deleted ~/.utter (models, settings, recent dictations, client tokens)."
    else
        echo "Could not delete ~/.utter (models, settings, recent dictations, client tokens)."
        LEFT=1
    fi
fi

# 7. What macOS keeps for utter: the graphics caches of the app and its worker, and the
# app's preferences. Only these exact names: other apps' IDs may start the same way.
CACHES=$("$GETCONF" DARWIN_USER_CACHE_DIR 2>/dev/null) || CACHES=""
CACHES=${CACHES%/}
if [[ "$CACHES" == /?* && -d "$CACHES" ]]; then
    for name in "$ID" "$ID.worker"; do
        if there "$CACHES/$name" && ! rm -rf "${CACHES:?}/$name"; then
            echo "Could not remove $CACHES/$name."
            LEFT=1
        fi
    done
fi
# Fails when there are none.
"$DEFAULTS" delete "$ID" >/dev/null 2>&1 || true

# 8. The signing keychain (only needed to install utter again). One with another file name
# (UTTER_SIGN_KEYCHAIN) may hold more than utter's key: only the user deletes that.
delete_keychain() { # whether the user wants that
    [[ "${KC##*/}" == utter-signing.keychain-db ]] || return 1
    [[ $DELETE_KC == 0 ]] || return 0
    [[ $YES == 0 ]] && ask "Also delete utter's signing keychain, $KC? Only installing utter needs it."
}
if [[ -e "$KC" ]]; then
    if delete_keychain; then
        if "$SECURITY" delete-keychain "$KC"; then
            echo "Deleted the signing keychain."
        else
            echo "Could not delete utter's signing keychain. To try again: security delete-keychain \"$KC\""
            LEFT=1
        fi
    else
        echo "Kept utter's signing keychain. To delete it: security delete-keychain \"$KC\""
    fi
fi

if [[ $RESET == 0 ]]; then
    echo
    echo "One thing is left: macOS did not reset utter's permissions. Do it by hand:"
    echo "  1. Open System Settings > Privacy & Security."
    echo "  2. Open Microphone, then Input Monitoring, then System & App"
    echo "     Protection Override (Accessibility before macOS 27.3)."
    echo "  3. If utter is in the list, select it and click the minus button (-) under the"
    echo "     list. If there is no such button, switch utter off."
fi
if [[ $LEFT == 0 ]]; then echo "utter is removed."; fi
echo "Not removed: the folder you cloned utter into (about 0.6 GB once built), and the build tools from Homebrew."
exit $LEFT
