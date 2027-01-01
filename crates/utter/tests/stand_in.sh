#!/bin/bash
# Stands in for every tool the install scripts run (launchctl, tccutil, security, brew, …)
# and for the built program. The tests copy it to $UTTER_TEST_DIR/bin/<tool>; it answers by
# the name it was started as, and writes each call to $UTTER_TEST_DIR/calls. It only ever
# touches files inside $UTTER_TEST_DIR.
set -u
T=${UTTER_TEST_DIR:?}
me=${0##*/}
echo "$me $*" >> "$T/calls"
# A test makes `<tool>` (or `<tool>-<first argument>`) fail with a file of that name.
if [[ -e "$T/fail/$me" || -e "$T/fail/$me-${1:-}" ]]; then
    echo "$me: told to fail" >&2
    exit 64
fi
# $T/interrupt holds a call (`codesign --force`) during which the user presses Ctrl-C: the
# script that made it gets the signal (the outermost one, not a subshell of it).
if [[ -e "$T/interrupt" && "$me $*" == *"$(cat "$T/interrupt")"* ]]; then
    p=$PPID
    while up=$(ps -o ppid= -p "$p" | tr -d ' ') && ps -o command= -p "$up" | grep -q bundle.sh; do p=$up; done
    kill -INT "$p"
fi
label=local.utter
# Where the signature of an app is kept: the certificate's SHA-1, or `changed`.
signature=Contents/_CodeSignature/CodeResources

case "$me" in
launchctl) # $T/loaded holds what `print` shows while the service is loaded
    case "$1" in
        print) cat "$T/loaded" 2>/dev/null || exit 113 ;;
        bootout) rm -f "$T/loaded" ;;
    esac ;;
lsregister) # $T/registered lists the apps macOS knows
    case "$1" in
        -f) echo "$2" >> "$T/registered" ;;
        -u) grep -vxF "$2" "$T/registered" > "$T/registered.new"; mv "$T/registered.new" "$T/registered" ;;
    esac ;;
tccutil) # like the real one: only for an app that is registered and there
    while IFS= read -r app; do
        # The real one does not find an app in the temporary folder.
        [[ "$app" == "${TMPDIR%/}"/utter* ]] && continue
        if grep -q "<string>$3</string>" "$app/Contents/Info.plist" 2>/dev/null; then
            echo "Successfully reset $2 approval status for $3"
            exit 0
        fi
    done < <(cat "$T/registered" 2>/dev/null)
    echo "tccutil: No such bundle identifier \"$3\"" >&2
    exit 64 ;;
security)
    case "$1" in
        list-keychains) # -s sets the list
            if [[ "$*" != *" -s"* ]]; then
                if [[ -e "$T/keychain-list" ]]; then cat "$T/keychain-list"; exit "$(cat "$T/keychain-list-exit" 2>/dev/null || echo 0)"; fi
                echo "    \"$HOME/Library/Keychains/login.keychain-db\""
            fi ;;
        find-identity)
            if [[ -e "${!#}" ]] && grep -q identity "${!#}"; then
                echo '  1) 0123456789ABCDEF0123456789ABCDEF01234567 "utter-dev" (CSSMERR_TP_NOT_TRUSTED)'
            fi ;;
        delete-keychain) rm -f "$2" ;;
        -i)
            line=$(cat)
            echo "$line" >> "$T/security-input"
            case "$line" in
                create-keychain*) mkdir -p "$HOME/Library/Keychains"; : > "$HOME/Library/Keychains/utter-signing.keychain-db" ;;
                import*) echo identity > "$HOME/Library/Keychains/utter-signing.keychain-db" ;;
            esac ;;
    esac ;;
