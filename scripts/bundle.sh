#!/bin/bash
# Builds, signs and installs ~/Applications/utter.app (`just install`).
#
#   scripts/bundle.sh                         build, sign, install, restart a running utter
#   scripts/bundle.sh --assemble-only APP EXE VERSION
#                                             only lay out an unsigned bundle (for tests)
#
# Signing uses the identity from `just signing-setup`, in its own keychain; macOS asks for
# that keychain's password. Only codesign runs while the keychain is unlocked.
# UTTER_SIGN_IDENTITY and UTTER_SIGN_KEYCHAIN override the name and the keychain file.
set -euo pipefail
umask 022

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SECURITY=/usr/bin/security
CODESIGN=/usr/bin/codesign
LAUNCHCTL=/bin/launchctl
LSREGISTER=/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister
ID=local.utter

die() { echo "utter install: $*" >&2; exit 1; }

# Lays out APP (which must not exist) with EXE as its program, for VERSION.
assemble() {
    local app=$1 exe=$2 version=$3
    [[ -e "$app" ]] && die "$app already exists"
    [[ "$version" =~ ^[0-9A-Za-z.+-]+$ ]] || die "odd version: $version"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    sed "s/@VERSION@/$version/g" "$ROOT/packaging/Info.plist.in" > "$app/Contents/Info.plist"
    cp "$ROOT/packaging/AppIcon.icns" "$app/Contents/Resources/AppIcon.icns"
    cp "$exe" "$app/Contents/MacOS/utter"
    chmod 755 "$app/Contents/MacOS/utter"
}

