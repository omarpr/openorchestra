#!/usr/bin/env bash
# openOrchestra's start script for an environment on your own machine (the
# built-in remote backend). It runs in the foreground of the task's
# Environment tab, and the environment is running for as long as it runs.
#
# It reads the machine and the compose files from the OO_REMOTE_* values the
# app sets, and the compose override the app wrote to
# $HARNESS_ENV_DIR/compose.override.yaml. It:
#   1. opens one SSH connection to the machine, which carries every command,
#      the sync and the link http://localhost:$HARNESS_ENV_PORT (private to
#      this Mac);
#   2. sends the worktree to <folder>/<env-name>/ and the override to
#      <folder>/<env-name>.oo/, then creates the compose stack there under
#      the environment's name, checks that nothing of it is published on
#      the machine's network or uses its host network (the override binds
#      the linked service to its 127.0.0.1), and runs it detached;
#   3. sends each later edit within a few seconds, deletions included, and
#      follows the stack's logs in the tab;
#   4. when the connection drops, reports disconnected=1 and keeps trying to
#      reconnect (2 s doubling to 30 s, never giving up). Back on the
#      machine, it checks before anything else: a running stack is followed
#      again (disconnected=0), a stopped one ends this script (Left running),
#      and when nothing is left it reports gone=1 (Ended), after removing
#      what the stack left behind.
# Ending the tab (Stop, Redeploy, archive) leaves the stack running: its
# Stop pair removes it.
#
# What leaves this Mac: every file git does not ignore, except .git and
# .harness, and the override. Files git ignores (such as .env) are not sent.

# Many strings below are bash run on the machine, expanded there.
# shellcheck disable=SC2016
set -o pipefail

# For tests: how often things are checked and how long they wait, in seconds.
TICK=${OO_REMOTE_TICK:-2}
POLL=${OO_REMOTE_POLL:-10}
STALE_AFTER=${OO_REMOTE_STALE_AFTER:-5}
RETRY_WAIT=${OO_REMOTE_RETRY_WAIT:-5}
BACKOFF_FIRST=${OO_REMOTE_BACKOFF_FIRST:-2}
BACKOFF_MAX=${OO_REMOTE_BACKOFF_MAX:-30}
CONNECT_WAIT=${OO_REMOTE_CONNECT_WAIT:-12}
SYNC_TIMEOUT=${OO_REMOTE_SYNC_TIMEOUT:-300}
CALL_LIMIT=${OO_REMOTE_CALL_LIMIT:-60}

say() { printf 'remote: %s\n' "$1"; }
fail() {
	[ -n "${HARNESS_ENV_FILE-}" ] && printf 'note=%s\n' "$1" >>"$HARNESS_ENV_FILE"
	say "$1" >&2
	exit 1
}
now() { date +%s; }
# Sleep without holding back the traps below.
pause() {
	sleep "$1" &
	wait $! 2>/dev/null
}
# The last non-empty line of file $1, or $2 when it has none.
last_line() {
	local line
	line=$(sed -n '/[^[:space:]]/p' "$1" 2>/dev/null | tail -n 1)
	printf '%s' "${line:-$2}"
}

