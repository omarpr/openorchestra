#!/usr/bin/env bash
# Sends this worktree folder (uncommitted edits and untracked files included, except local secret files, .git, .harness and entries in .dockerignore) to Fly.io's builder (Depot, a build company Fly uses, or a builder app in your Fly organization, whichever flyctl picks) and runs it as a private app in your Fly organization.
#
# openOrchestra start script, ready-made for Fly.io. It runs in the
# foreground in the task's Environment tab: the environment is running for as
# long as this script runs.
#
# Needs: fly (flyctl) installed and signed in (fly auth login), and a
# Dockerfile in the worktree. The app's server listens on INTERNAL_PORT.
#
# The link is private: http://localhost:$HARNESS_ENV_PORT on this Mac, through
# fly proxy. The app gets no public address.
#
# Fly shows a snapshot: the code as of the last deploy. The Environment tab
# marks it stale when the worktree changes, and Redeploy sends the new code.
#
# Not set up for you: a compose stack, a database or other services. Your
# project's own fly.toml is never used, so a deploy never reaches its app.
# Secrets go in Fly's own store: fly secrets set -a <app> NAME=value, where
# <app> is the id the Environment tab shows.
#
# With AUTO_STOP=stop an idle Machine stops after a few minutes (only storage
# is billed) and the next request through the link wakes it, which takes a
# few seconds and loses what it held in memory. With AUTO_STOP=off it keeps
# running, and billing, until Stop.
#
# Stop runs the paired stop script, which destroys the app.

# Fly organization the app is created in.
FLY_ORG="${FLY_ORG:-personal}"
# primary_region of the app; empty lets flyctl pick.
FLY_REGION="${FLY_REGION:-}"
# Port the app listens on inside the Machine.
INTERNAL_PORT="${INTERNAL_PORT:-8080}"
# Dockerfile, relative to the worktree.
DOCKERFILE="${DOCKERFILE:-Dockerfile}"
# Machine size and memory in MB.
VM_SIZE="${VM_SIZE:-shared-cpu-1x}"
VM_MEMORY="${VM_MEMORY:-1024}"
# What Fly does with an idle Machine: stop, suspend or off.
AUTO_STOP="${AUTO_STOP:-stop}"

# Loop intervals in seconds.
STALE_POLL_SECS="${STALE_POLL_SECS:-5}"
FLY_POLL_SECS="${FLY_POLL_SECS:-30}"
# How long to wait for the link to answer before saying it is deployed.
LINK_WAIT_SECS="${LINK_WAIT_SECS:-60}"

set -uo pipefail

# Fly app names are used as DNS labels, so this assumes at most 63
# characters (not checked against Fly; names made here are at most 55).
MAX_APP_NAME=63
NAME_FILE="$HARNESS_ENV_DIR/app-name"
CONFIG="$HARNESS_ENV_DIR/fly.toml"
# git reads only: never take the index lock an agent may need.
export GIT_OPTIONAL_LOCKS=0

report() {
    printf '%s\n' "$1" >>"$HARNESS_ENV_FILE"
}

# Say why, report it and stop with status 1.
fail() {
    echo "fly start: $1" >&2
    report "note=$1"
    exit 1
}

first_line() {
    printf '%s\n' "$1" | sed -n '/[^[:space:]]/{p;q;}'
}

# The environment's name, trimmed so "-<6 hex>" still fits Fly's limit.
name_prefix() {
    local p="${HARNESS_ENV_NAME:0:$((MAX_APP_NAME - 7))}"
    while [ "${p%-}" != "$p" ]; do p="${p%-}"; done
    printf '%s' "$p"
}

# Whether $1 is a name this script makes: <prefix>-<6 hex>.
is_our_name() {
    local hex="${1##*-}"
    [ "${1%-*}" = "$(name_prefix)" ] || return 1
    [ "${#hex}" -eq 6 ] || return 1
    case "$hex" in *[!0-9a-f]*) return 1 ;; esac
    return 0
}

toml_str() {
    printf '"%s"' "$(printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g')"
}

# A fingerprint of the worktree's code: HEAD, uncommitted edits and untracked
# files git does not ignore. .harness/ is left out (agents write there).
# Read-only.
read_git() {
    git --no-optional-locks -c core.fsmonitor=false -c core.hooksPath=/dev/null -c core.pager=cat "$@"
}

