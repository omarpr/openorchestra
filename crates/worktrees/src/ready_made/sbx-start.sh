#!/usr/bin/env bash
# Sends a copy of this worktree (except git-ignored files) to a Docker
# Sandboxes sandbox and runs the project there: in Docker's cloud on your
# Docker account by default, or in a VM on this Mac with SBX_CLOUD=0. Values
# named in SBX_SECRETS go to Docker's secret store, not into the sandbox.
#
# openOrchestra's ready-made start script for Docker Sandboxes (sbx, tested
# with v0.55.0). It runs in the foreground of the task's Environment tab, and
# the environment is running for as long as it runs. It:
#   1. finds this environment's sandbox or creates one. A cloud sandbox is
#      deleted SBX_TTL after the last connection to it closes, and after 24
#      hours at most.
#   2. opens one SSH connection to it, which carries the link
#      http://localhost:$HARNESS_ENV_PORT (private to this Mac) and the sync
#   3. sends the worktree, runs RUN_CMD in it, and sends each later edit
#      within a few seconds, deletions included
#   4. reports gone=1 when the sandbox is gone, so the task shows Ended
# Its Stop pair removes the sandbox and the secrets this script stored; when
# the sandbox expires, this script removes the secrets itself.
#
# What leaves this Mac:
#   - Every file git does not ignore (a .env that git does not ignore too),
#     and the paths in SYNC_ALSO, as they are.
#   - The values named in SBX_SECRETS, to sbx's secret store, scoped to this
#     sandbox. They only cover outbound HTTP requests to the named host: the
#     sandbox sees a placeholder, and the sbx proxy puts the real value in
#     that request's header. A value the project uses itself (a database
#     password, a signing key, a key it checks on incoming requests) cannot
#     be a placeholder: send it with SYNC_ALSO (it leaves the Mac in the
#     clear) or leave it out. They are stored right before the sandbox is
#     made, because sbx applies them when a sandbox starts: a changed value,
#     or a name added later, needs a new sandbox (Stop, then Start). They
#     are removed with the sandbox. sbx's set-custom is experimental.
#   - Global sbx service secrets (sbx secret set github and the like) already
#     reach every sandbox.
#
# Cloud: the SSH gateway's host key is checked against the one sbx writes to
# ~/.ssh/sandboxes/known_hosts. Without that file it is trusted the first
# time this environment connects and pinned after that. Your ~/.ssh/config
# is not touched. What the sandbox can reach is the cloud
# network policy's call: see sbx --cloud policy.
#
# Local (SBX_CLOUD=0): the VM mounts the whole worktree live at the same
# path, so nothing is synced and a .env there is readable inside the VM.
# The project must listen on 0.0.0.0 for the link to reach it. This takes no
# load off the Mac; it is for trying the scripts without the cloud.

# ---- Settings ---------------------------------------------------------------
# 1: a sandbox in Docker's cloud. 0: a local sbx VM on this Mac.
SBX_CLOUD=1
# The command that runs the project, in the synced folder inside the sandbox.
# Empty: docker compose up --build --remove-orphans when the worktree has a
# compose file. It must keep running in the foreground (no -d, no &): start
# ends when it exits. Make the project listen on 0.0.0.0. The sandbox is Debian
# with docker, git and curl but no node or python: install what the project
# needs here (it runs again on every start).
RUN_CMD=''
# The port the project listens on inside the sandbox. Required.
APP_PORT=''
# Sandbox size: 2 vCPU / 4 GB is the "small" shape, $0.14 an hour at list price.
SBX_CPUS=2
SBX_MEMORY=4g
# How long a cloud sandbox lives with nothing connected; then it is deleted.
SBX_TTL=30m
# Space-separated git-ignored paths to send anyway, such as .env. Each is a
# path git lists as ignored (a file, or a whole ignored folder).
SYNC_ALSO=''
# Space-separated NAME=host or NAME=host:Header entries, such as
# CF_API_TOKEN=api.cloudflare.com. NAME's value comes from this script's
# environment, else from a NAME=value line in the worktree's .env. Without a
# Header the proxy sends "Authorization: Bearer <value>". host is an exact DNS
# name. A NAME also defined in a SYNC_ALSO file or a file in a SYNC_ALSO
# folder, or in a .env that git does not ignore, is refused.
SBX_SECRETS=''
# ---- End of settings --------------------------------------------------------

set -o pipefail

# For tests: how often things are checked, in seconds.
POLL=${OO_SBX_POLL:-30}
TICK=${OO_SBX_TICK:-2}
STALE_AFTER=${OO_SBX_STALE_AFTER:-5}
BACKOFF_MAX=${OO_SBX_BACKOFF_MAX:-30}
CONNECT_WAIT=${OO_SBX_CONNECT_WAIT:-40}
SYNC_TIMEOUT=${OO_SBX_SYNC_TIMEOUT:-300}

WT=${HARNESS_WORKTREE:-$PWD}
ENV_FILE=$HARNESS_ENV_FILE
STATE=$HARNESS_ENV_DIR
NAME=$HARNESS_ENV_NAME
PORT=$HARNESS_ENV_PORT
SCRIPT_PID=$$
HOST_ALIAS=oo-sbx
REMOTE_DIR=workspace

report() { printf '%s\n' "$1" >>"$ENV_FILE"; }
say() { printf 'sbx: %s\n' "$1"; }
fail() {
	report "note=$1"
	say "$1" >&2
	exit 1
}
now() { date +%s; }
# The first non-empty line of file $1, or $2 when it has none.
first_line() {
	local line
	line=$(sed -n '/[^[:space:]]/{p;q;}' "$1" 2>/dev/null)
	printf '%s' "${line:-$2}"
}
rand_hex() { od -An -N12 -tx1 /dev/urandom | tr -d ' \n'; }
# Sleep without holding back the traps below.
pause() {
	sleep "$1" &
	wait $! 2>/dev/null
}

mkdir -p "$STATE" || fail "cannot create $STATE"
ERR=$(mktemp "${TMPDIR:-/tmp}/oo-sbx-err.XXXXXX") || fail "mktemp failed"
trap 'rm -f "$ERR"' EXIT

case $SBX_CLOUD in
1)
	MODE=cloud
	SBX=(sbx --no-input --cloud)
	;;
0)
	MODE=local
	SBX=(sbx --no-input)
	;;