# ---- Shared with remote-stop.sh: keep both copies the same (a test checks) -----
# Reads the OO_REMOTE_* values and the HARNESS_ENV_* ones, refusing before any
# ssh anything that could make a path on the machine other than this
# environment's own two folders.
check_settings() {
	local LC_ALL=C v
	for v in HARNESS_ENV_NAME HARNESS_ENV_FILE HARNESS_ENV_DIR OO_REMOTE_NAME OO_REMOTE_HOST \
		OO_REMOTE_USER OO_REMOTE_PORT OO_REMOTE_KEY OO_REMOTE_FOLDER OO_REMOTE_KNOWN_HOSTS \
		OO_REMOTE_COMPOSE_FILES OO_REMOTE_SERVICE OO_REMOTE_TARGET_PORT; do
		[ -n "${!v+x}" ] || fail "$v is not set: this script runs only for an environment openOrchestra started on a machine"
	done
	for v in HARNESS_ENV_NAME HARNESS_ENV_FILE HARNESS_ENV_DIR OO_REMOTE_NAME OO_REMOTE_HOST \
		OO_REMOTE_FOLDER OO_REMOTE_KNOWN_HOSTS; do
		[ -n "${!v}" ] || fail "$v is empty"
	done
	# The project name and the folder names on the machine: crate task-env's
	# valid_name.
	NAME=$HARNESS_ENV_NAME
	if ! [[ $NAME =~ ^[a-z0-9-]+$ ]] || [ ${#NAME} -gt 48 ] || [[ $NAME == -* || $NAME == *- ]]; then
		fail "HARNESS_ENV_NAME is not an environment name: $NAME"
	fi
	# shellcheck disable=SC2153 # set by the app
	HOST=$OO_REMOTE_HOST
	if ! [[ $HOST =~ ^[A-Za-z0-9._@:-]+$ ]] || [[ $HOST == -* ]]; then
		fail "OO_REMOTE_HOST is not a host: $HOST"
	fi
	MNAME=$OO_REMOTE_NAME
	if [ -n "$OO_REMOTE_PORT" ]; then
		if ! [[ $OO_REMOTE_PORT =~ ^[1-9][0-9]{0,4}$ ]] || [ "$OO_REMOTE_PORT" -gt 65535 ]; then
			fail "OO_REMOTE_PORT is not a port: $OO_REMOTE_PORT"
		fi
	fi
	# A relative folder is under the home on the machine; ~ and ~/ mean it.
	FOLDER=$OO_REMOTE_FOLDER
	# shellcheck disable=SC2088 # a literal ~ from Settings
	case $FOLDER in
	'~') FOLDER=. ;;
	'~/'*) FOLDER=${FOLDER#'~/'} ;;
	esac
	[ -n "$FOLDER" ] || FOLDER=.
	if ! [[ $FOLDER =~ ^[A-Za-z0-9._/-]+$ ]] || [[ $FOLDER == -* ]]; then
		fail "the folder on $MNAME can only have letters, digits and . _ / - (not starting with -): $OO_REMOTE_FOLDER"
	fi
	# The copy of the worktree, and the script's own files.
	COPY=$FOLDER/$NAME
	OWN=$FOLDER/$NAME.oo
	# The compose files, relative to the worktree.
	FILES=()
	while IFS= read -r v; do
		[ -n "$v" ] || continue
		[[ $v =~ ^[A-Za-z0-9._-]+$ ]] && [[ $v != .* ]] || fail "OO_REMOTE_COMPOSE_FILES has a name that is not a compose file: $v"
		FILES+=("$v")
	done <<<"$OO_REMOTE_COMPOSE_FILES"
}

# $1 single-quoted for a POSIX shell (printf %q leaves a leading ~ bare in
# bash 3.2, so the shell would expand it).
sq() {
	local s=${1//\'/\'\\\'\'}
	printf "'%s'" "$s"
}
# The first line of every bash script sent to the machine (and of rsync's
# side): a non-login bash over ssh on a Mac host has only
# /usr/bin:/bin:/usr/sbin:/sbin, without Docker Desktop's or Homebrew's
# docker. Appended, so the machine's own order wins. Settings' Test
# connection uses the identical line.
remote_path() {
	# shellcheck disable=SC2016 # expanded on the machine
	printf '%s\n' 'PATH="$PATH:/usr/local/bin:/opt/homebrew/bin"'
}
# $1 as one word of an ssh config line (crate task-env's ssh_config_word).
ssh_word() {
	case $1 in
	*[[:space:]\"\'\\]*)
		local w=${1//\\/\\\\}
		w=${w//\"/\\\"}
		printf '"%s"' "$w"
		;;
	*) printf '%s' "$1" ;;
	esac
}
# The ssh options every connection to the machine uses: crate task-env's
# Machine::ssh_args, on top of the user's own ~/.ssh/config.
ssh_options() {
	SSH_OPTS=(-o BatchMode=yes -o ConnectTimeout=10 -o ServerAliveInterval=5
		-o ServerAliveCountMax=3 -o StrictHostKeyChecking=accept-new
		-o "UserKnownHostsFile=$(ssh_word "$OO_REMOTE_KNOWN_HOSTS") ~/.ssh/known_hosts")
	[ -z "$OO_REMOTE_PORT" ] || SSH_OPTS+=(-p "$OO_REMOTE_PORT")
	[ -z "$OO_REMOTE_USER" ] || SSH_OPTS+=(-l "$OO_REMOTE_USER")
	[ -z "$OO_REMOTE_KEY" ] || SSH_OPTS+=(-i "$OO_REMOTE_KEY" -o IdentitiesOnly=yes)
}
# Writes $CTL_DIR/ssh (ssh with those options over this run's connection)
# and $CTL_DIR/rsh (rsync's remote shell: it runs rsync's side in the folder
# named by OO_RSYNC_DIR, and fails when that folder is gone, so a sync never
# makes a folder Stop removed).
make_wrappers() {
	local w
	{
		printf '#!/bin/bash\nexec ssh'
		for w in "${SSH_OPTS[@]}" -o LogLevel=ERROR -o ControlMaster=no -o "ControlPath=$CTL_DIR/c"; do
			printf ' %s' "$(sq "$w")"
		done
		printf ' "$@"\n'
	} >"$CTL_DIR/ssh" || return 1
	{
		printf '#!/bin/bash\nSSH=%s\nHOST=%s\nLINE1=%s\n' "$(sq "$CTL_DIR/ssh")" "$(sq "$HOST")" "$(sq "$(remote_path)")"
		# rsync's side runs under bash -c whatever the login shell is.
		cat <<'EOF'
[ "$1" = oo-remote ] && [ -n "$OO_RSYNC_DIR" ] || exit 1
shift
sq() {
	local s=${1//\'/\'\\\'\'}
	printf "'%s'" "$s"
}
cmd="$LINE1
cd $(sq "$OO_RSYNC_DIR") && exec $*"
exec "$SSH" "$HOST" "bash -c $(sq "$cmd")"
EOF
	} >"$CTL_DIR/rsh" || return 1
	chmod 700 "$CTL_DIR/ssh" "$CTL_DIR/rsh"
	SSH=$CTL_DIR/ssh
}
# Opens the connection that carries every command (and, for start, the
# link). Returns 1 when ssh ended or did not connect within CONNECT_WAIT
# seconds; what ssh said is in $CTL_DIR/master.err.
start_master() {
	local deadline i=0
	rm -f "$CTL_DIR/c"
	: >"$CTL_DIR/master.err"
	"$SSH" -M -N -o ControlPersist=no "$HOST" </dev/null 2>"$CTL_DIR/master.err" &
	MASTER=$!
	disown "$MASTER"
	printf '%s\n' "$MASTER" >"$CTL_DIR/master.pid"
	deadline=$(($(now) + CONNECT_WAIT))
	while [ "$(now)" -lt "$deadline" ]; do
		if ! kill -0 "$MASTER" 2>/dev/null; then
			MASTER=''
			return 1
		fi
		"$SSH" -O check "$HOST" >/dev/null 2>&1 && return 0
		pause 0.2
	done
	# Gone before the next try, which uses the same socket path.
	kill "$MASTER" 2>/dev/null
	while kill -0 "$MASTER" 2>/dev/null && [ $i -lt 20 ]; do
		sleep 0.1
		i=$((i + 1))
	done
	kill -KILL "$MASTER" 2>/dev/null
	MASTER=''
	printf 'no answer within %ss\n' "$CONNECT_WAIT" >>"$CTL_DIR/master.err"
	return 1
}
# Whether the last connection failed on the host key: never retried.
host_key_failed() { grep -q 'Host key verification failed' "$CTL_DIR/master.err" 2>/dev/null; }
# What ssh said when it could not connect: its last line but warnings.
ssh_message() {
	local line
	line=$(grep -v '^Warning:' "$CTL_DIR/master.err" 2>/dev/null | sed -n '/[^[:space:]]/p' | tail -n 1)
	printf '%s' "${line:-ssh ended without a message}"
}
# The note for a host key that no longer matches.
host_key_note() {
	local file
	file=$(sed -nE 's/^Offending .* key in (.*):[0-9]+.*$/\1/p' "$CTL_DIR/master.err" | head -n 1)
	if [ -n "$file" ]; then
		printf 'the host key of %s changed. If that is expected, remove its line from %s' "$HOST" "$file"
	else
		printf 'the host key of %s changed: %s' "$HOST" "$(ssh_message)"
	fi
}

# The script, run on the machine, that says what is left of the
# environment: running (the linked service's container is running,
# restarting or paused, as start's own check counts it), stopped (the
# project has containers, the linked one not running), leftovers (no
# containers, but a volume, a network or one of the two folders) or nothing.
# Each docker call's own status is checked: one that fails exits 3, and so
# does a folder that cannot be looked into.
left_script() {
	remote_path
	printf 'NAME=%s\nCOPY=%s\nOWN=%s\nSERVICE=%s\n' "$(sq "$NAME")" "$(sq "$COPY")" "$(sq "$OWN")" "$(sq "$OO_REMOTE_SERVICE")"
	cat <<'EOF'
cd || exit 3
label="label=com.docker.compose.project=$NAME"
p=$(docker compose ls -a -q --filter "name=^$NAME\$") || exit 3
c=$(docker ps -a --filter "$label" --format '{{.Label "com.docker.compose.service"}} {{.State}} {{.Label "com.docker.compose.oneoff"}}') || exit 3
v=$(docker volume ls -q --filter "$label") || exit 3
n=$(docker network ls -q --filter "$label") || exit 3
for d in "$COPY" "$OWN"; do
  parent=$(dirname -- "$d") || exit 3
  [ ! -e "$parent" ] || [ -x "$parent" ] || exit 3
done
if [ -n "$p$c" ]; then
  # The linked service runs when any of its containers does; a one-off
  # (docker compose run) is not the service.
  if printf '%s\n' "$c" | awk -v s="$SERVICE" '$1 == s && $3 != "True" && ($2 == "running" || $2 == "restarting" || $2 == "paused") { f = 1 } END { exit !f }'; then
    echo running
  else
    echo stopped
  fi
elif [ -n "$v$n" ] || [ -e "$COPY" ] || [ -L "$COPY" ] || [ -e "$OWN" ] || [ -L "$OWN" ]; then
  echo leftovers
else
  echo nothing
fi
echo end
EOF
}
# Prints running, stopped, leftovers or nothing. Returns 1 when that cannot
# be told: ssh or a docker call failed, or the answer was cut off.
what_is_left() {
	local out
	out=$(left_script | on_machine) || return 1
	case $out in
	running$'\n'end | stopped$'\n'end | leftovers$'\n'end | nothing$'\n'end) printf '%s' "${out%%$'\n'*}" ;;
	*) return 1 ;;
	esac
}
# The script, run on the machine, that removes everything of the
# environment: compose's down (with the files while the copy has them, else
# by project name), then any container, volume or network still labelled
# with the project, then both folders. Exits 1 when any of that failed.
removal_script() {
	local f
	remote_path
	printf 'NAME=%s\nCOPY=%s\nOWN=%s\n' "$(sq "$NAME")" "$(sq "$COPY")" "$(sq "$OWN")"
	printf 'FILES=('
	for f in ${FILES[@]+"${FILES[@]}"}; do printf ' %s' "$(sq "$f")"; done
	printf ' )\n'
	cat <<'EOF'
cd || exit 1
case $NAME in '' | -* | *[!a-z0-9-]*) echo "not an environment name: $NAME" >&2; exit 1 ;; esac
case $COPY in ?*/"$NAME") ;; *) echo "not this environment's folder: $COPY" >&2; exit 1 ;; esac
case $OWN in ?*/"$NAME.oo") ;; *) echo "not this environment's folder: $OWN" >&2; exit 1 ;; esac
label="label=com.docker.compose.project=$NAME"
failed=''
args=()
if [ -d "$COPY" ] && [ ${#FILES[@]} -gt 0 ]; then
  for f in "${FILES[@]}"; do
    if [ -f "$COPY/$f" ]; then args+=(-f "$COPY/$f"); else args=(); break; fi
  done
  [ ${#args[@]} -gt 0 ] && [ -f "$OWN/compose.override.yaml" ] && args+=(-f "$OWN/compose.override.yaml")
fi
if [ ${#args[@]} -gt 0 ] && docker compose -p "$NAME" "${args[@]}" down -v --rmi local --remove-orphans; then
  :
elif ! docker compose -p "$NAME" down -v --rmi local --remove-orphans; then
  echo "docker compose down failed; removing what is left one by one" >&2
fi
ids=$(docker ps -aq --filter "$label") || exit 1
for id in $ids; do docker rm -f "$id" >/dev/null || failed="$failed container $id,"; done
vols=$(docker volume ls -q --filter "$label") || exit 1
for v in $vols; do docker volume rm "$v" >/dev/null || failed="$failed volume $v,"; done
nets=$(docker network ls -q --filter "$label") || exit 1
for n in $nets; do docker network rm "$n" >/dev/null || failed="$failed network $n,"; done
rm -rf -- "$COPY" "$OWN" || failed="$failed the folders $COPY and $OWN,"
if [ -n "$failed" ]; then
  failed=${failed%,}
  echo "could not remove${failed}" >&2
  exit 1
fi
EOF
}
# Removes everything of the environment on the machine (see removal_script).
remove_leftovers() { removal_script | on_machine; }
# ---- End of the shared code ---------------------------------------------------

check_settings
case $OO_REMOTE_SERVICE in
'' | -* | *[!A-Za-z0-9._-]*) fail "OO_REMOTE_SERVICE is not a compose service: $OO_REMOTE_SERVICE" ;;
esac
[ ${#FILES[@]} -gt 0 ] || fail "OO_REMOTE_COMPOSE_FILES is empty"
for v in OO_REMOTE_TARGET_PORT HARNESS_ENV_PORT; do
	if ! [[ ${!v-} =~ ^[1-9][0-9]{0,4}$ ]] || [ "${!v}" -gt 65535 ]; then
		fail "$v is not a port: ${!v-}"
	fi
done
for tool in ssh rsync git; do
	command -v "$tool" >/dev/null 2>&1 || fail "$tool not found on PATH"
done
ssh_options

WT=${HARNESS_WORKTREE:-$PWD}
ENV_FILE=$HARNESS_ENV_FILE
STATE=$HARNESS_ENV_DIR
SERVICE=$OO_REMOTE_SERVICE
TARGET=$OO_REMOTE_TARGET_PORT
PORT=$HARNESS_ENV_PORT
SCRIPT_PID=$$
report() { printf '%s\n' "$1" >>"$ENV_FILE"; }

mkdir -p "$STATE" || fail "cannot create $STATE"
OVERRIDE=$STATE/compose.override.yaml
[ -f "$OVERRIDE" ] || fail "the compose override $OVERRIDE is missing; Start again"
# A Stop that ran before this Start: its stand-down no longer applies.
STOPPING=$STATE/remote-stopping
rm -f "$STOPPING"
# Whether a Stop is running (it names its pid) or succeeded (done): this
# script then sends nothing and reacts to nothing, as the stack is going.
standing_down() {
	local s
	s=$(cat "$STOPPING" 2>/dev/null) || return 1
	case $s in
	done) return 0 ;;
	'' | *[!0-9]*) return 1 ;;
	esac
	kill -0 "$s" 2>/dev/null
}

# ---- Ending the script ---------------------------------------------------------
CTL_DIR=''
MASTER=''
SSH=''
WATCHDOG=''
SYNC_PID=''
FOLLOW_PID=''
# shellcheck disable=SC2329 # run by the EXIT trap
cleanup() {
	trap - EXIT HUP INT TERM
	local p
	for p in $SYNC_PID $FOLLOW_PID $WATCHDOG; do
		kill "$p" 2>/dev/null
	done
	if [ -n "$CTL_DIR" ]; then
		[ -n "$SSH" ] && "$SSH" -O exit "$HOST" >/dev/null 2>&1
		p=$(cat "$CTL_DIR/master.pid" 2>/dev/null)
		[ -n "$p" ] && kill "$p" 2>/dev/null
		rm -rf "$CTL_DIR"
	fi
}
# Ending the tab (Stop, Redeploy, archive) sends HUP. The stack stays: Stop
# removes it, Redeploy brings it up again in place.
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# A short path: macOS limits socket paths to 104 bytes. The last run's
# folder, if it was killed, goes first.
old=$(cat "$STATE/remote-ctl" 2>/dev/null)
# Only a folder right in /tmp: nothing with a / after the prefix.
case "$old" in
/tmp/oo-remote.*/*) ;;
/tmp/oo-remote.[A-Za-z0-9]*) rm -rf "$old" ;;
esac
CTL_DIR=$(mktemp -d /tmp/oo-remote.XXXXXX) || fail "mktemp failed"
printf '%s\n' "$CTL_DIR" >"$STATE/remote-ctl"
ERR=$CTL_DIR/err
STAMP=$CTL_DIR/synced
MANIFEST=$STATE/remote-sent
make_wrappers || fail "cannot write the ssh wrapper in $CTL_DIR"

# Runs the bash script on stdin on the machine, its output on stdout and
# its errors in $ERR. A call that takes more than CALL_LIMIT seconds (a hung
# Docker daemon) is ended and fails, so the main loop still sees a drop.
# Only in_tab (create with its build, and up) has no limit.
on_machine() {
	local in p began rc
	in=$(mktemp "$CTL_DIR/in.XXXXXX") || return 1
	cat >"$in"
	"$SSH" "$HOST" 'bash -s' <"$in" 2>"$ERR" &
	p=$!
	began=$SECONDS
	while kill -0 "$p" 2>/dev/null; do
		if [ $((SECONDS - began)) -ge "$CALL_LIMIT" ]; then
			kill "$p" 2>/dev/null
			sleep 1
			kill -KILL "$p" 2>/dev/null
			wait "$p" 2>/dev/null
			rm -f "$in"
			printf 'no answer from %s in %ss\n' "$MNAME" "$CALL_LIMIT" >"$ERR"
			return 1
		fi
		sleep 0.1
	done
	wait "$p"
	rc=$?
	rm -f "$in"
	return $rc
}
# The same, its output and errors in the tab (and the errors in $ERR).
in_tab() {
	"$SSH" "$HOST" 'bash -s' 2>&1 | tee "$ERR"
}
master_up() { [ -n "$MASTER" ] && kill -0 "$MASTER" 2>/dev/null && "$SSH" -O check "$HOST" >/dev/null 2>&1; }

# kill -9 of this script runs no trap: this closes the connection then (the
# stack keeps running, as on any other end).
(
	trap '' HUP INT
	trap - EXIT
	while kill -0 "$SCRIPT_PID" 2>/dev/null; do sleep "$TICK"; done
	"$CTL_DIR/ssh" -O exit "$HOST" >/dev/null 2>&1
	p=$(cat "$CTL_DIR/master.pid" 2>/dev/null)
	[ -n "$p" ] && kill "$p" 2>/dev/null
	rm -rf "$CTL_DIR"
) &
WATCHDOG=$!
disown "$WATCHDOG"

# ---- Running things in the copy on the machine ----------------------------------
# Prints the start of a script that goes to the copy of the worktree and has
# the compose command for the project in $compose.
compose_script() {
	local f
	remote_path
	printf 'COPY=%s\nNAME=%s\n' "$(sq "$COPY")" "$(sq "$NAME")"
	printf 'compose=(docker compose -p "$NAME"'
	for f in "${FILES[@]}"; do printf ' -f %s' "$(sq "$f")"; done
	printf ' -f %s)\n' "$(sq "../$NAME.oo/compose.override.yaml")"
	printf '%s\n' 'cd || exit 1' 'cd -- "$COPY" || exit 1'
}
# "running N" when any container of the linked service runs (as in the
# check; one-offs from docker compose run are not the service), else the
# state and status of the newest, such as "exited N", or "missing" when it
# has none; then "end".
status_script() {
	remote_path
	printf 'NAME=%s\nSERVICE=%s\n' "$(sq "$NAME")" "$(sq "$SERVICE")"
	cat <<'EOF'
ids=$(docker ps -aq --filter "label=com.docker.compose.project=$NAME" --filter "label=com.docker.compose.service=$SERVICE" --filter label=com.docker.compose.oneoff=False) || exit 3
if [ -z "$ids" ]; then
  echo missing
else
  st=$(docker inspect -f '{{.State.Status}} {{.State.ExitCode}}' $ids) || exit 3
  run=$(printf '%s\n' "$st" | awk '$1 == "running" || $1 == "restarting" || $1 == "paused" { print; exit }')
  if [ -n "$run" ]; then echo "$run"; else printf '%s\n' "$st" | sed -n 1p; fi
fi
echo end
EOF
}
# Sets LINKED to running, stopped or unknown (the check could not run), and
# LINKED_STATUS to the container's exit status when stopped.
linked_state() {
	local out st
	LINKED=unknown
	LINKED_STATUS=unknown
	out=$(status_script | on_machine) || return 0
	case $out in *$'\n'end) ;; *) return 0 ;; esac
	st=${out%%$'\n'*}
	case $st in
	running* | restarting* | paused*) LINKED=running ;;
	missing) LINKED=stopped ;;
	*' '*)
		LINKED=stopped
		LINKED_STATUS=${st##* }
		;;
	esac
}
# Prints the stack's logs in the tab, from now on when $1 is "new".
start_follow() {
	local tail=''
	[ "$1" = new ] && tail=' --tail 0'
	{
		compose_script
		printf 'exec "${compose[@]}" logs -f --no-color%s\n' "$tail"
	} | { exec "$SSH" "$HOST" 'bash -s'; } &
	FOLLOW_PID=$!
	disown "$FOLLOW_PID"
}
# The project's published ports must all be on the machine's 127.0.0.1, and
# no container may use the host network: one that does (from a file the app
# did not read, such as an include:) stops the stack and fails the start.
# ps shows what running containers publish; each container's configured
# bindings and network also cover one that is created, restarting or
# stopped, which publishes when it starts. Run after create (before anything
# starts) and again after up.
check_publishers() {
	local out line svc pub left n url
	local from=ps
	out=$({
		compose_script
		cat <<'EOF'
out=$("${compose[@]}" ps -a --format '{{.Service}}{{range .Publishers}} {{.URL}}:{{.PublishedPort}}->{{.TargetPort}}{{end}}') || exit 3
printf '%s\n' "$out"
echo bindings
ids=$(docker ps -aq --filter "label=com.docker.compose.project=$NAME") || exit 3
if [ -n "$ids" ]; then
  docker inspect -f '{{with index .Config.Labels "com.docker.compose.service"}}{{.}}{{else}}-{{end}} net={{.HostConfig.NetworkMode}}{{range $p, $b := .HostConfig.PortBindings}}{{range $b}} {{.HostIp}}:{{.HostPort}}->{{$p}}{{end}}{{end}}' $ids || exit 3
fi
echo end
EOF
	} | on_machine) || return 2
	case $out in *$'\n'bindings$'\n'end | *$'\n'bindings$'\n'*$'\n'end) ;; *) return 2 ;; esac
	while IFS= read -r line; do
		[ "$line" = end ] && break
		[ "$line" = bindings ] && from=bindings && continue
		svc=${line%% *}
		[ "$svc" = "$line" ] && continue
		for pub in ${line#* }; do
			case $pub in
			net=host)
				PUBLISHED="service $svc uses the host network, which would expose it on $MNAME. openOrchestra keeps environments private: remove network_mode: host."
				return 1
				;;
			net=*) continue ;;
			esac
			left=${pub%->*}
			n=${left##*:}
			url=${left%:*}
			if [ "$from" = ps ]; then
				# 0: a port the image exposes, not published.
				[ "$n" = 0 ] && continue
			else
				# An empty or 0 host port is a random one, still published.
				case $n in '' | 0) n=${pub##*->} n=${n%%/*} ;; esac
			fi
			if [ "$url" != 127.0.0.1 ]; then
				PUBLISHED="service $svc publishes port $n on $MNAME's network. openOrchestra keeps environments private: remove that port."
				return 1
			fi
		done
	done <<<"$out"
	return 0
}
# Takes the stack down (its volumes stay for Stop), its output in the tab.
# Bounded like any on_machine call: after a check that got no answer,
# Docker may not answer this either.
stack_down() {
	{
		compose_script
		printf '%s\n' '"${compose[@]}" down --remove-orphans 2>&1'
	} | on_machine
}
# Checks the ports the stack publishes. When one is off the machine's
# 127.0.0.1, or the check cannot run, it takes the stack down, sets
# PORTS_NOTE to what was open (and whether the stack may still be up), and
# returns 1. Used after create, and after up whether up worked or not.
ports_private() {
	local why
	check_publishers
	case $? in
	0) return 0 ;;
	1) why=$PUBLISHED ;;
	*) why="could not check the ports the stack publishes on $MNAME: $(last_line "$ERR" "no answer")" ;;
	esac
	stack_down || why="${why%.}. The stack may still be up on $MNAME: Stop removes it."
	PORTS_NOTE=$why
	return 1
}

# ---- The Docker Compose version -------------------------------------------------
# The override's !override and !reset need Docker Compose 2.24.4 or later
# (Settings' MIN_COMPOSE; its Test connection says the same).
# Prints the version in $1 as a.b.c, read as Settings reads it: the first
# word that starts with a digit after an optional v, each part's leading
# digits, a missing part 0. Returns 1 when there is none.
compose_version() {
	local w v='' a b c words
	read -r -a words <<<"$1"
	for w in "${words[@]}"; do
		w=${w#v}
		case $w in [0-9]*)
			v=$w
			break
			;;
		esac
	done
	[ -n "$v" ] || return 1
	IFS=. read -r a b c _ <<<"$v"
	a=${a%%[!0-9]*}
	b=${b%%[!0-9]*}
	c=${c%%[!0-9]*}
	printf '%d.%d.%d\n' "$((10#$a))" "$((10#${b:-0}))" "$((10#${c:-0}))"
}
# Whether version a.b.c ($1) is 2.24.4 or later.
compose_new_enough() {
	local a b c
	IFS=. read -r a b c <<<"$1"
	[ "$a" -gt 2 ] || { [ "$a" -eq 2 ] && { [ "$b" -gt 24 ] || { [ "$b" -eq 24 ] && [ "$c" -ge 4 ]; }; }; }
}

# ---- The link -------------------------------------------------------------------
TUNNEL=''
# The machine's port of the linked service, from docker compose port.
remote_port() {
	local out
	out=$({
		compose_script
		printf '%s\n' "\"\${compose[@]}\" port $(sq "$SERVICE") $TARGET"
	} | on_machine) || return 1
	out=$(printf '%s\n' "$out" | sed -n 's/^127\.0\.0\.1:\([0-9][0-9]*\)$/\1/p' | head -n 1)
	[ -n "$out" ] || return 1
	printf '%s' "$out"
}
# Forwards localhost:$PORT on this Mac to port $1 on the machine's
# 127.0.0.1, over the connection. A changed port replaces the old forward.
open_tunnel() {
	if [ -n "$TUNNEL" ] && [ "$TUNNEL" != "$1" ]; then
		"$SSH" -O cancel -L "localhost:$PORT:127.0.0.1:$TUNNEL" "$HOST" >/dev/null 2>&1
		TUNNEL=''
	fi
	[ "$TUNNEL" = "$1" ] && return 0
	"$SSH" -O forward -L "localhost:$PORT:127.0.0.1:$1" "$HOST" >/dev/null 2>"$ERR" || return 1
	TUNNEL=$1
}
# Opens the link again after a reconnect, then sends the worktree again and
# follows the logs. Returns 1 when that could not be done.
link_again() {
	local n
	n=$(remote_port) || return 1
	open_tunnel "$n" || return 1
	touch "$CTL_DIR/resend"
	rm -f "$CTL_DIR/hold"
	start_follow new
}
link_up() {
	local n
	n=$(remote_port) || fail "could not find the port of service $SERVICE on $MNAME: $(last_line "$ERR" "docker compose port gave none")"
	open_tunnel "$n" || fail "could not open the link on localhost:$PORT: $(last_line "$ERR" "ssh -O forward failed")"
}

# ---- What is sent ---------------------------------------------------------------
# M3's rule: every file git does not ignore, never .git or .harness. rsync
# sends exactly that list of files ($MANIFEST.next, made here), so a
# git-ignored path is never read as a pattern. The list is kept ($MANIFEST),
# and a deletion is mirrored only for a file on it, so what the stack makes
# in the copy itself (node_modules, build output) is never deleted.
# Returns 1, with the reason in sync.err and the lists untouched, when git
# cannot list the files: an empty list would delete everything sent before.
read_git() {
	git --no-optional-locks -c core.fsmonitor=false -c core.hooksPath=/dev/null -c core.pager=cat "$@"
}
PRUNE=()
# $1 as a find -path pattern that matches only itself.
find_literal() { printf '%s' "$1" | sed 's/[][*?\\]/\\&/g'; }
WT_FIND=$(find_literal "$WT")
# Prints the files to send in the repository at folder $1 of the worktree
# ("" for the worktree), NUL-separated. A folder git lists whole (a
# submodule, a repository inside this one) is listed by its own git, with
# its own ignore rules, so its .git and the files it ignores stay here; one
# with no .git (a submodule not checked out) has nothing to send. Returns 1
# when git cannot list one.
list_repo() {
	local base=${1:+$1/} p listed rc=0
	listed=$(mktemp "$CTL_DIR/listed.XXXXXX") || return 1
	read_git -C "$WT/$1" ls-files -z -co --exclude-standard >"$listed" 2>"$CTL_DIR/sync.err" || rc=1
	while [ $rc = 0 ] && IFS= read -r -d '' p; do
		p=${p%/}
		# .git at any depth (one that is no repository is listed as a file).
		case "$p" in .git | .git/* | */.git | */.git/* | .harness | .harness/*) continue ;; esac
		p=$base$p
		if [ -d "$WT/$p" ] && [ ! -L "$WT/$p" ]; then
			if [ -e "$WT/$p/.git" ]; then
				list_repo "$p" || rc=1
			fi
		elif [ -e "$WT/$p" ] || [ -L "$WT/$p" ]; then
			# Tracked files deleted from the worktree are still listed.
			printf '%s\0' "$p"
		fi
	done <"$listed"
	rm -f "$listed"
	return $rc
}
make_lists() {
	local p q ignored=$CTL_DIR/ignored
	if ! read_git -C "$WT" ls-files -z -o -i --exclude-standard --directory >"$ignored" 2>"$CTL_DIR/sync.err"; then
		printf 'git could not list the files: %s\n' "$(last_line "$CTL_DIR/sync.err" "no message")" >"$CTL_DIR/sync.err"
		return 1
	fi
	if ! list_repo "" | while IFS= read -r -d '' p; do
		# The lists are one path a line: a name with a line break in it
		# would read as other paths, so it is not sent.
		case "$p" in
		*$'\n'*) printf 'remote: not sending %q: its name has a line break\n' "$p" >&2 ;;
		*) printf '%s\n' "$p" ;;
		esac
	done | LC_ALL=C sort -u >"$MANIFEST.next"; then
		printf 'git could not list the files: %s\n' "$(last_line "$CTL_DIR/sync.err" "no message")" >"$CTL_DIR/sync.err"
		return 1
	fi
	# rsync reads a line starting with # or ; as a comment: ./ keeps it a path.
	sed 's|^|./|' "$MANIFEST.next" >"$CTL_DIR/files" || return 1
	# Ignored files and folders are left out of the change check, so a log
	# written every second starts no sync.
	PRUNE=()
	while IFS= read -r -d '' p; do
		q=${p#./}
		q=${q%/}
		PRUNE+=(-o -path "$WT_FIND/$(find_literal "$q")")
	done <"$ignored"
}
# Whether a file changed since the last sync started. Directory times catch
# deletions.
changed() {
	[ -e "$STAMP" ] || return 0
	[ -n "$(find "$WT" \( -path "$WT_FIND/.git" -o -path "$WT_FIND/.harness" ${PRUNE[@]+"${PRUNE[@]}"} \) -prune \
		-o -newer "$STAMP" -print 2>/dev/null | head -n 1)" ]
}
# Sends the files on the list into the copy, then deletes there the files
# that left it since the last sync; make_lists first. --force lets a file
# replace a folder of the same name. A file deleted after the list was made
# fails this sync; the next one lists afresh. rsync's side runs in the copy
# (see make_wrappers), so a copy Stop removed is never made again.
rsync_now() {
	: >"$CTL_DIR/undeleted"
	OO_RSYNC_DIR=$COPY rsync -a --force --files-from="$CTL_DIR/files" -e "$CTL_DIR/rsh" \
		"$WT/" oo-remote:./ || return 1
	if [ -f "$MANIFEST" ]; then
		LC_ALL=C comm -23 "$MANIFEST" "$MANIFEST.next" >"$CTL_DIR/deleted"
		if [ -s "$CTL_DIR/deleted" ]; then
			{
				remote_path
				printf 'COPY=%s\n' "$(sq "$COPY")"
				printf '%s\n' 'cd || exit 1' 'cd -- "$COPY" || exit 1' 'top=$(pwd -P) || exit 1'
				# Each path comes with a + in front, so no path can be the
				# end marker. A path whose folder is not a real folder in the
				# copy (a symlink to elsewhere) is left alone: rm would
				# delete outside the copy.
				# A file rm could not delete is printed, and stays on the
				# list to try again: rm -f says nothing for one already gone,
				# and a folder that took its place (or its parent's) is no
				# file to retry.
				printf '%s\n' 'while IFS= read -r f; do' \
					'  f=${f#+}' \
					'  d=${f%/*}' \
					'  if [ "$d" != "$f" ] && [ "$(cd -P -- "$d" 2>/dev/null && pwd)" != "$top/$d" ]; then continue; fi' \
					'  if ! e=$(LC_ALL=C rm -f -- "$f" 2>&1); then' \
					'    case "$e" in *[Ii]"s a directory"* | *[Nn]"ot a directory"*) ;; *) printf "%s\n" "$f"; continue ;; esac' \
					'  fi' \
					'  while [ "$d" != "$f" ] && rmdir -- "$d" 2>/dev/null; do f=$d; d=${d%/*}; done' \
					"done <<'OO_REMOTE_DELETED_END'"
				sed 's/^/+/' "$CTL_DIR/deleted"
				echo 'OO_REMOTE_DELETED_END'
			} | "$SSH" "$HOST" 'bash -s' >"$CTL_DIR/undeleted" || return 1
			if [ -s "$CTL_DIR/undeleted" ]; then
				say "could not delete $(sed -n 1p "$CTL_DIR/undeleted") on $MNAME ($(wc -l <"$CTL_DIR/undeleted" | tr -d ' ') in all); trying again in ${POLL}s" >&2
				LC_ALL=C sort -u "$MANIFEST.next" "$CTL_DIR/undeleted" -o "$MANIFEST.next" || return 1
			fi
		fi
	fi
	mv -f "$MANIFEST.next" "$MANIFEST"
}
# Whether process $1 still runs (a zombie has exited).
alive() {
	local st
	st=$(ps -o stat= -p "$1" 2>/dev/null) || return 1
	case "$st" in '' | Z*) return 1 ;; esac
}
# Ends the sync running in subshell $1 and waits for it. Its rsync (or ssh),
# and rsync's own ssh, would outlive the subshell and keep writing, so they
# go first (TERM, then KILL 5 s on), and nothing returns until each has
# exited: the next sync never overlaps them.
end_sync() {
	local i=0 kids k
	kids=$(pgrep -P "$1" 2>/dev/null)
	for k in $kids; do kids="$kids $(pgrep -P "$k" 2>/dev/null)"; done
	# shellcheck disable=SC2086 # a list of pids
	[ -n "$kids" ] && kill -TERM $kids 2>/dev/null
	while kill -0 "$1" 2>/dev/null && [ $i -lt 50 ]; do
		sleep 0.1
		i=$((i + 1))
	done
	# shellcheck disable=SC2086
	[ -n "$kids" ] && kill -KILL $kids 2>/dev/null
	kill -KILL "$1" 2>/dev/null
	wait "$1" 2>/dev/null
	i=0
	for k in $kids; do
		while alive "$k" && [ $i -lt 50 ]; do
			sleep 0.1
			i=$((i + 1))
		done
	done
}
# Polls for changes and sends them. Reports stale=1 when a change has waited
# more than STALE_AFTER seconds or a deletion the machine refused is still
# there, and stale=0 once a sync that started after the latest change
# succeeds with every deletion done.
sync_loop() {
	local pending=0 since=0 stale=0 started rpid='' retry_at=''
	trap - EXIT
	trap '[ -n "$rpid" ] && end_sync "$rpid"; exit 0' HUP INT TERM
	# Deletions the machine refused are tried again POLL seconds on, with no
	# edit needed to start that sync. Until then the copy is not current.
	if [ -s "$CTL_DIR/undeleted" ]; then
		retry_at=$(($(now) + POLL))
		report "stale=1"
		stale=1
	fi
	while kill -0 "$SCRIPT_PID" 2>/dev/null; do
		if [ $pending = 0 ] && [ -n "$retry_at" ] && [ "$(now)" -ge "$retry_at" ]; then
			pending=1
			since=$(now)
			retry_at=''
		fi
		# After a reconnect the worktree is sent again, changed or not.
		if [ $pending = 0 ] && [ -e "$CTL_DIR/resend" ]; then
			rm -f "$CTL_DIR/resend"
			pending=1
			since=$(now)
		fi
		if [ $pending = 0 ] && changed; then
			pending=1
			since=$(now)
		fi
		# No sync while the machine is being checked after a drop (hold).
		if [ $pending = 1 ] && [ ! -e "$CTL_DIR/hold" ] && ! standing_down &&
			"$SSH" -O check "$HOST" >/dev/null 2>&1; then
			started=$(now)
			touch "$STAMP.next"
			if make_lists; then
				rsync_now >/dev/null 2>"$CTL_DIR/sync.err" &
			else
				false &
			fi
			rpid=$!
			while kill -0 "$rpid" 2>/dev/null; do
				if [ $stale = 0 ] && [ $(($(now) - since)) -gt "$STALE_AFTER" ]; then
					report "stale=1"
					stale=1
				fi
				if [ $(($(now) - started)) -gt "$SYNC_TIMEOUT" ]; then
					end_sync "$rpid"
					printf 'timed out after %ss\n' "$SYNC_TIMEOUT" >"$CTL_DIR/sync.err"
				fi
				kill -0 "$SCRIPT_PID" 2>/dev/null || end_sync "$rpid"
				sleep 1
			done
			if wait "$rpid"; then
				rpid=''
				[ -s "$CTL_DIR/sync.err" ] && cat "$CTL_DIR/sync.err" >&2
				mv -f "$STAMP.next" "$STAMP"
				retry_at=''
				[ -s "$CTL_DIR/undeleted" ] && retry_at=$(($(now) + POLL))
				if changed; then
					since=$started
				else
					pending=0
					# A refused deletion keeps it stale (the retry is not
					# pending, so it waits POLL seconds, not TICK).
					if [ -s "$CTL_DIR/undeleted" ]; then
						if [ $stale = 0 ]; then
							report "stale=1"
							stale=1
						fi
					elif [ $stale = 1 ]; then
						report "stale=0"
						stale=0
					fi
				fi
			else
				rpid=''
				say "sync failed: $(last_line "$CTL_DIR/sync.err" "rsync failed")" >&2
			fi
		fi
		if [ $pending = 1 ] && [ $stale = 0 ] && [ $(($(now) - since)) -gt "$STALE_AFTER" ]; then
			report "stale=1"
			stale=1
		fi
		sleep "$TICK"
	done
}

# ---- Connecting -----------------------------------------------------------------
# Closes the connection and waits for its ssh to end: an ssh still ending
# would remove the next one's control socket (the same path).
close_master() {
	local i=0
	"$SSH" -O exit "$HOST" >/dev/null 2>&1
	if [ -n "$MASTER" ]; then
		kill "$MASTER" 2>/dev/null
		while alive "$MASTER" && [ $i -lt 20 ]; do
			sleep 0.1
			i=$((i + 1))
		done
		kill -KILL "$MASTER" 2>/dev/null
	fi
	MASTER=''
	TUNNEL=''
}
# The environment is gone from the machine: Ended. The id is forgotten (an
# empty id= clears it, so the next Start does not carry it).
on_gone() {
	say "nothing of $NAME is left on $MNAME"
	report "disconnected=0"
	report "stale=0"
	report "note=nothing of $NAME was left on $MNAME"
	report "id="
	report "gone=1"
	exit 0
}
# Reports disconnected=1 and connects again, retrying with backoff for as
# long as it takes, a changed host key aside. $1 is "check" after a drop
# while running: the machine is then checked before anything else (see the
# top of this script). With "start" (a Start that carried an id) it just
# returns once connected, for the Start to bring the stack up in place.
reconnect() {
	local attempt=0 delay=$BACKOFF_FIRST answer why
	touch "$CTL_DIR/hold"
	report "disconnected=1"
	while :; do
		while standing_down; do pause "$TICK"; done
		attempt=$((attempt + 1))
		report "note=lost the connection to $MNAME; retrying (attempt $attempt)"
		say "lost the connection to $MNAME; retrying (attempt $attempt)"
		close_master
		if start_master; then
			[ "$1" = start ] && break
			if ! answer=$(what_is_left); then
				why=$(last_line "$ERR" "no answer")
				say "could not check $MNAME: $why" >&2
			else
				case $answer in
				running)
					if link_again; then
						break
					fi
					say "could not open the link again: $(last_line "$ERR" "no answer")" >&2
					;;
				stopped)
					report "disconnected=0"
					fail "the stack stopped on $MNAME while disconnected"
					;;
				nothing) on_gone ;;
				leftovers)
					say "the stack is gone from $MNAME; removing what it left"
					if ! remove_leftovers; then
						why=$(last_line "$ERR" "no message")
						report "disconnected=0"
						fail "could not remove what is left of $NAME on $MNAME: $why"
					fi
					if answer=$(what_is_left); then
						[ "$answer" = nothing ] && on_gone
						report "disconnected=0"
						fail "$NAME is still on $MNAME ($answer) after removing what it left"
					fi
					say "could not check $MNAME: $(last_line "$ERR" "no answer")" >&2
					;;
				esac
			fi
		elif host_key_failed; then
			report "disconnected=0"
			fail "could not reach $MNAME: $(host_key_note)"
		else
			say "could not connect ($(ssh_message)); trying again in ${delay}s"
		fi
		pause "$delay"
		delay=$((delay * 2))
		[ "$delay" -gt "$BACKOFF_MAX" ] && delay=$BACKOFF_MAX
	done
	rm -f "$CTL_DIR/hold"
	report "disconnected=0"
	report "note="
}
# Connects, trying three times RETRY_WAIT apart; a host key that changed is
# never retried. When the record carries an id, something of this
# environment may be on the machine, so it shows Disconnected and keeps
# trying instead of failing.
connect_first() {
	local try
	for try in 1 2 3; do
		say "connecting to $MNAME"
		start_master && return 0
		host_key_failed && fail "could not reach $MNAME: $(host_key_note)"
		[ -n "$CARRIED_ID" ] && break
		[ "$try" = 3 ] && fail "could not reach $MNAME: $(ssh_message)"
		say "could not connect ($(ssh_message)); trying again in ${RETRY_WAIT}s"
		pause "$RETRY_WAIT"
	done
	say "could not connect ($(ssh_message))"
	reconnect start
}

CARRIED_ID=$(sed -n 's/^id=//p' "$ENV_FILE" 2>/dev/null | tail -n 1 | tr -d '[:space:]')
connect_first

# Read-only checks first: a machine that cannot run the stack fails with
# nothing made on it, so the environment ends Failed, not Left running.
say "checking $MNAME"
out=$({
	remote_path
	cat <<'EOF'
cd || exit 1
command -v rsync >/dev/null 2>&1 || exit 11
v=$(docker compose version --short 2>/dev/null) || v=$(docker compose version 2>/dev/null) || exit 12
printf 'compose %s\n' "$v" | head -n 1
EOF
} | on_machine)
case $? in
0) ;;
11) fail "rsync not found on $MNAME: install it there" ;;
12) fail "docker compose not found on $MNAME" ;;
*) fail "could not check $MNAME: $(last_line "$ERR" "no message")" ;;
esac
out=$(printf '%s\n' "$out" | sed -n 's/^compose //p')
version=$(compose_version "$out") || fail "could not read the Docker Compose version on $MNAME: ${out:-no answer}"
compose_new_enough "$version" || fail "Docker Compose $version is too old: 2.24.4 or later is needed"

# From here on something may be made on the machine: an id makes the
# environment Left running, not Failed, should this script end.
report "id=$NAME@$HOST"

say "preparing $FOLDER on $MNAME"
{
	remote_path
	printf 'COPY=%s\nOWN=%s\n' "$(sq "$COPY")" "$(sq "$OWN")"
	printf '%s\n' 'cd && mkdir -p -- "$COPY" "$OWN"'
} | on_machine >/dev/null ||
	fail "could not prepare $FOLDER on $MNAME: $(last_line "$ERR" "no message")"
OO_RSYNC_DIR=$OWN rsync -a -e "$CTL_DIR/rsh" "$OVERRIDE" oo-remote:./ 2>"$ERR" ||
	fail "could not send the compose override to $MNAME: $(last_line "$ERR" "rsync failed")"

say "sending the worktree to $MNAME"
synced=0
for _ in 1 2 3; do
	touch "$STAMP.next"
	if make_lists && rsync_now 2>"$CTL_DIR/sync.err"; then
		[ -s "$CTL_DIR/sync.err" ] && cat "$CTL_DIR/sync.err" >&2
		mv -f "$STAMP.next" "$STAMP"
		synced=1
		break
	fi
	say "sync failed: $(last_line "$CTL_DIR/sync.err" "rsync failed")" >&2
	master_up || connect_first
done
[ $synced = 1 ] || fail "could not send the worktree: $(last_line "$CTL_DIR/sync.err" "rsync failed")"

while standing_down; do pause "$TICK"; done
# Built and created, nothing started: the ports and networks compose
# resolved on the machine (includes, its variables) are checked before
# anything listens.
say "building the stack on $MNAME"
if ! {
	compose_script
	printf '%s\n' '"${compose[@]}" create --build --remove-orphans'
} | in_tab; then
	fail "docker compose create failed on $MNAME: $(last_line "$ERR" "no message")"
fi
ports_private || fail "$PORTS_NOTE"
say "starting the stack on $MNAME"
if ! {
	compose_script
	printf '%s\n' '"${compose[@]}" up -d --remove-orphans'
} | in_tab; then
	# What did start may publish a port all the same.
	why=$(last_line "$ERR" "no message")
	ports_private || fail "docker compose up failed on $MNAME: $why; $PORTS_NOTE"
	fail "docker compose up failed on $MNAME: $why"
fi
ports_private || fail "$PORTS_NOTE"

link_up
say "the link is http://localhost:$PORT"
start_follow all
sync_loop &
SYNC_PID=$!
disown "$SYNC_PID"

NEXT=$(($(now) + POLL))
while :; do
	pause "$TICK"
	standing_down && continue
	if ! master_up; then
		kill "$FOLLOW_PID" 2>/dev/null
		FOLLOW_PID=''
		reconnect check
		NEXT=$(($(now) + POLL))
		continue
	fi
	if [ -n "$FOLLOW_PID" ] && ! kill -0 "$FOLLOW_PID" 2>/dev/null; then
		FOLLOW_PID=''
		NEXT=0
	fi
	if [ "$(now)" -ge "$NEXT" ]; then
		linked_state
		case $LINKED in
		running) [ -n "$FOLLOW_PID" ] || start_follow new ;;
		stopped)
			standing_down && continue
			fail "the linked service $SERVICE stopped (status $LINKED_STATUS)"
			;;
		esac
		NEXT=$(($(now) + POLL))
	fi
done
