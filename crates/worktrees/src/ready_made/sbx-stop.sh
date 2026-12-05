#!/usr/bin/env bash
# Sends only delete requests for this environment's sandbox and its secrets
# to Docker Sandboxes. Sends no code.
#
# openOrchestra's ready-made stop script for Docker Sandboxes (sbx, tested
# with v0.55.0), the pair of the ready-made start script. It has no settings:
# it reads what start recorded in $HARNESS_ENV_DIR (cloud or local, and the
# secrets it stored) and the sandbox id, the last id= line of
# $HARNESS_ENV_FILE.
#
# It reports gone=1 only once sbx says the sandbox is not found. Otherwise it
# exits 1 within its time budget, the environment stays Left running with its
# id, and another Stop can try again.
set -o pipefail

# For tests: the time budget and how often things are retried, in seconds.
BUDGET=${OO_SBX_STOP_BUDGET:-100}
RETRY=${OO_SBX_STOP_RETRY:-5}
CHECK=${OO_SBX_STOP_POLL:-3}

ENV_FILE=$HARNESS_ENV_FILE
STATE=$HARNESS_ENV_DIR
NAME=$HARNESS_ENV_NAME
DEADLINE=$(($(date +%s) + BUDGET))

report() { printf '%s\n' "$1" >>"$ENV_FILE"; }
# The sandbox is gone: forget its id (an empty id= clears it, so the next
# Start does not carry it) and, unless secrets are still on record, the
# mode. A later Start that fails before making anything then leaves stop
# nothing to do. Then report gone=1.
gone() {
	report "id="
	[ -f "$STATE/sbx-secrets" ] || rm -f "$STATE/sbx-mode"
	report "gone=1"
}
say() { printf 'sbx: %s\n' "$1"; }
left() { echo $((DEADLINE - $(date +%s))); }
first_line() {
	local line
	line=$(sed -n '/[^[:space:]]/{p;q;}' "$1" 2>/dev/null)
	printf '%s' "${line:-$2}"
}

ID=$(sed -n 's/^id=//p' "$ENV_FILE" 2>/dev/null | tail -n 1 | tr -d '[:space:]')
# Start records the mode before it stores or creates anything. With neither
# that nor an id, start ended before it made anything (sbx missing or signed
# out, say): there is nothing to remove, and sbx is not needed to say so.
if [ -z "$ID" ] && [ ! -f "$STATE/sbx-mode" ]; then
	say "start made no sandbox; nothing to remove"
	gone
	exit 0
fi

command -v sbx >/dev/null 2>&1 || {
	say "sbx not found on PATH" >&2
	exit 1
}
OUT=$(mktemp "${TMPDIR:-/tmp}/oo-sbx-out.XXXXXX") || exit 1
ERR=$(mktemp "${TMPDIR:-/tmp}/oo-sbx-err.XXXXXX") || exit 1
trap 'rm -f "$OUT" "$ERR"' EXIT

MODE=$(cat "$STATE/sbx-mode" 2>/dev/null)
if [ "$MODE" = local ]; then
	SBX=(sbx --no-input)
else
	MODE=cloud
	SBX=(sbx --no-input --cloud)
fi