*) fail "SBX_CLOUD must be 1 (cloud) or 0 (a local VM)" ;;
esac

# ---- JSON from sbx: jq when there is one, else sed for the few fields used ---
HAVE_JQ=0
command -v jq >/dev/null 2>&1 && HAVE_JQ=1
# For tests: as if there were no jq.
[ "${OO_SBX_NO_JQ:-0}" = 1 ] && HAVE_JQ=0
# The id (cloud) or name (local) of the sandbox named $1, from `ls --json` on stdin.
id_by_name() {
	if [ $HAVE_JQ = 1 ]; then
		if [ "$MODE" = cloud ]; then
			jq -r --arg n "$1" '.[]? | select(.name == $n) | .id // empty' 2>/dev/null | head -n 1
		else
			jq -r --arg n "$1" '.[]? | select(.name == $n) | .name' 2>/dev/null | head -n 1
		fi
	else
		local field=id
		[ "$MODE" = cloud ] || field=name
		tr '{' '\n' | tr '}' '\n' | grep -E "\"name\": *\"$1\"" |
			sed -nE "s/.*\"$field\": *\"([^\"]*)\".*/\1/p" | head -n 1
	fi
}
# Whether stdin is an empty list ([], null or nothing): without jq, only
# that proves no sandbox exists, as a shell match cannot check JSON.
empty_list() {
	case "$(tr -d ' \t\r\n')" in '' | null | '[]') return 0 ;; esac
	return 1
}
# Whether stdin is a whole JSON list, as `ls --json` prints ([] when there
# are none; null or nothing counts as none too): a cut-off one finds no
# sandbox, which must not count as "none".
valid_list() {
	local s
	s=$(tr -d ' \t\r\n')
	case "$s" in '' | null) return 0 ;; esac
	if [ $HAVE_JQ = 1 ]; then
		printf '%s' "$s" | jq -e 'type == "array"' >/dev/null 2>&1
	else
		case "$s" in \[*\]) return 0 ;; esac
		return 1
	fi
}
# Top-level field $1 of the JSON object on stdin, as text.
json_field() {
	if [ $HAVE_JQ = 1 ]; then
		jq -r --arg f "$1" '.[$f] // empty | tostring' 2>/dev/null
	else
		sed -nE "s/.*\"$1\": *\"?([^\",}]*)\"?.*/\1/p" | head -n 1
	fi
}
# Epoch seconds of an RFC 3339 time, or nothing.
to_epoch() {
	[ -n "$1" ] && [ $HAVE_JQ = 1 ] || return 0
	jq -rn --arg t "$1" '$t | sub("\\.[0-9]+"; "") | sub("\\+00:00$"; "Z") | fromdateiso8601' 2>/dev/null
}

# ---- Settings checks: nothing is created when one fails ----------------------
case "$APP_PORT" in
'') fail "set APP_PORT in start.sh" ;;
*[!0-9]* | 0* | ??????*) fail "APP_PORT must be a port number from 1 to 65535" ;;
esac
[ "$APP_PORT" -le 65535 ] || fail "APP_PORT must be a port number from 1 to 65535"
if [ -z "$RUN_CMD" ]; then
	for f in compose.yaml compose.yml docker-compose.yaml docker-compose.yml; do
		if [ -f "$WT/$f" ]; then
			RUN_CMD='docker compose up --build --remove-orphans'
			break
		fi
	done
	[ -n "$RUN_CMD" ] || fail "set RUN_CMD in start.sh"
fi
command -v sbx >/dev/null 2>&1 || fail "sbx not found on PATH"
SBX_BIN=$(command -v sbx)
if [ "$MODE" = cloud ]; then
	for tool in ssh rsync git; do
		command -v "$tool" >/dev/null 2>&1 || fail "$tool not found on PATH"
	done
fi

# git for reading the worktree, ignoring settings in it that would run a
# program (fsmonitor, hooks, a pager) or take a lock.
read_git() {
	git --no-optional-locks -c core.fsmonitor=false -c core.hooksPath=/dev/null -c core.pager=cat "$@"
}

