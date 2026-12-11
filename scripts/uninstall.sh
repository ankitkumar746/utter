#!/bin/bash
# Removes utter (`just uninstall`): the login service, utter's macOS permissions, the
# app, and the `utter` command link. Asks before deleting the signing keychain and
# before deleting ~/.utter (models, settings, history, client tokens).
set -euo pipefail
umask 022

LAUNCHCTL=/bin/launchctl
TCCUTIL=/usr/bin/tccutil
SECURITY=/usr/bin/security
LSREGISTER=/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister
ID=local.utter

APPS="$HOME/Applications"
APP="$APPS/utter.app"
EXE="$APP/Contents/MacOS/utter"
PLIST="$HOME/Library/LaunchAgents/$ID.plist"
LINK="$HOME/.cargo/bin/utter"
KC="${UTTER_SIGN_KEYCHAIN:-$HOME/Library/Keychains/utter-signing.keychain-db}"

ask() { # question → 0 for yes; no terminal means no
    local answer
    [[ -t 0 ]] || return 1
    read -r -p "$1 [y/N] " answer
    [[ "$answer" == y || "$answer" == Y ]]
}

# 1. Preflight: make sure macOS knows the app, so its permissions can be reset below.
if [[ -d "$APP" ]]; then
    "$LSREGISTER" -f "$APP"
fi

# 2. The login service (only when this user's plist exists; it names the service).
if [[ -e "$PLIST" ]]; then
    if [[ -x "$EXE" ]] && "$EXE" service uninstall; then
        :
    else
        "$LAUNCHCTL" bootout "gui/$(id -u)/$ID" 2>/dev/null || true
        for _ in 1 2 3 4 5 6 7 8 9 10; do
            "$LAUNCHCTL" print "gui/$(id -u)/$ID" >/dev/null 2>&1 || break
            sleep 1
        done
        rm -f "$PLIST"
    fi
    echo "Removed the login service."
fi

# 3. Permissions (microphone, Accessibility, Input Monitoring) granted to utter.
if [[ -d "$APP" ]]; then
    "$TCCUTIL" reset All "$ID" || {
        echo "utter uninstall: could not reset utter's permissions; the app was kept." >&2
        echo "Remove utter under System Settings > Privacy & Security, then run this again." >&2
        exit 1
    }
fi

# 4. The app, leftovers of an interrupted install, and the command link (only ours).
if [[ -d "$APP" ]]; then
    rm -rf "$APP"
    echo "Removed $APP."
else
    echo "$APP is not installed. If utter is still listed under System Settings >"
    echo "Privacy & Security (Microphone, Accessibility, Input Monitoring), remove it there."
fi
rm -rf "$APPS/.utter.app.new" "$APPS/.utter.app.old"
if [[ -L "$LINK" && "$(readlink "$LINK")" == "$EXE" ]]; then
    rm -f "$LINK"
    echo "Removed $LINK."
elif [[ -e "$LINK" || -L "$LINK" ]]; then
    echo "Left $LINK alone: it is not a link to utter.app (an older \`cargo install\`?)."
    echo "Remove it with: cargo uninstall utter   (or rm $LINK)"
fi

# 5. The signing keychain (only needed to install utter again).
if [[ -e "$KC" ]] && ask "Also delete the signing keychain $KC?"; then
    "$SECURITY" delete-keychain "$KC"
    echo "Deleted the signing keychain."
fi

# 6. utter's own folder.
if [[ -d "$HOME/.utter" ]]; then
    if ask "Also delete ~/.utter (downloaded models, settings, recent dictations, client tokens)?"; then
        rm -rf "$HOME/.utter"
        echo "Deleted ~/.utter."
    else
        echo "Kept ~/.utter. Delete it any time with: rm -rf ~/.utter"
    fi
fi
