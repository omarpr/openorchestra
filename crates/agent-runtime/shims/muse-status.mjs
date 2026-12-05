#!/usr/bin/env node
// Muse Code hook shim -> the shared .harness/status.json.
//
// Muse's hook payloads take Claude Code's shape (`hook_event_name`, snake_case
// fields), so the shared classifier reads them. What differs:
//
//   - Muse clears the environment its hooks run in, so the tab, worktree and
//     tmux session come in as arguments (`--tab-hex`, `--worktree-hex`,
//     `--session-hex`) rather than the HARNESS_* variables. Each value is
//     the hex of its UTF-8 bytes: Muse runs the hook through a shell, and a
//     folder name may hold anything a shell would expand (`$(…)`, `%VAR%`),
//     where hex holds nothing any shell reads. The adapter adds these hooks
//     to the launches openOrchestra makes only, so a hook without a tab is
//     not ours to report.
//   - `PermissionRequest` is Muse's "blocked on you" event, and `PostToolUse`
//     ends a tool call (the pill keeps running, the tool clears).
//   - Tool names are Muse's own (`read_file`, `bash`, …). They are reported
//     under Claude Code's names, which the conductor describes.
//
// Seen from a real Muse 1.4.25 run: UserPromptSubmit and Stop. The tool and
// PermissionRequest fields (`tool_name`, `tool_input` and the per-tool
// argument names) follow Muse's docs and Claude's shape, not a captured
// payload; a name that doesn't match only leaves the pill without a tool.
//
// Never fail loudly. A hook that errors makes the agent look broken, and
// status is bookkeeping. Every path exits 0.

import fs from "node:fs";
import { pathToFileURL } from "node:url";
import { classify as classifyClaude } from "./claude-code-status.mjs";
import { recordTab, writeStatusFiles } from "./remote-tab.mjs";

function readStdin() {
	try {
		return fs.readFileSync(0, "utf8");
	} catch {
		return "";
	}
}

function pick(obj, ...names) {
	for (const n of names) {
		const v = n.split(".").reduce((o, k) => (o == null ? undefined : o[k]), obj);
		if (v !== undefined && v !== null && v !== "") return v;
	}
	return undefined;
}

const eventOf = (payload) =>
	String(pick(payload, "hook_event_name", "hookEventName", "event") ?? "").toLowerCase();

/**
 * `--name-hex value` pairs from the hook's command line, decoded. A value
 * that isn't lowercase hex is dropped, not guessed at.
 *
 * Exported for the test harness.
 */
export function parseArgs(argv) {
	const out = {};
	for (let i = 0; i < argv.length; i++) {
		const m = /^--(tab|worktree|session)-hex$/.exec(argv[i]);
		if (!m || i + 1 >= argv.length) continue;
		const v = argv[++i];
		if (/^(?:[0-9a-f]{2})*$/.test(v)) out[m[1]] = Buffer.from(v, "hex").toString("utf8");
	}
	return out;
}

/**
 * Map a Muse hook payload to running | waiting | idle.
 *
 * Exported for the test harness.
 */
export function classify(payload) {
	const event = eventOf(payload);
	if (event === "permissionrequest") return "waiting";
	if (event === "pretooluse" || event === "posttooluse" || event === "userpromptsubmit") {
		return "running";
	}
	return classifyClaude(payload);
}

// Muse's tool -> Claude Code's tool, and where its input keeps the file,
// command or pattern.
const TOOLS = {
	read_file: ["Read", "file_path"],
	write_file: ["Write", "file_path"],
	edit_file: ["Edit", "file_path"],
	bash: ["Bash", "command"],
	shell: ["Bash", "command"],
	search: ["Grep", "pattern"],
	web_search: ["WebSearch", null],
	web_fetch: ["WebFetch", null],
	subagent_spawn: ["Task", null],
	request_user_input: ["AskUserQuestion", null],
	write_todos: ["TodoWrite", null],
};
const FIELD_SPELLINGS = {
	file_path: ["file_path", "path", "filePath", "file"],
	command: ["command", "cmd"],
	pattern: ["pattern", "query", "regex"],
};
const MAX = { file_path: 400, command: 160, pattern: 80 };

/**
 * The tool a PreToolUse hook is about to run, as Claude Code would name it,
 * with only a few short input fields. Any other event has no tool -> null.
 *
 * Exported for the test harness.
 */
export function toolFrom(payload) {
	if (eventOf(payload) !== "pretooluse") return null;
	const raw = pick(payload, "tool_name", "toolName", "tool.name");
	if (typeof raw !== "string") return null;
	// Own keys only: `constructor` and friends are on every plain object.
	const [name, field] = Object.hasOwn(TOOLS, raw) ? TOOLS[raw] : [raw, null];
	const args = pick(payload, "tool_input", "toolInput", "tool.input", "arguments") ?? {};
	const input = {};
	if (field && typeof args === "object") {
		for (const key of FIELD_SPELLINGS[field]) {
			if (typeof args[key] === "string") {
				input[field] = args[key].slice(0, MAX[field]);
				break;
			}
		}
	}
	const id = pick(payload, "tool_use_id", "toolUseId", "tool_call_id", "tool.id");
	return { name, id: typeof id === "string" ? id : null, input };
}

export function writeStatus(cwd, state, tool, sessionId) {
	try {
		const payload = writeStatusFiles(cwd, {
			state,
			agent: "muse",
			timestamp: new Date().toISOString(),
			// Muse's session log is not a Claude Code transcript.
			sessionFile: null,
			tool: tool ?? null,
		});
		recordTab(payload, sessionId);
	} catch {
		// Never let status bookkeeping break the agent.
	}
}

// Only run when invoked as the hook, so the test harness can import the pure
// functions above without side effects.
if (process.argv[1] && fs.existsSync(process.argv[1]) &&
	import.meta.url === pathToFileURL(fs.realpathSync(process.argv[1])).href) {
	try {
		const args = parseArgs(process.argv.slice(2));
		if (!args.tab || !args.worktree) process.exit(0);
		// What remote-tab.mjs reads, put back from the arguments.
		process.env.HARNESS_AGENT_TAB_ID = args.tab;
		process.env.HARNESS_AGENT_WORKTREE = args.worktree;
		if (args.session) process.env.HARNESS_REMOTE_SESSION = args.session;
		let payload = {};
		try {
			payload = JSON.parse(readStdin() || "{}");
		} catch {
			/* unparseable payload — still record that something happened */
		}
		// `null`, a list or a bare value says nothing more than no payload.
		if (!payload || typeof payload !== "object" || Array.isArray(payload)) payload = {};
		const cwd = typeof payload.cwd === "string" && payload.cwd ? payload.cwd : process.cwd();
		writeStatus(cwd, classify(payload), toolFrom(payload), payload.session_id);
	} catch {
		// Never fail loudly (see the top of this file).
	}
	process.exit(0);
}