fingerprint() {
    (
        cd "$HARNESS_WORKTREE" || exit 0
        read_git rev-parse HEAD 2>/dev/null || echo "no commits"
        read_git diff --no-ext-diff --no-textconv --ignore-submodules=all HEAD --binary -- . ':(exclude).harness' 2>/dev/null
        read_git ls-files -o --exclude-standard -z -- . ':(exclude).harness' 2>/dev/null |
            while IFS= read -r -d '' f; do
                printf '%s\n' "$f"
                read_git hash-object --no-filters -- "$f" 2>/dev/null
            done
    ) 3>&- | read_git hash-object --stdin 3>&-
}

# 1. Checks, before anything is created.
command -v fly >/dev/null 2>&1 || fail "fly is not installed"
DOCKERFILE_PATH="$HARNESS_WORKTREE/$DOCKERFILE"
[ -f "$DOCKERFILE_PATH" ] || fail "no Dockerfile in the worktree"
case "$INTERNAL_PORT" in '' | *[!0-9]*) fail "INTERNAL_PORT is not a number" ;; esac
case "$VM_MEMORY" in '' | *[!0-9]*) fail "VM_MEMORY is not a number of MB" ;; esac
case "$AUTO_STOP" in stop | suspend | off) ;; *) fail "AUTO_STOP must be stop, suspend or off" ;; esac
fly auth whoami >/dev/null 2>&1 || fail "not signed in to Fly: run fly auth login"
mkdir -p "$HARNESS_ENV_DIR" || fail "cannot write $HARNESS_ENV_DIR"
IGNOREFILE="$HARNESS_ENV_DIR/deploy.dockerignore"
PROJECT_IGNORE="$HARNESS_WORKTREE/.dockerignore"
if [ -f "$PROJECT_IGNORE" ]; then
    cat "$PROJECT_IGNORE" >"$IGNOREFILE" || fail "cannot copy .dockerignore"
else
    : >"$IGNOREFILE" || fail "cannot create the deploy ignore file"
    echo "fly start: no .dockerignore. Local secret files, .git and .harness are still excluded."
    report "note=No .dockerignore. Local secret files, .git and .harness are still excluded."
fi
printf '\n%s\n' '**/.env*' >>"$IGNOREFILE" &&
    printf '%s\n' '**/.harness' '**/.git' '**/*.pem' '**/*.key' >>"$IGNOREFILE" ||
    fail "cannot finish the deploy ignore file"

# 2. Reuse the app name saved by this environment.
APP=""
[ -f "$NAME_FILE" ] && APP="$(head -n 1 "$NAME_FILE")"
if ! is_our_name "$APP"; then
    APP="$(name_prefix)-$(od -An -N3 -tx1 /dev/urandom | tr -d ' \n')"
    printf '%s\n' "$APP" >"$NAME_FILE.tmp" && mv "$NAME_FILE.tmp" "$NAME_FILE" ||
        fail "cannot save the app name in $HARNESS_ENV_DIR"
fi

# 3. Create the app if it is missing.
if out="$(fly status -a "$APP" --json 2>&1)"; then
    echo "fly start: app $APP exists"
elif printf '%s' "$out" | grep -qF "Could not find App \"$APP\""; then
    echo "fly start: creating app $APP in $FLY_ORG"
    if ! out="$(fly apps create "$APP" --org "$FLY_ORG" 2>&1)"; then
        printf '%s\n' "$out" >&2
        # Forget the name, so the next Start draws a new one.
        rm -f "$NAME_FILE"
        fail "$(first_line "$out") (Fly refuses some words in an app name, and the task's name is in it)"
    fi
else
    printf '%s\n' "$out" >&2
    fail "cannot reach Fly: $(first_line "$out")"
fi
report "id=$APP"

# 4. The app's config, outside the worktree. No [build] dockerfile: flyctl
# joins it to the config's folder even when it is absolute, and then ignores
# --dockerfile. The deploy passes the Dockerfile with --dockerfile instead.
{
    echo "app = $(toml_str "$APP")"
    [ -n "$FLY_REGION" ] && echo "primary_region = $(toml_str "$FLY_REGION")"
    echo
    echo "[http_service]"
    echo "  internal_port = $INTERNAL_PORT"
    echo "  force_https = false"
    echo "  auto_stop_machines = $(toml_str "$AUTO_STOP")"
    echo "  auto_start_machines = true"
    echo "  min_machines_running = 0"
    echo
    echo "[[vm]]"
    echo "  size = $(toml_str "$VM_SIZE")"
    echo "  memory_mb = $VM_MEMORY"
} >"$CONFIG" || fail "cannot write $CONFIG"

# 5. Deploy, with no public address.
DEPLOYED_FP="$(fingerprint)"
set -- fly deploy "$HARNESS_WORKTREE" -c "$CONFIG" -a "$APP" \
    --dockerfile "$DOCKERFILE_PATH" --no-public-ips --flycast --ha=false --yes
