import { execFileSync } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const realpath = (p) => {
	try { return fs.realpathSync(p); } catch { return path.resolve(p); }
};

// The tab env is inherited by anything the agent starts. A nested agent hook
// running in another worktree must not report as the parent tab.
function ownsCwd(worktree, cwd) {
	if (!worktree) return false;
	const rel = path.relative(realpath(worktree), realpath(cwd));
	return rel === "" || (!rel.startsWith("..") && !path.isAbsolute(rel));
}

// Whether writing at `p` could leave the checkout: it is a symlink, or (with
// `mustBeFolder`) anything but a real folder. A missing one is fine.
function isUnsafe(p, mustBeFolder) {
	let st;
	try {
		st = fs.lstatSync(p);
	} catch (e) {
		if (e.code === "ENOENT") return false;
		throw e;
	}
	return st.isSymbolicLink() || (mustBeFolder && !st.isDirectory());
}

// Throws on I/O failure; callers must catch so status never breaks the agent.
export function writeStatusFiles(cwd, status) {
	const worktree = process.env.HARNESS_AGENT_WORKTREE;
	const inTab = !worktree || ownsCwd(worktree, cwd);
	const dir = path.join(worktree && inTab ? worktree : cwd, ".harness");
	// `.harness` sits in the checkout, which is the repo's content: a link
	// committed there would put these files wherever it points. Refused (the
	// pill stays quiet) rather than followed.
	if (isUnsafe(dir, true)) throw new Error(`${dir} is not a plain folder`);
	fs.mkdirSync(dir, { recursive: true });
	// Older tmux tabs already have HARNESS_REMOTE_SESSION from their launch.
	const id = !inTab ? undefined : process.env.HARNESS_AGENT_TAB_ID ??
		/^harness_[A-Za-z0-9_-]+_(\d+)$/.exec(process.env.HARNESS_REMOTE_SESSION ?? "")?.[1];
	const tabId = Number(id);
	const tagged = Number.isSafeInteger(tabId) && tabId > 0;
	const payload = JSON.stringify(tagged ? { ...status, tabId } : status, null, "\t") + "\n";
	const write = (file) => {
		const target = path.join(dir, file);
		if (isUnsafe(target, false)) throw new Error(`${target} is a link`);
		const tmp = path.join(dir, `.status-${process.pid}-${randomBytes(4).toString("hex")}.tmp`);
		// `wx`: never through anything already at the temp name.
		fs.writeFileSync(tmp, payload, { encoding: "utf8", flag: "wx" });
		fs.renameSync(tmp, target);
	};
	if (tagged) write(`status-tab-${tabId}.json`);
	write("status.json");
	return payload;
}

// The worktree-wide status file can be overwritten by a sibling agent before
// the host observes it. Keep one atomic record per actual harness tmux session.
export function recordTab(payload, agentSessionId) {
	const pane = process.env.TMUX_PANE;
	try {
		let session = process.env.HARNESS_REMOTE_SESSION;
		if (!session && /^%\d+$/.test(pane ?? "")) session = execFileSync("tmux", ["display-message", "-p", "-t", pane, "#{session_name}"], {
			encoding: "utf8", timeout: 500, stdio: ["ignore", "pipe", "ignore"],
		}).trim();
		if (!/^harness_[A-Za-z0-9_-]+_\d+$/.test(session)) return;
		const dir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../remote/tabs");
		fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
		// Match oo_remote::session_file_stem for long tmux session names.
		const stem = session.length <= 230 ? session : `long-${createHash("sha256").update(session).digest("hex")}`;
		const target = path.join(dir, stem + ".json");
		const next = JSON.parse(payload);
		next.agentSessionId = agentSessionId;
		next.statusSince = next.timestamp;
		if (agentSessionId) {
			try {
				const prev = JSON.parse(fs.readFileSync(target, "utf8"));
				if (prev.agent === next.agent && prev.agentSessionId === agentSessionId) {
					next.sessionFile ??= prev.sessionFile;
					if (prev.state === next.state) next.statusSince = prev.statusSince ?? prev.timestamp;
				}
			} catch { /* First event for this tab. */ }
		}
		const tmp = target + "." + process.pid;
		fs.writeFileSync(tmp, JSON.stringify(next), { mode: 0o600 });
		fs.renameSync(tmp, target);
	} catch { /* Status reporting must never interrupt the agent. */ }
}
