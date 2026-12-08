#!/bin/sh
# Run from the host scheduler or event bridge, never from the agent's prompt.
set -eu

if [ -n "${BOTINUUM_NOTIFY:-}" ]; then
    case "$BOTINUUM_NOTIFY" in
        /*) test -x "$BOTINUUM_NOTIFY" || { echo "Notifier non exécutable." >&2; exit 2; } ;;
        *) echo "BOTINUUM_NOTIFY doit être un chemin absolu." >&2; exit 2 ;;
    esac
fi

run_exit=0
output=$("${BOTINUUM_BIN:-botinuum}" bot wake "$@" --json) || run_exit=$?
notify_exit=0
if [ -n "$output" ]; then
    printf '%s\n' "$output"
    if [ -n "${BOTINUUM_NOTIFY:-}" ]; then
        case "$output" in
            *'"status":"succeeded"'*|*'"status":"failed"'*|*'"status":"precheck_error"'*)
                printf '%s\n' "$output" | "$BOTINUUM_NOTIFY" || notify_exit=$?
                ;;
        esac
    fi
fi
if [ "$run_exit" -ne 0 ]; then
    exit "$run_exit"
fi
exit "$notify_exit"