set -- "$@" --ignorefile "$IGNOREFILE"
"$@" || fail "deploy failed (see output)"
STALE=0
[ "$(fingerprint)" = "$DEPLOYED_FP" ] || STALE=1
report "stale=$STALE"

# 6. Forward HARNESS_ENV_PORT to the app. The proxy reads a pipe this script
# holds open on fd 3, so it ends with the script however that ends.
PROXY_PID=""
FIFO="$HARNESS_ENV_DIR/proxy.fifo"
stop_proxy() {
    exec 3>&-
    if [ -n "$PROXY_PID" ]; then
        kill "$PROXY_PID" 2>/dev/null
        wait "$PROXY_PID" 2>/dev/null
    fi
    PROXY_PID=""
}
start_proxy() {
    stop_proxy
    rm -f "$FIFO"
    mkfifo "$FIFO" || return 1
    fly proxy "$HARNESS_ENV_PORT:80" "$APP.flycast" -a "$APP" --bind-addr 127.0.0.1 --quiet --watch-stdin <"$FIFO" &
    PROXY_PID=$!
    exec 3>"$FIFO"
    rm -f "$FIFO"
}
# Whether the link answers HTTP (any status). A new Machine or proxy can
# accept a connection and still send nothing back for a few seconds.
link_answers() {
    curl -s -o /dev/null -m 5 "http://127.0.0.1:$HARNESS_ENV_PORT/" 3>&-
}
trap 'stop_proxy' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

start_proxy
if [ "$LINK_WAIT_SECS" -gt 0 ] && command -v curl >/dev/null 2>&1; then
    LINK_DEADLINE=$((SECONDS + LINK_WAIT_SECS))
    until link_answers; do
        if [ "$SECONDS" -ge "$LINK_DEADLINE" ]; then
            echo "fly start: the link did not answer within ${LINK_WAIT_SECS}s; it may need a moment more" >&2
            break
        fi
        sleep 1 3>&-
    done
fi
DEPLOYED_NOTE="Fly app $APP, deployed $(date +%H:%M)"
report "note=$DEPLOYED_NOTE"
echo "fly start: $DEPLOYED_NOTE, on http://localhost:$HARNESS_ENV_PORT"

# 7. Until the script is ended: staleness, the proxy and the app.
BACKOFF=2
NEXT_PROXY=0
NEXT_STATUS=$((SECONDS + FLY_POLL_SECS))
TROUBLE=""
while :; do
    sleep "$STALE_POLL_SECS" 3>&-

    NOW_STALE=0
    [ "$(fingerprint)" = "$DEPLOYED_FP" ] || NOW_STALE=1
    if [ "$NOW_STALE" != "$STALE" ]; then
        STALE="$NOW_STALE"
        report "stale=$STALE"
    fi

    if ! kill -0 "$PROXY_PID" 2>/dev/null; then
        if [ "$SECONDS" -ge "$NEXT_PROXY" ]; then
            TROUBLE="reconnecting to Fly"
            report "note=$TROUBLE"
            echo "fly start: the proxy ended; $TROUBLE"
            start_proxy
            NEXT_PROXY=$((SECONDS + BACKOFF))
            BACKOFF=$((BACKOFF * 2))
            [ "$BACKOFF" -gt 30 ] && BACKOFF=30
        fi
    elif [ "$TROUBLE" = "reconnecting to Fly" ] && [ "$SECONDS" -ge "$NEXT_PROXY" ]; then
        TROUBLE=""
        BACKOFF=2
        report "note=$DEPLOYED_NOTE"
    fi

    if [ "$SECONDS" -ge "$NEXT_STATUS" ]; then
        NEXT_STATUS=$((SECONDS + FLY_POLL_SECS))
        if out="$(fly status -a "$APP" --json 2>&1 3>&-)"; then
            if [ "$TROUBLE" = "cannot reach Fly" ]; then
                TROUBLE=""
                report "note=$DEPLOYED_NOTE"
            fi
        elif printf '%s' "$out" | grep -qF "Could not find App \"$APP\""; then
            # Forget the name, so the next Start draws a new one, unless a
            # newer Start has saved its own since.
            if [ "$(head -n 1 "$NAME_FILE" 2>/dev/null)" = "$APP" ]; then
                rm -f "$NAME_FILE"
            fi
            report "gone=1"
            report "note=the Fly app is gone"
            echo "fly start: the Fly app $APP is gone"
            exit 0
        else
            TROUBLE="cannot reach Fly"
            report "note=$TROUBLE"
            echo "fly start: $TROUBLE: $(first_line "$out")" >&2
        fi
    fi
done
