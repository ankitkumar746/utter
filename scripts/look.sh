# shellcheck shell=bash
# How the install scripts look: headings, indented text, ticks. The scripts read this file
# in; it is not run by itself. Colour only in a terminal that has it, never with NO_COLOR,
# and never only colour: the words say it, too.

if [[ -t 1 && -z "${NO_COLOR:-}" && "${TERM:-dumb}" != dumb ]]; then
    BOLD=$'\033[1m' GREEN=$'\033[32m' GREY=$'\033[90m' OFF=$'\033[0m'
else
    BOLD="" GREEN="" GREY="" OFF=""
fi
# Before each line of text; under install.sh's "[1/5] " a bit more.
if [[ -n "${UTTER_INSTALLER:-}" ]]; then IN="      "; else IN="  "; fi

step() { # number title → a heading (the number only during install.sh)
    if [[ -n "${UTTER_INSTALLER:-}" ]]; then printf '\n%s[%s/5] %s%s\n' "$BOLD" "$1" "$2" "$OFF"; else printf '\n%s%s%s\n' "$BOLD" "$2" "$OFF"; fi
}
heading() { printf '\n%s%s%s\n' "$BOLD" "$*" "$OFF"; }
say() { printf "$IN%s\n" "$@"; } # one line for each argument
aside() { printf "$IN$GREY%s$OFF\n" "$@"; }
good() { printf "$IN${GREEN}✓${OFF} %s\n" "$*"; }
indent() { sed "s/^/$IN/"; }
