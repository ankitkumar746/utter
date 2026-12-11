#!/bin/bash
# One-time setup of utter's code-signing identity in its own keychain.
#
# Creates ~/Library/Keychains/utter-signing.keychain-db with its own password, puts a new
# self-signed code-signing certificate "utter-dev" (RSA 2048, 10 years) in it, usable by
# codesign only, and locks it. The keychain is NOT added to your keychain search list, so
# other apps do not see it; utter's install passes its path to codesign. Then, after
# asking, it deletes the old "utter-dev" from the login keychain.
#
# Run it in a terminal. It asks for a password, which is never put in any command's arguments.
# UTTER_SIGN_IDENTITY and UTTER_SIGN_KEYCHAIN change the name and the keychain file.
set -euo pipefail
umask 077

NAME="${UTTER_SIGN_IDENTITY:-utter-dev}"
KC="${UTTER_SIGN_KEYCHAIN:-$HOME/Library/Keychains/utter-signing.keychain-db}"
LOGIN="$HOME/Library/Keychains/login.keychain-db"
SSL=/usr/bin/openssl
SECURITY=/usr/bin/security

# Passwords never go into a command's arguments (other processes can read those):
# `security -i` reads the command, password included, on its input instead.
quote() { local v=${1//\\/\\\\}; printf '%s' "${v//\"/\\\"}"; }
sec_stdin() {
    # One command per call, so the exit status is that command's. Its messages never
    # repeat the command line.
    printf '%s\n' "$1" | "$SECURITY" -i >/dev/null
}

if [[ ! -t 0 ]]; then
    echo "Run this in a terminal: it asks you to choose a password." >&2
    exit 1
fi

ask() { local a; read -r -p "$1 [y/N] " a; [[ "$a" == y || "$a" == Y ]]; }

if [[ -e "$KC" ]]; then
    echo "$KC already exists; nothing done." >&2
    echo "To start over: security delete-keychain \"$KC\"" >&2
    exit 1
fi

echo "This will:"
echo "  1. create $KC with a password you choose"
echo "  2. create a new self-signed code-signing certificate \"$NAME\" in it (codesign only)"
echo "  3. lock it (it also locks itself after 5 minutes and on sleep)"
echo "  4. then ask before deleting the old \"$NAME\" from your login keychain"
ask "Continue?" || { echo "Nothing done."; exit 0; }

IFS= read -r -s -p "Choose a password for the new keychain: " PW; echo
IFS= read -r -s -p "Type it again: " PW2; echo
[[ "$PW" == "$PW2" ]] || { echo "The two passwords differ; nothing done." >&2; exit 1; }
[[ ${#PW} -ge 8 ]] || { echo "Use at least 8 characters; nothing done." >&2; exit 1; }
unset PW2

TMP=$(mktemp -d)
# On any failure: delete the temporary key files and lock the new keychain if it exists.
CREATED=0 DONE=0
# On any failure: delete the temporary key files, and a keychain this run created but
# did not finish (so a rerun starts clean); otherwise lock it.
cleanup() {
    rm -rf "$TMP"
    if [[ $CREATED == 1 && $DONE == 0 ]]; then
        "$SECURITY" delete-keychain "$KC" 2>/dev/null || true
        echo "Setup did not finish; the new keychain was removed. Nothing else changed." >&2
    elif [[ -e "$KC" ]]; then
        "$SECURITY" lock-keychain "$KC" 2>/dev/null || true
    fi
}
trap cleanup EXIT
trap 'cleanup; trap - EXIT; exit 130' INT TERM HUP
cat > "$TMP/cfg" <<CFG
[req]
distinguished_name=dn
x509_extensions=ext
prompt=no
[dn]
CN=$NAME
[ext]
basicConstraints=critical,CA:false
keyUsage=critical,digitalSignature
extendedKeyUsage=critical,codeSigning
subjectKeyIdentifier=hash
CFG
"$SSL" req -x509 -newkey rsa:2048 -nodes -days 3650 -config "$TMP/cfg" \
    -keyout "$TMP/key.pem" -out "$TMP/cert.pem" 2>/dev/null
P12PW=$("$SSL" rand -hex 16)
P12PW="$P12PW" "$SSL" pkcs12 -export -inkey "$TMP/key.pem" -in "$TMP/cert.pem" -name "$NAME" \
    -out "$TMP/id.p12" -passout env:P12PW

# Keep the keychain out of the search list: create it, then restore the list.
SEARCH=()
while IFS= read -r k; do SEARCH+=("$k"); done < <("$SECURITY" list-keychains -d user | sed -e 's/^ *"//' -e 's/"$//')
sec_stdin "$(printf 'create-keychain -p "%s" "%s"' "$(quote "$PW")" "$(quote "$KC")")"
CREATED=1
if ((${#SEARCH[@]})); then "$SECURITY" list-keychains -d user -s "${SEARCH[@]}"; else "$SECURITY" list-keychains -d user -s; fi
"$SECURITY" set-keychain-settings -l -u -t 300 "$KC"
sec_stdin "$(printf 'import "%s" -k "%s" -P "%s" -T /usr/bin/codesign' "$(quote "$TMP/id.p12")" "$(quote "$KC")" "$P12PW")"
sec_stdin "$(printf 'set-key-partition-list -S apple-tool:,apple: -k "%s" "%s"' "$(quote "$PW")" "$(quote "$KC")")"
"$SECURITY" lock-keychain "$KC"
unset PW P12PW

echo
echo "New identity:"
"$SECURITY" find-identity -p codesigning "$KC" | grep "\"$NAME\""
DONE=1
echo "(\"NOT_TRUSTED\" is expected for a self-signed certificate; codesign still uses it.)"

echo
OLD=$("$SECURITY" find-identity -p codesigning "$LOGIN" | grep "\"$NAME\"" || true)
if [[ -n "$OLD" ]]; then
    echo "Old identity in the login keychain:"
    echo "$OLD"
    if ask "Delete it from the login keychain?"; then
        "$SECURITY" delete-identity -c "$NAME" "$LOGIN"
        echo "Deleted."
    else
        echo "Kept. Delete it later with: security delete-identity -c $NAME \"$LOGIN\""
    fi
else
    echo "No old \"$NAME\" in the login keychain."
fi
echo "Done."