if [[ "${1:-}" == "--assemble-only" ]]; then
    [[ $# -eq 4 ]] || die "usage: bundle.sh --assemble-only APP EXE VERSION"
    assemble "$2" "$3" "$4"
    exit 0
fi

IDENTITY="${UTTER_SIGN_IDENTITY:-utter-dev}"
KC="${UTTER_SIGN_KEYCHAIN:-$HOME/Library/Keychains/utter-signing.keychain-db}"
APPS="$HOME/Applications"
APP="$APPS/utter.app"
NEW="$APPS/.utter.app.new"
OLD="$APPS/.utter.app.old"
LINK="$HOME/.cargo/bin/utter"

# 1. ~/Applications must not be changeable by other users (the login service refuses).
# Like /Applications, the admin group may change it: admins can become root anyway.
mkdir -p "$APPS"
if [[ -n "$(/usr/bin/find -L "$APPS" -maxdepth 0 \( -perm +002 -o \( -perm +020 ! -group admin \) \))" ]]; then
    ls -ld "$APPS"
    [[ -t 0 ]] || die "$APPS can be changed by other users; run \`chmod go-w $APPS\` and try again"
    read -r -p "Remove group/other write from $APPS? [y/N] " answer
    [[ "$answer" == y || "$answer" == Y ]] || die "not installed: $APPS can be changed by other users"
    chmod go-w "$APPS"
fi

# 2. The signing identity: exactly one, by its SHA-1 (no ad-hoc fallback).
[[ -e "$KC" ]] || die "no signing keychain at $KC; run \`just signing-setup\` first"
matches=$("$SECURITY" find-identity -p codesigning "$KC" | grep -F "\"$IDENTITY\"" || true)
[[ $(printf '%s\n' "$matches" | grep -c . || true) -eq 1 ]] ||
    die "expected one \"$IDENTITY\" in $KC; run \`just signing-setup\` first"
SHA1=$(printf '%s\n' "$matches" | awk '{print $2}')
[[ "$SHA1" =~ ^[0-9A-F]{40}$ ]] || die "could not read the identity's fingerprint"

# 3. Build (engine settings from the shell cleared, so the installed program is the tested one).
(cd "$ROOT" && env -u TRANSCRIBE_DIR -u CMAKE_ARGS -u TRANSCRIBE_CMAKE_ARGS \
    cargo build --release --locked -p utter --bin utter --target-dir "$ROOT/target")
EXE="$ROOT/target/release/utter"
VERSION=$("$EXE" --version | awk '{print $2}')

# 4. Assemble beside the old bundle, then sign. Only codesign runs while unlocked.
# An install cut off during the swap may have left only the old bundle: put it back.
if [[ ! -e "$APP" && -e "$OLD" ]]; then mv "$OLD" "$APP"; fi
rm -rf "$NEW" "$OLD"
assemble "$NEW" "$EXE" "$VERSION"
# On any failure or interruption: lock the keychain, drop the new bundle, and put the
# old one back if the swap below was cut off half-way.
cleanup() {
    "$SECURITY" lock-keychain "$KC" 2>/dev/null || true
    rm -rf "$NEW"
    if [[ ! -e "$APP" && -e "$OLD" ]]; then mv "$OLD" "$APP"; fi
}
trap cleanup EXIT
trap 'cleanup; exit 130' INT TERM HUP
echo "Signing utter.app (macOS asks for the utter signing keychain's password)..."
"$CODESIGN" --force --options runtime --entitlements "$ROOT/packaging/utter.entitlements" \
    --identifier "$ID" --keychain "$KC" --sign "$SHA1" "$NEW"
"$SECURITY" lock-keychain "$KC"

# 5. Verify the signature, the requirement (this exact certificate) and hardened runtime.
"$CODESIGN" --verify --strict "$NEW" || die "the new bundle does not verify"
req=$("$CODESIGN" -d -r- "$NEW" 2>&1 | grep '^designated =>' || true)
sha1_lower=$(printf '%s' "$SHA1" | tr 'A-F' 'a-f')
[[ "$req" == *"identifier \"$ID\""* && "$req" == *"certificate leaf = H\"$sha1_lower\""* ]] ||
    die "unexpected signing requirement: $req"
# Captured first: `| grep -q` would end codesign early (SIGPIPE) and fail under pipefail.
details=$("$CODESIGN" -dv "$NEW" 2>&1)
[[ "$details" == *"CodeDirectory v="*"(runtime)"* ]] || die "hardened runtime is not on"

# 6. Swap into place (rolled back if the second rename fails), register with macOS.
if [[ -e "$APP" ]]; then mv "$APP" "$OLD"; fi
mv "$NEW" "$APP" || die "could not move the new bundle into place"
trap - EXIT INT TERM HUP
rm -rf "$OLD"
"$LSREGISTER" -f "$APP"

# 7. The `utter` command is a link into the app (atomic replace).
installed=$(cargo install --list 2>/dev/null || true)
if [[ "$installed" == "utter v"* || "$installed" == *$'\n'"utter v"* ]]; then
    cargo uninstall utter >/dev/null 2>&1 || true
fi
mkdir -p "$(dirname "$LINK")"
ln -sfn "$APP/Contents/MacOS/utter" "$LINK.new"
mv -f "$LINK.new" "$LINK"

echo "Installed $APP (version $VERSION)."

# 8. Put the new build to use when utter is running; a stopped utter stays stopped.
# (Captured first: `print | grep -q` can fail on SIGPIPE under pipefail.)
printed=$("$LAUNCHCTL" print "gui/$(id -u)/$ID" 2>/dev/null) || printed=""
if [[ "$printed" =~ $'\n'[[:space:]]*pid\ =\ [0-9]+ ]]; then
    "$APP/Contents/MacOS/utter" restart
else
    if [[ -n "$printed" ]]; then
        # Loaded but not running (Quit or `utter stop`): unload the old build's entry,
        # so nothing starts it until you do.
        "$APP/Contents/MacOS/utter" stop >/dev/null
    fi
    # Point the entries at the new app without starting it.
    "$APP/Contents/MacOS/utter" service refresh
    echo "utter is not running; \`utter start\` starts the new build."
fi
