#!/usr/bin/env bash
# Sends nothing from your code: it asks Fly.io to destroy this environment's app.
#
# openOrchestra stop script, ready-made for Fly.io and paired with the Fly
# start script. A copy of it is taken when the environment starts, and Stop
# runs that copy. It exits 0 only once Fly says the app is gone.
#
# It destroys only an app the start script named (this environment's name
# followed by 6 hex characters), never another app in your organization.

# Seconds between destroy tries, between checks that the app is gone, and
# how long to keep checking.
DESTROY_RETRY_SECS="${DESTROY_RETRY_SECS:-10}"
GONE_POLL_SECS="${GONE_POLL_SECS:-5}"
GONE_WAIT_SECS="${GONE_WAIT_SECS:-30}"
# No new try or check starts after this many seconds, so Stop ends within
# openOrchestra's 120 s limit even when Fly is slow.
STOP_BUDGET_SECS="${STOP_BUDGET_SECS:-100}"

set -uo pipefail

# Fly app names are used as DNS labels, so this assumes at most 63
# characters (not checked against Fly; names made here are at most 55).
MAX_APP_NAME=63
NAME_FILE="$HARNESS_ENV_DIR/app-name"

# The environment's name, trimmed as the start script trims it.
name_prefix() {
    local p="${HARNESS_ENV_NAME:0:$((MAX_APP_NAME - 7))}"
    while [ "${p%-}" != "$p" ]; do p="${p%-}"; done
    printf '%s' "$p"
}

# Whether $1 is a name the start script makes: <name>-<6 hex>.
is_our_name() {
    local hex="${1##*-}" head="${1%-*}"
    [ "$head" = "$(name_prefix)" ] || [ "$head" = "$HARNESS_ENV_NAME" ] || return 1
    [ "${#hex}" -eq 6 ] || return 1
    case "$hex" in *[!0-9a-f]*) return 1 ;; esac
    return 0
}

# 1. Which app: the start script's saved name, else the last reported id.
APP=""
for candidate in \
    "$([ -f "$NAME_FILE" ] && head -n 1 "$NAME_FILE")" \
    "$([ -f "$HARNESS_ENV_FILE" ] && grep '^id=' "$HARNESS_ENV_FILE" | tail -n 1 | cut -d= -f2-)"; do
    if is_our_name "$candidate"; then
        APP="$candidate"
        break
    fi
done
if [ -z "$APP" ]; then
    echo "fly stop: no Fly app made by the Fly start script; nothing to destroy"
    exit 0
fi

# 2. flyctl must work, or the environment stays open to try again.
if ! command -v fly >/dev/null 2>&1; then
    echo "fly stop: fly is not installed; $APP is still on Fly" >&2
    exit 1
fi
if ! fly auth whoami >/dev/null 2>&1; then
    echo "fly stop: not signed in to Fly (run fly auth login); $APP is still on Fly" >&2
    exit 1
fi

# 3. Destroy it, up to 3 tries.
destroyed=0
last=""
for try in 1 2 3; do
    echo "fly stop: destroying $APP"
    if out="$(fly apps destroy "$APP" --yes 2>&1)"; then
        destroyed=1
        break
    fi
    if printf '%s' "$out" | grep -qF "app not found"; then
        destroyed=1
        break
    fi
    last="$out"
    printf '%s\n' "$out" >&2
    [ "$try" -lt 3 ] || break
    if [ $((SECONDS + DESTROY_RETRY_SECS)) -ge "$STOP_BUDGET_SECS" ]; then
        break
    fi
    sleep "$DESTROY_RETRY_SECS"
done

# 4. Confirm Fly no longer has it.
if [ "$destroyed" = 1 ]; then
    waited=0
    while :; do
        if out="$(fly status -a "$APP" --json 2>&1)"; then
            last="Fly still lists $APP"
        elif printf '%s' "$out" | grep -qF "Could not find App \"$APP\""; then
            printf 'gone=1\n' >>"$HARNESS_ENV_FILE"
            if [ -f "$NAME_FILE" ] && [ "$(head -n 1 "$NAME_FILE")" = "$APP" ]; then
                rm -f "$NAME_FILE"
            fi
            echo "fly stop: $APP is gone"
            exit 0
        else
            last="$out"
        fi
        [ "$waited" -ge "$GONE_WAIT_SECS" ] && break
        [ $((SECONDS + GONE_POLL_SECS)) -ge "$STOP_BUDGET_SECS" ] && break
        sleep "$GONE_POLL_SECS"
        waited=$((waited + GONE_POLL_SECS))
    done
fi

# 5. Not confirmed: the environment stays open, and Stop can try again.
echo "fly stop: could not confirm $APP is gone: $last" >&2
exit 1
