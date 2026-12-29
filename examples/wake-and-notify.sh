#!/bin/sh
# Run from the host scheduler or event bridge, never from the agent's prompt.
set -eu

if [ -n "${BOTINUUM_NOTIFY:-}" ]; then
    command -v jq >/dev/null 2>&1 || { echo "jq est requis pour filtrer le résumé JSON de notification." >&2; exit 2; }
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
        # Match the top-level status only, not a nested pre-check command
        # status, and never forward its captured stdout/stderr to the bridge.
        if printf '%s\n' "$output" | jq -e 'type == "object" and (.status == "succeeded" or .status == "failed" or .status == "precheck_error")' >/dev/null; then
            printf '%s\n' "$output" | jq -c 'del(.precheck.command.stdout, .precheck.command.stderr)' | "$BOTINUUM_NOTIFY" || notify_exit=$?
        fi
    fi
fi
if [ "$run_exit" -ne 0 ]; then
    exit "$run_exit"
fi
exit "$notify_exit"