# Runs "$@" with its output in $OUT and $ERR, ended 5 s past the deadline
# (TERM, then KILL 2 s later; the app allows 20 s more): the loops below
# start nothing after it. A command ended so proves nothing: what it printed
# is replaced, so no "not found" it printed first counts as an answer.
bounded() {
	local p i
	"$@" >"$OUT" 2>"$ERR" &
	p=$!
	while kill -0 "$p" 2>/dev/null; do
		if [ "$(left)" -le -5 ]; then
			kill "$p" 2>/dev/null
			i=0
			while kill -0 "$p" 2>/dev/null && [ $i -lt 10 ]; do
				sleep 0.2
				i=$((i + 1))
			done
			kill -KILL "$p" 2>/dev/null
			wait "$p" 2>/dev/null
			echo "timed out" >"$ERR"
			return 124
		fi
		sleep 0.2
	done
	wait "$p"
}
# 0 when sbx says the sandbox is not found, 1 when it is there, 2 when its
# state could not be read.
probe() {
	if [ "$MODE" = cloud ]; then
		bounded "${SBX[@]}" ttl --json "$ID" && return 1
	else
		bounded "${SBX[@]}" inspect "$ID" --json && return 1
	fi
	grep -qF "sandbox '$ID' not found" "$ERR" && return 0
	return 2
}
# jq reads sbx's JSON; without it a sed fallback reads the few fields used.
# OO_SBX_NO_JQ=1 is for tests.
HAVE_JQ=0
command -v jq >/dev/null 2>&1 && HAVE_JQ=1
[ "${OO_SBX_NO_JQ:-0}" = 1 ] && HAVE_JQ=0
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
	until { [ -L "$lock" ] || [ ! -e "$lock" ]; } && ln -sn "oo-$$" "$lock" 2>/dev/null; do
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
	[ "$(lock_holder)" = "$$" ] && rm -f "$STATE/sbx-secrets.lock"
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
# Removes the secrets start stored, always scoped to this sandbox, once the
# sandbox is gone. Each is tried 3 times. One that still cannot be removed is
# printed and stays on record for the next Start or Stop, but does not hold
# back gone=1: it is scoped to a sandbox that no longer exists.
remove_secrets() {
	local rec="$STATE/sbx-secrets" sname host ph try patience
	[ -f "$rec" ] || return 0
	patience=$(left)
	[ "$patience" -ge 2 ] || patience=2
	if ! lock_secrets "$patience"; then
		say "the secrets are being removed elsewhere (Start); leaving them to it" >&2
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
		local scope=("$sname")
		[ "$MODE" = cloud ] || scope=(--placeholder "$ph")
		# Out of time: the rest are not started, and stay on record.
		if [ "$(left)" -le 0 ]; then
			say "no time left to remove secret $sname ($host). The next Start or Stop of this environment tries again; to remove it yourself: $(rm_hint "$sname" "$ph")" >&2
			printf '%s %s %s\n' "$sname" "$host" "$ph" >>"$rec.left"
			continue
		fi
		for try in 1 2 3; do
			if bounded "${SBX[@]}" secret rm --sandbox "$NAME" "${scope[@]}" -f ||
				grep -qi "not found" "$ERR"; then
				say "removed secret $sname ($host)"
				break
			fi
			if [ $try = 3 ] || [ "$(left)" -le "$try" ]; then
				say "could not remove secret $sname ($host): $(first_line "$ERR" "no message"). The next Start or Stop of this environment tries again; to remove it yourself: $(rm_hint "$sname" "$ph")" >&2
				printf '%s %s %s\n' "$sname" "$host" "$ph" >>"$rec.left"
				break
			fi
			sleep "$try"
		done
	done <"$rec"
	if [ -s "$rec.left" ]; then
		mv -f "$rec.left" "$rec"
	else
		rm -f "$rec" "$rec.left"
	fi
	unlock_secrets
}

if [ -z "$ID" ]; then
	# Start may have been killed between create and reporting the id.
	if ! bounded "${SBX[@]}" ls --json; then
		say "could not list sandboxes: $(first_line "$ERR" "sbx ls failed")" >&2
		exit 1
	fi
	if ! valid_list <"$OUT"; then
		say "could not read the list of sandboxes: $(head -c 200 "$OUT")" >&2
		exit 1
	fi
	ID=$(id_by_name "$NAME" <"$OUT")
	if [ -z "$ID" ] && [ $HAVE_JQ = 0 ] && ! empty_list <"$OUT"; then
		say "without jq, the list of sandboxes cannot prove $NAME is gone; install jq, then Stop again" >&2
		exit 1
	fi
	if [ -z "$ID" ]; then
		say "no sandbox named $NAME; nothing to remove"
		remove_secrets
		gone
		exit 0
	fi
fi

say "removing sandbox $ID"
while :; do
	bounded "${SBX[@]}" rm --force "$ID" && break
	grep -qF "sandbox '$ID' not found" "$ERR" && break
	why=$(first_line "$ERR" "sbx rm failed")
	probe && break
	if [ "$(left)" -le "$RETRY" ]; then
		say "could not remove $ID: $why" >&2
		break
	fi
	say "rm failed ($why); trying again in ${RETRY}s" >&2
	sleep "$RETRY"
done

# An exit 0 from rm does not prove the sandbox is gone.
while :; do
	probe
	case $? in
	0)
		say "sandbox $ID is gone"
		remove_secrets
		gone
		exit 0
		;;
	1) why="sandbox $ID is still there" ;;
	*) why="could not check sandbox $ID: $(first_line "$ERR" "no answer from sbx")" ;;
	esac
	if [ "$(left)" -le "$CHECK" ]; then
		say "$why; giving up after ${BUDGET}s. Stop again to retry." >&2
		exit 1
	fi
	sleep "$CHECK"
done
