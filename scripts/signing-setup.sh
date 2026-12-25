#!/bin/bash
# One-time setup of utter's code-signing identity in its own keychain.
#
# Creates ~/Library/Keychains/utter-signing.keychain-db with its own password, puts a new
# self-signed code-signing certificate "utter-dev" (RSA 2048, 10 years) in it, usable by
# codesign only, and locks it. The keychain is NOT added to your keychain search list, so
# other apps do not see it; utter's install passes its path to codesign. Then, after
# asking, it deletes an older "utter-dev" from the login keychain, if there is one.
#
# Run it in a terminal. It asks for a password, which is never put in any command's arguments.
# UTTER_SIGN_IDENTITY and UTTER_SIGN_KEYCHAIN change the name and the keychain file.
set -euo pipefail
umask 077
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

NAME="${UTTER_SIGN_IDENTITY:-utter-dev}"
KC="${UTTER_SIGN_KEYCHAIN:-$HOME/Library/Keychains/utter-signing.keychain-db}"
LOGIN="$HOME/Library/Keychains/login.keychain-db"
SSL=/usr/bin/openssl
SECURITY=$(tool /usr/bin/security)

# shellcheck source=scripts/look.sh
source "$(dirname "$0")/look.sh"

# Passwords never go into a command's arguments (other processes can read those):
# `security -i` reads the command, password included, on its input instead.
quote() { local v=${1//\\/\\\\}; printf '%s' "${v//\"/\\\"}"; }
sec_stdin() {
    # One command per call, so the exit status is that command's. Its messages never
    # repeat the command line.
    printf '%s\n' "$1" | "$SECURITY" -i >/dev/null
}

if [[ ! -t 0 && -z "$T" ]]; then
    echo "Run this in a terminal: it asks you to choose a password." >&2
    exit 1
fi

ask() {
    local a=""
    printf '%s%s [y/N] ' "$IN" "$1"
    read -r a || echo
    [[ "$a" == [yY] || "$a" == [yY][eE][sS] ]]
}

# install.sh has already said what happens and asked.
if [[ -n "${UTTER_INSTALLER:-}" ]]; then AGAIN="./install.sh"; else AGAIN="just signing-setup"; fi

if [[ -e "$KC" ]]; then
    echo "$KC already exists; nothing done." >&2
    echo "To start over: security delete-keychain \"$KC\"" >&2
    exit 1
fi

# Sets PW: asked twice, at least 8 characters, 3 tries.
choose_password() {
    local try again
    for try in 1 2 3; do
        [[ $try == 1 ]] || say "Try again ($try of 3)."
        PW="" again=""
        printf '%sChoose a password (nothing shows while you type): ' "$IN"
        IFS= read -r -s PW || { echo; return 1; }
        echo
        if [[ ${#PW} -lt 8 ]]; then
            say "That is too short: use at least 8 characters."
            continue
        fi
        printf '%sType it again: ' "$IN"
        IFS= read -r -s again || { echo; return 1; }
        echo
        [[ "$PW" != "$again" ]] || return 0
        say "The two are not the same."
    done
    return 1
}

say "macOS recognises utter by its signature, so the permissions you give it last across" \
    "updates. The signature is made on this Mac, and locked with a password you choose now:" \
    "  - at least 8 characters; it need not be your Mac's password" \
    "  - every update of utter asks for it, so keep it (a password manager is a good place)" \
    "  - neither the password nor the signing key leaves this Mac"
if [[ -z "${UTTER_INSTALLER:-}" ]]; then
    say "This makes $KC" "with a new self-signed certificate \"$NAME\" in it, which only signs code."
fi
OLD=$("$SECURITY" find-identity -p codesigning "$LOGIN" 2>/dev/null | grep -F "\"$NAME\"" || true)
if [[ -n "$OLD" ]]; then
    say "Your login keychain has an older \"$NAME\"; you are asked about deleting it at the end."
fi
if [[ -z "${UTTER_INSTALLER:-}" ]]; then
    ask "Continue?" || { echo "Nothing done."; exit 0; }
fi
# The keychain search list, to put back later. Read before anything is made: a list that
# could not be read must never be written back as an empty one.
SEARCH=()
LIST=$("$SECURITY" list-keychains -d user) || LIST=""
while IFS= read -r k; do
    if [[ -n "$k" ]]; then SEARCH+=("$k"); fi
done < <(printf '%s\n' "$LIST" | sed -e 's/^ *"//' -e 's/"$//')
if [[ ${#SEARCH[@]} -eq 0 ]]; then
    echo "Could not read your Mac's list of keychains, so nothing was changed. To try again, run: $AGAIN" >&2
    exit 1
fi
echo
if ! choose_password; then
    echo "No password chosen, so nothing was changed. To try again, run: $AGAIN" >&2
    exit 1
fi

TMP=$(mktemp -d)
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
sec_stdin "$(printf 'create-keychain -p "%s" "%s"' "$(quote "$PW")" "$(quote "$KC")")"
CREATED=1
"$SECURITY" list-keychains -d user -s "${SEARCH[@]}"
"$SECURITY" set-keychain-settings -l -u -t 300 "$KC"
sec_stdin "$(printf 'import "%s" -k "%s" -P "%s" -T /usr/bin/codesign' "$(quote "$TMP/id.p12")" "$(quote "$KC")" "$P12PW")"
sec_stdin "$(printf 'set-key-partition-list -S apple-tool:,apple: -k "%s" "%s"' "$(quote "$PW")" "$(quote "$KC")")"
"$SECURITY" lock-keychain "$KC"
unset PW P12PW

# ("NOT_TRUSTED" is expected for a self-signed certificate; codesign still uses it.)
"$SECURITY" find-identity -p codesigning "$KC" | grep -F "\"$NAME\"" >/dev/null || {
    echo "The new identity is not in the keychain." >&2
    exit 1
}
DONE=1
if [[ -n "$OLD" ]]; then
    echo
    echo "The older identity in the login keychain:"
    echo "$OLD"
    if ask "Delete it from the login keychain?"; then
        "$SECURITY" delete-identity -c "$NAME" "$LOGIN"
        echo "Deleted."
    else
        echo "Kept. Delete it later with: security delete-identity -c $NAME \"$LOGIN\""
    fi
fi
good "The signing identity is ready"