# Whether file $2 defines variable $1.
defines() { grep -Eq "^[[:space:]]*(export[[:space:]]+)?$1[[:space:]]*=" "$2" 2>/dev/null; }
# The value of $1 in the worktree's .env, its surrounding quotes removed.
dotenv_value() {
	sed -nE "s/^[[:space:]]*(export[[:space:]]+)?$1[[:space:]]*=[[:space:]]*//p" "$WT/.env" |
		tail -n 1 | tr -d '\r' |
		sed -E "s/[[:space:]]+\$//; s/^\"(.*)\"\$/\\1/; s/^'(.*)'\$/\\1/"
}
is_dns_name() {
	local re='^([A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?$'
	[[ $1 =~ $re ]]
}
# $1 without a leading ./ or a trailing /.
plain_path() {
	local p=${1#./}
	printf '%s' "${p%/}"
}

# The synced file that defines variable $1, if any: a SYNC_ALSO file or a
# file in a SYNC_ALSO folder, or a .env that git does not ignore (it is sent
# like any other file).
synced_definer() {
	local p f
	for p in $SYNC_ALSO; do
		p=$(plain_path "$p")
		if [ -d "$WT/$p" ]; then
			f=$(cd "$WT" && find "$p" -type f -exec grep -lE "^[[:space:]]*(export[[:space:]]+)?$1[[:space:]]*=" {} + 2>/dev/null | head -n 1)
		elif [ -f "$WT/$p" ] && defines "$1" "$WT/$p"; then
			f=$p
		fi
		if [ -n "$f" ]; then
			printf '%s' "$f"
			return 0
		fi
	done
	if [ -f "$WT/.env" ] && ! read_git -C "$WT" check-ignore -q .env 2>/dev/null && defines "$1" "$WT/.env"; then
		printf '.env'
		return 0
	fi
	return 1
}
# The name sbx's store keeps secret $1 under: lowercase, at most 63 bytes.
store_name() {
	local n
	n=$(printf '%s-%s' "$NAME" "$1" | tr '[:upper:]' '[:lower:]' |
		sed -E 's/[^a-z0-9]+/-/g; s/^-+//; s/-+$//')
	if [ ${#n} -gt 63 ]; then
		n="${n:0:56}-$(printf '%s' "$n" | cksum | cut -c1-6)"
	fi
	printf '%s' "$n"
}
SEC_N=0
for entry in $SBX_SECRETS; do
	var=${entry%%=*}
	rest=${entry#*=}
	if [ "$var" = "$entry" ] || ! [[ $var =~ ^[A-Za-z_][A-Za-z0-9_]*$ ]] || [ -z "$rest" ]; then
		fail "SBX_SECRETS entries are NAME=host or NAME=host:Header: $entry"
	fi
	host=${rest%%:*}
	header=''
	[ "$host" = "$rest" ] || header=${rest#*:}
	is_dns_name "$host" || fail "SBX_SECRETS host must be a DNS name: $entry"
	if clash=$(synced_definer "$var"); then
		fail "$var is in SBX_SECRETS and in synced $clash; remove one"
	fi
	eval "value=\${$var-}"
	if [ -z "$value" ] && [ -f "$WT/.env" ] && defines "$var" "$WT/.env"; then
		value=$(dotenv_value "$var")
	fi
	[ -n "$value" ] || fail "set $var in .env or the environment (SBX_SECRETS)"
	sname=$(store_name "$var")
	for ((j = 0; j < SEC_N; j++)); do
		if [ "${SEC_NAME[j]}" = "$sname" ]; then
			fail "SBX_SECRETS ${SEC_VAR[j]} and $var would share sbx's secret $sname; rename one"
		fi
	done
	SEC_NAME[SEC_N]=$sname
	SEC_VAR[SEC_N]=$var
	SEC_HOST[SEC_N]=$host
	SEC_HEADER[SEC_N]=$header
	SEC_VALUE[SEC_N]=$value
	SEC_N=$((SEC_N + 1))
done
unset value

# ---- Which sandbox ----------------------------------------------------------
CARRIED_ID=$(sed -n 's/^id=//p' "$ENV_FILE" 2>/dev/null | tail -n 1 | tr -d '[:space:]')
PREV_MODE=$(cat "$STATE/sbx-mode" 2>/dev/null)
# The recorded mode is where Stop looks, also with no id yet (a start killed
# between create and id=, or secrets still on record): it must not change
# until Stop has cleaned up there.
if [ -n "$PREV_MODE" ] && [ "$PREV_MODE" != "$MODE" ]; then
	[ -n "$CARRIED_ID" ] && fail "SBX_CLOUD changed while sandbox $CARRIED_ID is open; Stop it, then Start"
	fail "SBX_CLOUD changed since the last Start; Stop (it cleans up in $PREV_MODE mode), then Start"
fi

if ! LS=$("${SBX[@]}" ls --json 2>"$ERR"); then
	fail "$(first_line "$ERR" "sbx ls failed")"
fi
printf '%s' "$LS" | valid_list || fail "sbx ls gave a list that could not be read"
# Recorded before anything is created, so stop knows where to look.
printf '%s\n' "$MODE" >"$STATE/sbx-mode" || fail "cannot write $STATE/sbx-mode"

# Reads the cloud sandbox's TTL into TTL_STATE (running, stopped, gone or
# unknown) and TTL_JSON. Only sbx's own "not found" means gone.
ttl_read() {
	if ! TTL_JSON=$("${SBX[@]}" ttl --json "$ID" 2>"$ERR"); then
		if grep -qF "sandbox '$ID' not found" "$ERR"; then
			TTL_STATE=gone
		else
			TTL_STATE=unknown
		fi
	elif [ "$(printf '%s' "$TTL_JSON" | json_field stopped)" = true ]; then
		TTL_STATE=stopped
	else
		TTL_STATE=running
	fi
}
# Same for a local sandbox, from inspect.
local_read() {
	local out st
	if ! out=$("${SBX[@]}" inspect "$ID" --json 2>"$ERR"); then
		if grep -qF "sandbox '$ID' not found" "$ERR"; then
			TTL_STATE=gone
		else
			TTL_STATE=unknown
		fi
		return
	fi
	st=$(printf '%s' "$out" | json_field status)
	[ -n "$st" ] || st=$(printf '%s' "$out" | json_field state)
	case "$st" in
	*[Ss]top* | *[Ee]xited* | *[Hh]ibernat*) TTL_STATE=stopped ;;
	*) TTL_STATE=running ;;
	esac
}
read_state() {
	if [ "$MODE" = cloud ]; then ttl_read; else local_read; fi
}

# ---- Secrets: stored before create ------------------------------------------
# A secret stored on a running sandbox never reached it in a check against
# the real service (sbx's help: secrets apply "when a sandbox starts"). So
# they are stored right before create.
# Works out each secret's name and placeholder, and records them (one "name
# host placeholder" line, no values) so stop can remove them. SEC_NEW lists
# the ones that were not in the record yet.
SEC_NEW=()
prepare_secrets() {
	[ $SEC_N -gt 0 ] || return 0
	local rec="$STATE/sbx-secrets" i sname ph line
	touch "$rec"
	SEC_NEW=()
	for ((i = 0; i < SEC_N; i++)); do
		sname=${SEC_NAME[i]}
		ph=$(awk -v n="$sname" '$1 == n { print $3 }' "$rec" | tail -n 1)
		[ -n "$ph" ] || ph="sbx-oo-$(rand_hex)"
		SEC_PH[i]=$ph
		line="$sname ${SEC_HOST[i]} $ph"
		if ! grep -qxF "$line" "$rec"; then
			printf '%s\n' "$line" >>"$rec"
			SEC_NEW+=("${SEC_VAR[i]}")
		fi
	done
}
store_secrets() {
	[ $SEC_N -gt 0 ] || return 0
	local i args try msg
	for ((i = 0; i < SEC_N; i++)); do
		args=(secret set-custom --sandbox "$NAME" --host "${SEC_HOST[i]}"
			--env "${SEC_VAR[i]}" --placeholder "${SEC_PH[i]}" --value-stdin)
		[ "$MODE" = cloud ] && args+=(--name "${SEC_NAME[i]}")
		[ -n "${SEC_HEADER[i]}" ] && args+=(--header "${SEC_HEADER[i]}")
		say "storing ${SEC_VAR[i]} for ${SEC_HOST[i]} in sbx's secret store"
		for try in 1 2 3 4; do
			printf '%s' "${SEC_VALUE[i]}" | "${SBX[@]}" "${args[@]}" >/dev/null 2>"$ERR" && break
			if [ $try = 4 ]; then
				msg="could not store ${SEC_VAR[i]}: $(first_line "$ERR" "sbx secret set-custom failed")"
				drop_secrets
				fail "$msg"
			fi
			say "storing ${SEC_VAR[i]} failed ($(first_line "$ERR" "no message")); trying again"
			pause $((try * 2))
		done
	done
}
# The pid holding the secrets lock, or nothing when it names none.
lock_holder() {
	local t
	t=$(readlink "$STATE/sbx-secrets.lock" 2>/dev/null) || return 0
	printf '%s' "${t#oo-}"
}
holder_alive() {
	case "$1" in '' | *[!0-9]*) return 1 ;; esac
	[ "$1" -gt 0 ] && kill -0 "$1" 2>/dev/null
}
# Holds the lock on the secrets record while it is read and rewritten:
# Stop runs before the app ends Start's tab, and Start cleans up too when
# it sees the sandbox gone. The lock is a symbolic link naming its holder's
# pid, made in one step. A lock whose holder is gone (kill -9) is taken
# over by one contender at a time (under sbx-secrets.lock.takeover), which
# removes it only if it still names that holder. Returns 1 after $1
# seconds without it.
lock_secrets() {
	local lock="$STATE/sbx-secrets.lock" take="$STATE/sbx-secrets.lock.takeover" end holder
	end=$(($(date +%s) + $1))
	# ln into a folder would make a link inside it and succeed: a folder
	# there is no lock of ours, and is taken over below.
	until { [ -L "$lock" ] || [ ! -e "$lock" ]; } && ln -sn "oo-$SCRIPT_PID" "$lock" 2>/dev/null; do
		holder=$(lock_holder)
		if ! holder_alive "$holder"; then
			if mkdir "$take" 2>/dev/null; then
				if { [ -L "$lock" ] || [ -e "$lock" ]; } && [ "$(lock_holder)" = "$holder" ]; then
					rm -rf "$lock"
				fi
				rmdir "$take"
				continue
			fi
			# A taker that died in there: its claim lapses after a minute.
			[ -n "$(find "$take" -maxdepth 0 -mmin +1 2>/dev/null)" ] && rmdir "$take" 2>/dev/null
		fi
		[ "$(date +%s)" -lt "$end" ] || return 1
		sleep 0.2
	done
}
unlock_secrets() {
	[ "$(lock_holder)" = "$SCRIPT_PID" ] && rm -f "$STATE/sbx-secrets.lock"
	return 0
}
# What to run to remove secret $1 (placeholder $2) by hand: the record goes
# with the task once it is archived, and then nothing tries again.
rm_hint() {
	if [ "$MODE" = cloud ]; then
		printf 'sbx --cloud secret rm --sandbox %s %s -f' "$NAME" "$1"
	else
		printf 'sbx secret rm --sandbox %s --placeholder %s -f' "$NAME" "$2"
	fi
}
# Removes the recorded secrets from sbx's store: when no sandbox came of them,
# when the sandbox is gone, and leftovers before a new sandbox's are stored.
# One it cannot remove stays on record, so the next Start or Stop tries again.
drop_secrets() {
	local rec="$STATE/sbx-secrets" err="$STATE/sbx-secrets.err" sname host ph scope try
	[ -f "$rec" ] || return 0
	if ! lock_secrets 30; then
		say "the secrets are being removed elsewhere (Stop); leaving them to it" >&2
		return 0
	fi
	# The other one may have finished with them while this one waited.
	if [ ! -f "$rec" ]; then
		unlock_secrets
		return 0
	fi
	: >"$rec.left"
	while read -r sname host ph; do
		[ -n "$sname" ] || continue
		scope=("$sname")
		[ "$MODE" = cloud ] || scope=(--placeholder "$ph")
		for try in 1 2 3; do
			if "${SBX[@]}" secret rm --sandbox "$NAME" "${scope[@]}" -f >/dev/null 2>"$err" </dev/null ||
				grep -qi "not found" "$err"; then
				break
			fi
			if [ $try = 3 ]; then
				say "could not remove secret $sname ($host) from sbx's store: $(first_line "$err" "no message"). The next Start or Stop of this environment tries again; to remove it yourself: $(rm_hint "$sname" "$ph")" >&2
				printf '%s %s %s\n' "$sname" "$host" "$ph" >>"$rec.left"
			else
				pause "$try"
			fi
		done
	done <"$rec"
	rm -f "$err"
	if [ -s "$rec.left" ]; then
		mv -f "$rec.left" "$rec"
	else
		rm -f "$rec" "$rec.left"
	fi
	unlock_secrets
}

ID=''
if [ -n "$CARRIED_ID" ]; then
	ID=$CARRIED_ID
	read_state
	case $TTL_STATE in
	gone)
		say "sandbox $ID is gone; making a new one"
		# Should no new one come of it, the app must not show the old one.
		report "id="
		ID=''
		;;
	unknown) fail "could not check sandbox $ID: $(first_line "$ERR" "no answer from sbx")" ;;
	*) say "reusing sandbox $ID" ;;
	esac
