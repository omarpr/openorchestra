#!/usr/bin/env node
// Antigravity CLI (`agy`) hook shim -> the shared .harness/status.json.
//
// `agy` runs the `openorchestra` hook of the workspace's .agents/hooks.json
// with a camelCase JSON payload on stdin (`hookEventName`, `cwd`,
// `conversationId`, `toolCall`, …). Mapping:
//
//   PreInvocation, PostInvocation, PostToolUse -> running
//   PreToolUse                                 -> running, with the tool
//   Stop                                       -> idle, once the agent is
//                                                 fully idle (not when a hook
//                                                 or continuation keeps it going)
//
// `agy` has no "blocked on you" event, so this shim never says waiting.
// Hooks run in .agents/, not the worktree: the folder comes from the
// payload's `cwd`. A sub-agent's conversation (its `conversationId` is not
// the root's) does not speak for the tab.
//
// Never fail loudly. A hook that errors makes the agent look broken, and
// status is bookkeeping. Every path exits 0.

import fs from "node:fs";
import { pathToFileURL } from "node:url";
import { recordTab, writeStatusFiles } from "./remote-tab.mjs";

function readStdin() {
	try {
		return fs.readFileSync(0, "utf8");
	} catch {
		return "";
	}
}

const eventOf = (payload) => String(payload?.hookEventName ?? payload?.hook_event_name ?? "").toLowerCase();

/**
 * Whether the payload is about the tab's own conversation, not a sub-agent's.
 *
 * Exported for the test harness.
 */
export function isRoot(payload) {
	const { conversationId, rootConversationId } = payload ?? {};
	return !conversationId || !rootConversationId || conversationId === rootConversationId;
}

/**
 * Map an `agy` hook payload to running | idle, or null for one that says
 * nothing about the tab (a Stop that does not end the turn).
 *
 * Exported for the test harness.
 */
export function classify(payload) {
	if (eventOf(payload) === "stop") {
		return payload.fullyIdle === false || payload.continuationActive === true ? null : "idle";
	}
	return "running";
}

// agy's tool -> Claude Code's tool, and the argument holding the file,
// command or pattern.
const TOOLS = {
	read_file: ["Read", "file_path"],
	view_file: ["Read", "file_path"],
	write_file: ["Write", "file_path"],
	write_to_file: ["Write", "file_path"],
	edit_file: ["Edit", "file_path"],
	replace_file_content: ["Edit", "file_path"],
	multi_replace_file_content: ["Edit", "file_path"],
	run_command: ["Bash", "command"],
	grep_search: ["Grep", "pattern"],
	find_by_name: ["Glob", null],
	list_dir: ["LS", null],
	search_web: ["WebSearch", null],
	read_url_content: ["WebFetch", null],
	invoke_subagent: ["Task", null],
};
const FIELD_SPELLINGS = {
	file_path: ["Path", "AbsolutePath", "TargetFile", "FilePath", "path", "file_path"],
	command: ["CommandLine", "Command", "command"],
	pattern: ["Query", "Pattern", "pattern", "query"],
};
const MAX = { file_path: 400, command: 160, pattern: 80 };

function argsOf(toolCall) {
	const args = toolCall?.args;
	if (typeof args === "string") {
		try {
			// `"null"` parses too, to something with no fields to read.
			const v = JSON.parse(args);
			return v && typeof v === "object" ? v : {};
		} catch {
			return {};
		}
	}
	return args && typeof args === "object" ? args : {};
}

/**
 * The tool a PreToolUse hook is about to run, as Claude Code would name it,
 * with only a few short input fields. Any other event has no tool -> null.
 *
 * Exported for the test harness.
 */
export function toolFrom(payload) {
	if (eventOf(payload) !== "pretooluse") return null;
	const call = payload.toolCall;
	if (typeof call?.name !== "string") return null;
	// Own keys only: `constructor` and friends are on every plain object.
	const [name, field] = Object.hasOwn(TOOLS, call.name) ? TOOLS[call.name] : [call.name, null];
	const args = argsOf(call);
	const input = {};
	if (field) {
		for (const key of FIELD_SPELLINGS[field]) {
			if (typeof args[key] === "string") {
				input[field] = args[key].slice(0, MAX[field]);
				break;
			}
		}
	}
	return { name, id: typeof call.id === "string" ? call.id : null, input };
}

export function writeStatus(cwd, state, tool, sessionId) {
	try {
		const payload = writeStatusFiles(cwd, {
			state,
			agent: "antigravity",
			timestamp: new Date().toISOString(),
			// agy's transcript is not a Claude Code transcript.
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
		// Only a tab openOrchestra launched reports: an `agy` session started
		// elsewhere in this worktree runs the same hooks.
		if (!process.env.HARNESS_AGENT_TAB_ID && !process.env.HARNESS_AGENT_WORKTREE &&
			!process.env.HARNESS_REMOTE_SESSION) {
			process.exit(0);
		}
		let payload = {};
		try {
			payload = JSON.parse(readStdin() || "{}");
		} catch {
			/* unparseable payload — still record that something happened */
		}
		// `null`, a list or a bare value says nothing more than no payload.
		if (!payload || typeof payload !== "object" || Array.isArray(payload)) payload = {};
		if (!isRoot(payload)) process.exit(0);
		const state = classify(payload);
		if (state) {
			const cwd = typeof payload.cwd === "string" && payload.cwd
				? payload.cwd
				: process.env.HARNESS_AGENT_WORKTREE || process.cwd();
			writeStatus(cwd, state, toolFrom(payload), payload.conversationId);
		}
	} catch {
		// Never fail loudly (see the top of this file).
	}
	process.exit(0);
}
