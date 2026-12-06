#!/usr/bin/env bash
# openOrchestra's stop script for an environment on your own machine (the
# built-in remote backend). It sends no code: it removes what remote-start.sh
# made there over SSH and checks that nothing is left.
#
# It reads the machine from the OO_REMOTE_* values the environment's record
# carries, so it reaches the machine the environment started on whatever
# Settings says now. It:
#   1. connects, trying three times (10 s each, 5 s apart);
#   2. removes the compose project with its volumes and the images it built
#      (docker compose down -v --rmi local), anything of the project's that
#      down left, then the copy of the worktree and the script's own folder;
#   3. checks that no container, volume, network or folder of it is left.
# It exits 0 (and reports gone=1) only from a check that ran and saw nothing.
# Otherwise it exits 1 and the environment stays Left running, so another
# Stop can try again.
set -o pipefail

# For tests: how long things wait, in seconds.
BUDGET=${OO_REMOTE_STOP_BUDGET:-100}
RETRY_WAIT=${OO_REMOTE_RETRY_WAIT:-5}
CONNECT_WAIT=${OO_REMOTE_CONNECT_WAIT:-12}

say() { printf 'remote: %s\n' "$1"; }
fail() {
	say "$1" >&2
	exit 1
}
now() { date +%s; }
pause() {
	sleep "$1" &
	wait $! 2>/dev/null
}

# ---- Shared with remote-start.sh: keep both copies the same (a test checks) ----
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
ssh_options
mkdir -p "$HARNESS_ENV_DIR" || fail "cannot create $HARNESS_ENV_DIR"
ENV_FILE=$HARNESS_ENV_FILE
STATE=$HARNESS_ENV_DIR
report() { printf '%s\n' "$1" >>"$ENV_FILE"; }
DEADLINE=$(($(now) + BUDGET))
left() { echo $((DEADLINE - $(now))); }

# Tells a start script still running in the tab (Stop runs before the app
# ends it) to stand down: it sends nothing and reacts to nothing while this
# names a live process, or says done once this succeeded.
STOPPING=$STATE/remote-stopping
printf '%s\n' "$$" >"$STOPPING.tmp" && mv -f "$STOPPING.tmp" "$STOPPING"

CTL_DIR=''
MASTER=''
OK=0
# shellcheck disable=SC2329 # run by the EXIT trap
cleanup() {
	trap - EXIT HUP INT TERM
	if [ -n "$CTL_DIR" ]; then
		[ -n "$SSH" ] && "$SSH" -O exit "$HOST" >/dev/null 2>&1
		[ -n "$MASTER" ] && kill "$MASTER" 2>/dev/null
		rm -rf "$CTL_DIR"
	fi
	if [ "$OK" = 1 ]; then
		printf 'done\n' >"$STOPPING"
	else
		rm -f "$STOPPING"
	fi
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

# A short path: macOS limits socket paths to 104 bytes.
CTL_DIR=$(mktemp -d /tmp/oo-remote.XXXXXX) || fail "mktemp failed"
OUT=$CTL_DIR/out
ERR=$CTL_DIR/err
IN=$CTL_DIR/in
SSH=''
make_wrappers || fail "cannot write the ssh wrapper in $CTL_DIR"

# Runs "$@" with stdin from $IN and output in $OUT and $ERR, ended at the
# deadline (TERM, then KILL 2 s later): a call ended so proves nothing.
bounded() {
	local p i
	"$@" <"$IN" >"$OUT" 2>"$ERR" &
	p=$!
	while kill -0 "$p" 2>/dev/null; do
		if [ "$(left)" -le 0 ]; then
			kill "$p" 2>/dev/null
			i=0
			while kill -0 "$p" 2>/dev/null && [ $i -lt 10 ]; do
				sleep 0.2
				i=$((i + 1))
			done
			kill -KILL "$p" 2>/dev/null
			wait "$p" 2>/dev/null
			: >"$OUT"
			echo "timed out after ${BUDGET}s" >"$ERR"
			return 124
		fi
		sleep 0.1
	done
	wait "$p"
}
# Runs the bash script on stdin on the machine; its output on stdout.
on_machine() {
	local rc
	cat >"$IN"
	bounded "$SSH" "$HOST" 'bash -s'
	rc=$?
	cat "$OUT"
	return $rc
}
# The last non-empty line of file $1, or $2 when it has none.
last_line() {
	local line
	line=$(sed -n '/[^[:space:]]/p' "$1" 2>/dev/null | tail -n 1)
	printf '%s' "${line:-$2}"
}

say "connecting to $MNAME"
for try in 1 2 3; do
	start_master && break
	host_key_failed && fail "could not reach $MNAME: $(host_key_note)"
	[ $try = 3 ] && fail "could not reach $MNAME: $(ssh_message)"
	say "could not connect ($(ssh_message)); trying again in ${RETRY_WAIT}s"
	pause "$RETRY_WAIT"
done

say "removing $NAME from $MNAME"
if ! remove_leftovers; then
	cat "$ERR" >&2
	fail "could not remove $NAME from $MNAME: $(last_line "$ERR" "no message")"
fi
[ -s "$ERR" ] && cat "$ERR" >&2

say "checking that nothing of $NAME is left on $MNAME"
if ! answer=$(what_is_left); then
	fail "could not check what is left of $NAME on $MNAME: $(last_line "$ERR" "no answer")"
fi
if [ "$answer" != nothing ]; then
	fail "$NAME is still on $MNAME ($answer) after removing it. Stop again to retry."
fi
say "nothing of $NAME is left on $MNAME"
OK=1
# Forget the id (an empty id= clears it, so the next Start does not carry it).
report "id="
report "gone=1"
exit 0