fi
if [ -z "$ID" ]; then
	# A start killed between create and id= left one behind under this name.
	ID=$(printf '%s' "$LS" | id_by_name "$NAME")
	if [ -n "$ID" ]; then
		say "found sandbox $ID named $NAME"
		report "id=$ID"
	elif [ $HAVE_JQ = 0 ] && ! printf '%s' "$LS" | empty_list; then
		# One may be there all the same: making a new one would first
		# remove the secrets it uses.
		fail "without jq, the list of sandboxes cannot show whether $NAME is there; install jq, then Start again"
	fi
fi
if [ -n "$ID" ]; then
	prepare_secrets
	# Names added since the sandbox was made stay pending (sbx-secrets.pending)
	# until a new one is: the record alone would hide them from the next start.
	PENDING=()
	for ((i = 0; i < SEC_N; i++)); do
		if [[ " ${SEC_NEW[*]-} " = *" ${SEC_VAR[i]} "* ]] ||
			grep -qxF "${SEC_VAR[i]}" "$STATE/sbx-secrets.pending" 2>/dev/null; then
			PENDING+=("${SEC_VAR[i]}")
		fi
	done
	if [ ${#PENDING[@]} -gt 0 ]; then
		printf '%s\n' "${PENDING[@]}" >"$STATE/sbx-secrets.pending"
		say "${PENDING[*]} not in sandbox $ID: sbx applies secrets when a sandbox is made. Stop, then Start for a new one." >&2
	else
		rm -f "$STATE/sbx-secrets.pending"
	fi
else
	rm -f "$STATE/sbx-secrets.pending"
	drop_secrets
	prepare_secrets
	store_secrets
	if [ "$MODE" = cloud ]; then
		say "creating sandbox $NAME in Docker's cloud ($SBX_CPUS vCPU, $SBX_MEMORY, deleted $SBX_TTL after the last connection)"
		OUT=$("${SBX[@]}" create --name "$NAME" --cpus "$SBX_CPUS" --memory "$SBX_MEMORY" \
			--ttl "$SBX_TTL" --on-timeout delete shell 2>"$ERR")
		rc=$?
		ID=$(printf '%s\n' "$OUT" | grep -oE 'sbx_[A-Za-z0-9]+' | head -n 1)
	else
		say "creating local sandbox $NAME ($SBX_CPUS vCPU, $SBX_MEMORY)"
		OUT=$("${SBX[@]}" create --name "$NAME" --cpus "$SBX_CPUS" --memory "$SBX_MEMORY" \
			-p "127.0.0.1:$PORT:$APP_PORT" shell "$WT" 2>"$ERR")
		rc=$?
		[ $rc -eq 0 ] && ID=$NAME
	fi
	[ -s "$ERR" ] && cat "$ERR" >&2
	# Whether a list of sandboxes was read that shows none under the name.
	none_made=0
	if [ -z "$ID" ]; then
		# The id was not printed, or create failed after making it.
		for _ in 1 2 3; do
			if LS=$("${SBX[@]}" ls --json 2>/dev/null) && printf '%s' "$LS" | valid_list; then
				ID=$(printf '%s' "$LS" | id_by_name "$NAME")
				[ -n "$ID" ] && break
				if [ $HAVE_JQ = 1 ] || printf '%s' "$LS" | empty_list; then
					none_made=1
				fi
			fi
			sleep 2
		done
	fi
	if [ -z "$ID" ]; then
		# With no list read, a sandbox may exist: its secrets and the mode
		# stay on record, and Stop looks it up by name.
		if [ $none_made = 1 ]; then
			drop_secrets
		else
			say "could not tell whether a sandbox was made; Stop looks for it" >&2
		fi
		[ $rc -ne 0 ] && fail "create failed: $(first_line "$ERR" "no message")"
		fail "create printed no sandbox id"
	fi
	report "id=$ID"
	say "sandbox $ID"
	# A new sandbox holds nothing to delete.
	rm -f "$STATE/sbx-sent"
fi

# ---- Ending the script -------------------------------------------------------
CTL_DIR=''
MASTER=''
WATCHDOG=''
SYNC_PID=''
FOLLOW_PID=''
cleanup() {
	trap - EXIT HUP INT TERM
	local p
	for p in $SYNC_PID $FOLLOW_PID $WATCHDOG; do
		kill "$p" 2>/dev/null
	done
	if [ -n "$CTL_DIR" ]; then
		ssh -F "$CTL_DIR/config" -O exit "$HOST_ALIAS" >/dev/null 2>&1
		p=$(cat "$CTL_DIR/master.pid" 2>/dev/null)
		[ -n "$p" ] && kill "$p" 2>/dev/null
		rm -rf "$CTL_DIR"
	fi
	rm -f "$ERR"
}
# Ending the tab (Stop, Redeploy, archive) sends HUP. The sandbox stays:
# Stop removes it, Redeploy reuses it.
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

on_gone() {
	say "the sandbox is gone"
	# Its secrets outlive it in sbx's store; Stop does not run for Ended.
	drop_secrets
	# Forget the id (an empty id= clears it, so the next Start does not carry
	# it) and, unless secrets are still on record, the mode: a later Start
	# that fails before making anything then leaves stop nothing to do.
	report "id="
	[ -f "$STATE/sbx-secrets" ] || rm -f "$STATE/sbx-mode"
	report "gone=1"
	exit 0
}
on_stopped() {
	fail "sandbox was stopped outside openOrchestra; Stop removes it"
}
LAST_EXPIRES=x
report_expires() {
	[ "$1" = "$LAST_EXPIRES" ] && return 0
	LAST_EXPIRES=$1
	report "expires=$1"
}
# While connected the TTL keeps sliding, so the 24-hour ceiling is the end.
report_ceiling() {
	local m
	m=$(printf '%s' "$TTL_JSON" | json_field max_remaining_seconds)
	case "$m" in
	'' | *[!0-9]*) report_expires "" ;;
	*)
		m=$(($(now) + m))
		# It moves by a second between polls; only report a real change.
		case "$LAST_EXPIRES" in
		'' | x) report_expires "$m" ;;
		*) [ $((m - LAST_EXPIRES)) -gt 60 ] || [ $((LAST_EXPIRES - m)) -gt 60 ] && report_expires "$m" ;;
		esac
		;;
	esac
}
report_deadline() {
	report_expires "$(to_epoch "$(printf '%s' "$TTL_JSON" | json_field expires_at)")"
}