codesign)
    app=${!#}
    # A path in $T/bad-signature does not verify.
    if [[ "$1" == --verify ]] && grep -qxF "$app" "$T/bad-signature" 2>/dev/null; then
        echo "$app: invalid signature" >&2
        exit 1
    fi
    case "$1" in
        --force)
            echo "$app: replacing existing signature" >&2
            while [[ $# -gt 1 && "$1" != --sign ]]; do shift; done
            mkdir -p "$app/${signature%/*}"
            printf '%s' "$2" | tr 'A-F' 'a-f' > "$app/$signature" ;;
        --verify)
            sha1=$(cat "$app/$signature" 2>/dev/null || echo changed)
            [[ "$sha1" != changed ]] || exit 1
            for arg in "$@"; do
                [[ "$arg" != -R=* || "$arg" == "-R=identifier \"$label\" and certificate leaf = H\"$sha1\"" ]] || exit 3
            done ;;
    esac
    # Whoever signs an app also writes this text: it names the right certificate for any app.
    case "$*" in
        "-d -r- "*) echo 'designated => identifier "local.utter" and certificate leaf = H"0123456789abcdef0123456789abcdef01234567"' ;;
        "-dv "*) echo 'CodeDirectory v=20500 size=1 flags=0x10000(runtime) hashes=1+7 location=embedded' >&2 ;;
    esac ;;
git) # $T/commit: this folder's commit (none: not a git folder); $T/older: those it comes after
    case "$*" in
        *rev-parse*) cat "$T/commit" 2>/dev/null || exit 128 ;;
        *status*) cat "$T/changes" 2>/dev/null ;;
        *merge-base*) # --is-ancestor A B
            a=${*: -2:1} b=${!#}
            if [[ "$b" == "$(cat "$T/commit")" ]]; then grep -qxF "$a" "$T/older" 2>/dev/null; else grep -qxF "$b" "$T/newer" 2>/dev/null; fi
            exit $? ;;
        *diff*) cat "$T/changes" 2>/dev/null ;;
    esac ;;
sysctl) echo 1 ;;
uname) echo arm64 ;;
getconf) # DARWIN_USER_CACHE_DIR
    if [[ -e "$T/getconf" ]]; then cat "$T/getconf"; else echo "$T/cache/"; fi ;;
defaults) ;;
open) echo "WINDOW OPENS HERE" ;;
rm) # only where a test puts it: a removal that names $T/rm-fails fails
    if [[ "$*" == *"$(cat "$T/rm-fails")"* ]]; then
        echo "rm: told to fail" >&2
        exit 1
    fi
    exec /bin/rm "$@" ;;
xcode-select) echo /Library/Developer/CommandLineTools ;;
brew)
    case "$*" in
        "install cmake") cp "$0" "$T/homebrew/bin/cmake" ;;
        "install rustup") mkdir -p "$T/homebrew/opt/rustup/bin"; cp "$0" "$T/homebrew/opt/rustup/bin/cargo" ;;
    esac ;;
cargo)
    case "$1" in
        install) cat "$T/cargo-installed" 2>/dev/null ;;
        uninstall) rm -f "$HOME/.cargo/bin/utter" ;;
        build)
            echo "   Compiling libc v0.2.191" >&2
            if [[ -e "$T/broken-code" ]]; then echo "error: it does not compile" >&2; exit 101; fi
            mkdir -p "$T/target/release"
            # The "program": this script, with the version the test asks for.
            { cat "$0"; echo "# $(cat "$T/version" 2>/dev/null)"; } > "$T/target/release/utter"
            chmod 755 "$T/target/release/utter" ;;
    esac ;;
utter)
    entry="$HOME/Library/LaunchAgents/$label.plist"
    # As utter writes it: the program's real path, escaped for XML.
    point_here() {
        [[ -e "$entry" ]] || return 0
        real=$(cd "${0%/*}" && /bin/pwd -P)/utter
        real=$(printf '%s' "$real" | sed -e 's/&/\&amp;/g' -e 's/</\&lt;/g' -e 's/>/\&gt;/g' -e 's/"/\&quot;/g' -e "s/'/\&apos;/g")
        printf '<plist version="1.0">\n<dict>\n\t<key>Label</key>\n\t<string>%s</string>\n\t<key>ProgramArguments</key>\n\t<array>\n\t\t<string>%s</string>\n\t\t<string>daemon</string>\n\t\t<string>--launchd</string>\n\t</array>\n</dict>\n</plist>\n' "$label" "$real" > "$entry"
    }
    case "$*" in
        --version) echo "utter $(tail -1 "$0" | cut -c3-)" ;;
        restart | "service refresh") point_here ;;
        stop) rm -f "$T/loaded" ;;
        setup) echo "SETUP IN THE TERMINAL" ;;
        "service await-model") exit "$(cat "$T/model" 2>/dev/null || echo 0)" ;;
    esac ;;
esac
exit 0
