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
    case "$*" in
        "-d -r- "*) echo 'designated => identifier "local.utter" and certificate leaf = H"0123456789abcdef0123456789abcdef01234567"' ;;
        "-dv "*) echo 'CodeDirectory v=20500 size=1 flags=0x10000(runtime) hashes=1+7 location=embedded' >&2 ;;
    esac ;;
sysctl) echo 1 ;;
uname) echo arm64 ;;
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
            mkdir -p "$T/target/release"
            # The "program": this script, with the version the test asks for.
            { cat "$0"; echo "# $(cat "$T/version" 2>/dev/null)"; } > "$T/target/release/utter"
            chmod 755 "$T/target/release/utter" ;;
    esac ;;
utter)
    entry="$HOME/Library/LaunchAgents/$label.plist"
    point_here() { if [[ -e "$entry" ]]; then echo "<string>$0</string>" > "$entry"; fi; }
    case "$*" in
        --version) echo "utter $(tail -1 "$0" | cut -c3-)" ;;
        restart | "service refresh") point_here ;;
        stop) rm -f "$T/loaded" ;;
        setup) echo "SETUP RUNS HERE" ;;
    esac ;;
esac
exit 0