# ---- Running things inside the sandbox --------------------------------------
# Runs the bash script on stdin inside the sandbox.
remote() {
	if [ "$MODE" = cloud ]; then
		ssh -F "$CTL_DIR/config" "$HOST_ALIAS" 'bash -s'
	else
		"${SBX[@]}" exec -i "$ID" bash -s
	fi
}
# Ends any copy of the project a previous start left running, then starts
# RUN_CMD detached (so a dropped connection does not end it), logging to
# ~/.oo-env/run.log and its status to ~/.oo-env/run.status.
launch_script() {
	local i
	printf 'RUN_DIR=%q\n' "$1"
	printf 'RUN_CMD=%q\n' "$RUN_CMD"
	for ((i = 0; i < SEC_N; i++)); do
		printf 'export %s=%q\n' "${SEC_VAR[i]}" "${SEC_PH[i]}"
	done
	cat <<'EOF'
S="$HOME/.oo-env"
mkdir -p "$S"
pid=$(cat "$S/run.pid" 2>/dev/null)
if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
  echo "sbx: ending the copy of the project a previous start left running"
  kill -TERM -- "-$pid" 2>/dev/null || kill -TERM "$pid" 2>/dev/null
  i=0
  while kill -0 "$pid" 2>/dev/null && [ "$i" -lt 60 ]; do sleep 0.25; i=$((i + 1)); done
  kill -KILL -- "-$pid" 2>/dev/null || kill -KILL "$pid" 2>/dev/null
fi
rm -f "$S/run.status" "$S/run.pid"
case "$RUN_DIR" in /*) ;; *) RUN_DIR="$HOME/$RUN_DIR" ;; esac
cd "$RUN_DIR" || exit 1
export RUN_CMD S
wrap='bash -c "$RUN_CMD"; echo $? > "$S/run.status"'
if command -v setsid >/dev/null 2>&1; then
  setsid bash -c "$wrap" >"$S/run.log" 2>&1 </dev/null &
else
  bash -c "$wrap" >"$S/run.log" 2>&1 </dev/null &
fi
echo $! >"$S/run.pid"
EOF
}
# Prints the project's output from line $1 on, until it exits.
follow_script() {
	printf 'FROM=%q\n' "$1"
	cat <<'EOF'
S="$HOME/.oo-env"
pid=$(cat "$S/run.pid" 2>/dev/null)
tail -n "$FROM" -f "$S/run.log" &
t=$!
while kill -0 "$pid" 2>/dev/null && kill -0 "$t" 2>/dev/null; do sleep 1; done
sleep 1
kill "$t" 2>/dev/null
EOF
}
# "running", "exited N", or nothing when the sandbox cannot be reached.
# shellcheck disable=SC2016 # expanded inside the sandbox
STATUS_SCRIPT='S="$HOME/.oo-env"
if [ -f "$S/run.status" ]; then echo "exited $(cat "$S/run.status")"
elif kill -0 "$(cat "$S/run.pid" 2>/dev/null)" 2>/dev/null; then echo running
else echo "exited unknown"; fi'

start_follow() {
	if [ "$MODE" = cloud ]; then
		follow_script "$1" | { exec ssh -F "$CTL_DIR/config" "$HOST_ALIAS" 'bash -s'; } &
	else
		follow_script "$1" | { exec "${SBX[@]}" exec -i "$ID" bash -s; } &
	fi
	FOLLOW_PID=$!
	disown "$FOLLOW_PID"
}
# Checks the project once its output stopped coming: exits when it ended.
check_project() {
	local st
	st=$(printf '%s\n' "$STATUS_SCRIPT" | remote 2>/dev/null)
	case "$st" in
	running) start_follow 0 ;;
	"exited "*)
		fail "the project exited (status ${st#exited })"
		;;
	*) FOLLOW_PID='' ;;
	esac
}

# ---- Local: the VM mounts the worktree, so there is no SSH and no sync -----
if [ "$MODE" = local ]; then
	say "running: $RUN_CMD"
	launch_script "$WT" | remote || fail "could not start the project in the sandbox"
	start_follow +1
	NEXT=$(($(now) + POLL))
	while :; do
		pause "$TICK"
		if [ -n "$FOLLOW_PID" ] && ! kill -0 "$FOLLOW_PID" 2>/dev/null; then
			FOLLOW_PID=''
			NEXT=0
		fi
		if [ "$(now)" -ge "$NEXT" ]; then
			local_read
			case $TTL_STATE in
			gone) on_gone ;;
			stopped) on_stopped ;;
			unknown) say "could not check the sandbox: $(first_line "$ERR" "no answer")" ;;
			running) [ -n "$FOLLOW_PID" ] || check_project ;;
			esac
			NEXT=$(($(now) + POLL))
		fi
	done
fi

# ---- Cloud: one SSH connection carries the link, the sync and every command --
# A short path: macOS limits socket paths to 104 bytes. The last run's
# folder, if it was killed, goes first.
old=$(cat "$STATE/sbx-ctl" 2>/dev/null)
case "$old" in /tmp/oo-sbx.*) rm -rf "$old" ;; esac
CTL_DIR=$(mktemp -d /tmp/oo-sbx.XXXXXX) || fail "mktemp failed"
printf '%s\n' "$CTL_DIR" >"$STATE/sbx-ctl"
STAMP=$CTL_DIR/synced
MANIFEST=$STATE/sbx-sent
SSH_HOME=$HOME/.ssh/sandboxes
# The same block `sbx --cloud setup ssh` writes, in a file of this script's
# own. Absolute paths: ssh reads ~ from the account, sbx from $HOME.
cat >"$CTL_DIR/config" <<EOF
Host $HOST_ALIAS
    HostName sbx_gateway
    User $ID
    HostKeyAlias sbx_gateway
    IdentityAgent "$SSH_HOME/%r/agent.sock"
    IdentityFile "$SSH_HOME/%r/%r"
    CertificateFile "$SSH_HOME/%r/%r-cert.pub"
    GlobalKnownHostsFile "$SSH_HOME/known_hosts"
    UserKnownHostsFile "$STATE/known_hosts"
    StrictHostKeyChecking accept-new
    ProxyCommand "$SBX_BIN" --cloud ssh-connect '%r' %h %p
    IdentitiesOnly no
    ControlMaster no
    ControlPath $CTL_DIR/c
    ServerAliveInterval 15
    ServerAliveCountMax 4
    LogLevel ERROR
EOF
SSH=(ssh -F "$CTL_DIR/config")

master_up() { [ -n "$MASTER" ] && kill -0 "$MASTER" 2>/dev/null && "${SSH[@]}" -O check "$HOST_ALIAS" >/dev/null 2>&1; }
start_master() {
	local deadline
	rm -f "$CTL_DIR/c"
	"${SSH[@]}" -M -N -o ControlPersist=no -o ExitOnForwardFailure=yes \
		-L "$PORT:localhost:$APP_PORT" "$HOST_ALIAS" </dev/null &
	MASTER=$!
	disown "$MASTER"
	printf '%s\n' "$MASTER" >"$CTL_DIR/master.pid"
	deadline=$(($(now) + CONNECT_WAIT))
	while [ "$(now)" -lt "$deadline" ]; do
		if ! kill -0 "$MASTER" 2>/dev/null; then
			MASTER=''
			return 1
		fi
		"${SSH[@]}" -O check "$HOST_ALIAS" >/dev/null 2>&1 && return 0
		pause 1
	done
	kill "$MASTER" 2>/dev/null
	MASTER=''
	return 1
}
# Connects, retrying with backoff. $1 is "first" on the first connection,
# when a stopped sandbox is fine (connecting wakes it), or "again" after the
# connection dropped.
connect() {
	local attempt=0 delay=2
	while :; do
		attempt=$((attempt + 1))
		if [ "$1" = again ] || [ $attempt -gt 1 ]; then
			report "note=reconnecting to the sandbox (attempt $attempt)"
		fi
		if [ $attempt -gt 1 ] || [ "$1" = again ]; then
			ttl_read
			case $TTL_STATE in
			gone) on_gone ;;
			stopped) [ "$1" = first ] || on_stopped ;;
			running) report_deadline ;;
			*) report_expires "" ;;
			esac
		fi
		say "connecting to $ID"
		start_master && break
		say "could not connect; trying again in ${delay}s"
		pause "$delay"
		delay=$((delay * 2))
		[ $delay -gt "$BACKOFF_MAX" ] && delay=$BACKOFF_MAX
	done
	[ $attempt -gt 1 ] || [ "$1" = again ] && report "note="
	ttl_read
	[ "$TTL_STATE" = running ] && report_ceiling
}

# What is sent: every file git does not ignore, and SYNC_ALSO; never .git
# or .harness. rsync sends exactly that list of files ($MANIFEST.next, made
# here), so a git-ignored path is never read as a pattern. The list is kept
# ($MANIFEST), and a deletion is mirrored only for a file on it, so what the
# sandbox makes itself (node_modules, build output) is never deleted, even
# when it does not exist on this Mac.
# Returns 1, with the reason in sync.err and the lists untouched, when git
# cannot list the files: an empty list would delete everything sent before.
PRUNE=()
ALSO=()
for also in $SYNC_ALSO; do ALSO+=("$(plain_path "$also")"); done
# $1 as a find -path pattern that matches only itself.
find_literal() { printf '%s' "$1" | sed 's/[][*?\\]/\\&/g'; }
WT_FIND=$(find_literal "$WT")
make_lists() {
	local p q also prune listed=$CTL_DIR/listed ignored=$CTL_DIR/ignored
	if ! read_git -C "$WT" ls-files -z -co --exclude-standard >"$listed" 2>"$CTL_DIR/sync.err" ||
		! read_git -C "$WT" ls-files -z -o -i --exclude-standard --directory >"$ignored" 2>"$CTL_DIR/sync.err"; then
		printf 'git could not list the files: %s\n' "$(first_line "$CTL_DIR/sync.err" "no message")" >"$CTL_DIR/sync.err"
		return 1
	fi
	# Start checked this too, but a branch switch can stop git ignoring .env,
	# and a SYNC_ALSO file can gain the name: nothing is sent then.
	for ((p = 0; p < SEC_N; p++)); do
		if q=$(synced_definer "${SEC_VAR[p]}"); then
			printf '%s is in SBX_SECRETS and in synced %s; nothing is sent until one is removed\n' "${SEC_VAR[p]}" "$q" >"$CTL_DIR/sync.err"
			return 1
		fi
	done
	{
		cat "$listed"
		for also in ${ALSO[@]+"${ALSO[@]}"}; do printf '%s\0' "$also"; done
	} | while IFS= read -r -d '' p; do
		p=${p%/}
		case "$p" in .git | .git/* | .harness | .harness/*) continue ;; esac
		if [ -d "$WT/$p" ] && [ ! -L "$WT/$p" ]; then
			# A folder git lists whole (a submodule, a repo inside this
			# one) or a SYNC_ALSO folder: rsync is given its files.
			(cd "$WT" && find "$p" \( -type f -o -type l \) -print0)
		elif [ -e "$WT/$p" ] || [ -L "$WT/$p" ]; then
			# Tracked files deleted from the worktree are still listed.
			printf '%s\0' "$p"
		fi
	done | while IFS= read -r -d '' p; do
		# The lists are one path a line: a name with a line break in it
		# would read as other paths (visible<newline>.env as .env), so it
		# is not sent.
		case "$p" in
		*$'\n'*) printf 'sbx: not sending %q: its name has a line break\n' "$p" >&2 ;;
		*) printf '%s\n' "$p" ;;
		esac
	done | LC_ALL=C sort -u >"$MANIFEST.next" || return 1
	# rsync reads a line starting with # or ; as a comment: ./ keeps it a path.
	sed 's|^|./|' "$MANIFEST.next" >"$CTL_DIR/files" || return 1
	# Ignored files and folders are left out of the change check, so a log
	# written every second starts no sync; not one that is or holds a
	# SYNC_ALSO path.
	PRUNE=()
	while IFS= read -r -d '' p; do
		q=${p#./}
		q=${q%/}
		prune=1
		for also in ${ALSO[@]+"${ALSO[@]}"}; do
			case "$also" in "$q" | "$q"/*) prune=0 ;; esac
		done
		[ $prune = 0 ] || PRUNE+=(-o -path "$WT_FIND/$(find_literal "$q")")
	done <"$ignored"
}
# Whether a file changed since the last sync started. Directory times catch
# deletions.
changed() {
	[ -e "$STAMP" ] || return 0
	[ -n "$(find "$WT" \( -path "$WT_FIND/.git" -o -path "$WT_FIND/.harness" ${PRUNE[@]+"${PRUNE[@]}"} \) -prune \
		-o -newer "$STAMP" -print 2>/dev/null | head -n 1)" ]
}
# Sends the files on the list, then deletes in the sandbox the files that
# left it since the last sync; make_lists first. --force lets a file replace
# a folder of the same name (it removes a folder only then). A file deleted
# after the list was made fails this sync; the next one lists afresh.
rsync_now() {
	: >"$CTL_DIR/undeleted"
	rsync -a --force --files-from="$CTL_DIR/files" -e "ssh -F $CTL_DIR/config" \
		"$WT/" "$HOST_ALIAS:$REMOTE_DIR/" || return 1
	if [ -f "$MANIFEST" ]; then
		LC_ALL=C comm -23 "$MANIFEST" "$MANIFEST.next" >"$CTL_DIR/deleted"
		if [ -s "$CTL_DIR/deleted" ]; then
			{
				printf 'cd %q || exit 1\n' "$REMOTE_DIR"
				# shellcheck disable=SC2016 # expanded inside the sandbox
				# A file rm could not delete is printed, and stays on the
				# list to try again: rm -f says nothing for one already
				# gone, and a folder that took its place (or its parent's)
				# is no file to retry. Any other failure (no write or
				# search permission, say) proves nothing about it.
				printf '%s\n' 'while IFS= read -r f; do' \
					'  if ! e=$(LC_ALL=C rm -f -- "$f" 2>&1); then' \
					'    case "$e" in *[Ii]"s a directory"* | *[Nn]"ot a directory"*) ;; *) printf "%s\n" "$f"; continue ;; esac' \
					'  fi' \
					'  d=${f%/*}' \
					'  while [ "$d" != "$f" ] && rmdir -- "$d" 2>/dev/null; do f=$d; d=${d%/*}; done' \
					"done <<'OO_SBX_LIST'"
				cat "$CTL_DIR/deleted"
				echo 'OO_SBX_LIST'
			} | ssh -F "$CTL_DIR/config" "$HOST_ALIAS" 'bash -s' >"$CTL_DIR/undeleted" || return 1
			if [ -s "$CTL_DIR/undeleted" ]; then
				say "could not delete $(sed -n 1p "$CTL_DIR/undeleted") in the sandbox ($(wc -l <"$CTL_DIR/undeleted" | tr -d ' ') in all); trying again in ${POLL}s" >&2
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
# more than STALE_AFTER seconds, and stale=0 once a sync that started after
# the latest change succeeds.
sync_loop() {
	local pending=0 since=0 stale=0 started rpid='' retry_at=''
	trap - EXIT
	trap '[ -n "$rpid" ] && end_sync "$rpid"; exit 0' HUP INT TERM
	# Deletions the sandbox refused are tried again POLL seconds on, with no
	# edit needed to start that sync.
	[ -s "$CTL_DIR/undeleted" ] && retry_at=$(($(now) + POLL))
	while kill -0 "$SCRIPT_PID" 2>/dev/null; do
		if [ $pending = 0 ] && [ -n "$retry_at" ] && [ "$(now)" -ge "$retry_at" ]; then
			pending=1
			since=$(now)
			retry_at=''
		fi
		if [ $pending = 0 ] && changed; then
			pending=1
			since=$(now)
		fi
		if [ $pending = 1 ] && "${SSH[@]}" -O check "$HOST_ALIAS" >/dev/null 2>&1; then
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
				[ -s "$CTL_DIR/sync.err" ] && cat "$CTL_DIR/sync.err" >&2
				mv -f "$STAMP.next" "$STAMP"
				retry_at=''
				[ -s "$CTL_DIR/undeleted" ] && retry_at=$(($(now) + POLL))
				if changed; then
					since=$started
				else
					pending=0
					if [ $stale = 1 ]; then
						report "stale=0"
						stale=0
					fi
				fi
			else
				say "sync failed: $(first_line "$CTL_DIR/sync.err" "rsync failed")" >&2
			fi
		fi
		if [ $pending = 1 ] && [ $stale = 0 ] && [ $(($(now) - since)) -gt "$STALE_AFTER" ]; then
			report "stale=1"
			stale=1
		fi
		sleep "$TICK"
	done
}

# kill -9 of this script runs no trap: this closes the connection then, so
# the sandbox's TTL stops sliding and it deletes itself SBX_TTL later.
(
	trap '' HUP INT
	trap - EXIT
	while kill -0 "$SCRIPT_PID" 2>/dev/null; do sleep "$TICK"; done
	ssh -F "$CTL_DIR/config" -O exit "$HOST_ALIAS" >/dev/null 2>&1
	p=$(cat "$CTL_DIR/master.pid" 2>/dev/null)
	[ -n "$p" ] && kill "$p" 2>/dev/null
	rm -rf "$CTL_DIR"
) &
WATCHDOG=$!
disown "$WATCHDOG"

connect first

say "preparing the sandbox"
remote <<'EOF' || fail "could not install rsync in the sandbox"
if ! command -v rsync >/dev/null 2>&1; then
  echo "sbx: installing rsync in the sandbox"
  export DEBIAN_FRONTEND=noninteractive
  sudo -E apt-get install -y -qq rsync </dev/null >/dev/null 2>&1 ||
    { sudo -E apt-get update -qq </dev/null >/dev/null 2>&1 &&
      sudo -E apt-get install -y -qq rsync </dev/null >/dev/null; }
fi
command -v rsync >/dev/null 2>&1
EOF

say "sending the worktree"
synced=0
for _ in 1 2 3; do
	touch "$STAMP.next"
	if make_lists && rsync_now 2>"$CTL_DIR/sync.err"; then
		[ -s "$CTL_DIR/sync.err" ] && cat "$CTL_DIR/sync.err" >&2
		mv -f "$STAMP.next" "$STAMP"
		synced=1
		break
	fi
	say "sync failed: $(first_line "$CTL_DIR/sync.err" "rsync failed")" >&2
	master_up || connect again
done
[ $synced = 1 ] || fail "could not send the worktree: $(first_line "$CTL_DIR/sync.err" "rsync failed")"

say "running: $RUN_CMD"
launch_script "$REMOTE_DIR" | remote || fail "could not start the project in the sandbox"
start_follow +1
sync_loop &
SYNC_PID=$!
disown "$SYNC_PID"

NEXT=$(($(now) + POLL))
while :; do
	pause "$TICK"
	if ! master_up; then
		say "the connection to the sandbox dropped"
		kill "$FOLLOW_PID" 2>/dev/null
		FOLLOW_PID=''
		connect again
		start_follow 0
		NEXT=$(($(now) + POLL))
		continue
	fi
	if [ -n "$FOLLOW_PID" ] && ! kill -0 "$FOLLOW_PID" 2>/dev/null; then
		FOLLOW_PID=''
		check_project
	elif [ -z "$FOLLOW_PID" ]; then
		check_project
	fi
	if [ "$(now)" -ge "$NEXT" ]; then
		ttl_read
		case $TTL_STATE in
		gone) on_gone ;;
		stopped) on_stopped ;;
		running) report_ceiling ;;
		*) say "could not check the sandbox: $(first_line "$ERR" "no answer")" ;;
		esac
		NEXT=$(($(now) + POLL))
	fi
done
