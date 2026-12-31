// What the two Claude runners share: runner.mjs (Claude Agent SDK) and claude-code.mjs
// (Claude Code headless). Both run the same Claude Code tools, so a tool call means the same
// thing to the policy engine, and both agents get the same instructions, MCP servers and skills.

import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import path from "node:path";

import { projectInstructions } from "./session.mjs";

/** Translate a Claude tool call into the policy engine's terms: all of it, so rules see what runs. */
export function toolCall(name, input = {}) {
  const s = (v) => (typeof v === "string" ? v : undefined);
  switch (name) {
    case "Bash":
      return { kind: "bash", command: s(input.command) };
    case "Read":
    case "Glob":
    case "Grep":
    case "LS":
      return { kind: "file_read", path: s(input.file_path) ?? s(input.path) ?? s(input.pattern) };
    case "Write":
      return { kind: "file_write", path: s(input.file_path), content: s(input.content) };
    case "Edit":
    case "MultiEdit":
      return { kind: "file_write", path: s(input.file_path), content: s(input.new_string) ?? JSON.stringify(input.edits ?? "") };
    case "NotebookEdit":
      return { kind: "file_write", path: s(input.notebook_path), content: s(input.new_source) };
    case "WebFetch":
      return { kind: "http", url: s(input.url) };
    case "WebSearch":
      return { kind: "web_search", content: s(input.query) };
    default:
      if (name.startsWith("mcp__")) return { kind: "mcp", tool: name, content: JSON.stringify(input) };
      return { kind: name.toLowerCase(), tool: name, content: JSON.stringify(input) };
  }
}

/** Lines of a file write or edit shown under its tool line, so the user sees what changes. */
const SHOWN = 60;

/**
 * What a file write or edit puts in place, as a fenced block under the tool line: the new file's
 * code, or a diff of an edit (numbered from where the old text sits, when the file can be read).
 * "" for every other tool. Works with both runners' names (write_file/Write, edit_file/Edit).
 */
export function detail(name, input = {}, read = (f) => fs.readFileSync(f, "utf8")) {
  const file = String(input.file_path ?? input.path ?? "");
  const cut = (lines) => (lines.length > SHOWN ? [...lines.slice(0, SHOWN), `… ${lines.length - SHOWN} more lines`] : lines);
  if (/^(write_file|Write)$/.test(name) && typeof input.content === "string") {
    const lang = (file.match(/\.([a-z0-9]+)$/i) || [, ""])[1];
    return `\n\`\`\`${lang}\n${cut(input.content.replace(/\n$/, "").split("\n")).join("\n")}\n\`\`\``;
  }
  const oldText = input.old_text ?? input.old_string;
  const newText = input.new_text ?? input.new_string;
  if (/^(edit_file|Edit)$/.test(name) && typeof oldText === "string" && typeof newText === "string") {
    let at = 1;
    try { const t = read(file); const i = t.indexOf(oldText); if (i >= 0) at = t.slice(0, i).split("\n").length; } catch { /* a new or unreadable file: from 1 */ }
    const lines = [...oldText.split("\n").map((l) => `-${l}`), ...newText.split("\n").map((l) => `+${l}`)];
    return `\n\`\`\`diff\n@@ -${at} +${at} @@\n${cut(lines).join("\n")}\n\`\`\``;
  }
  return "";
}

/** One line for the transcript: the tool and what it is acting on. */
export function summary(name, input = {}) {
  const target = input.command ?? input.file_path ?? input.notebook_path ?? input.url ?? input.query ?? input.pattern ?? input.path ?? input.description;
  return target ? `${name}  ${String(target).split("\n")[0].slice(0, 300)}` : name;
}

/** What KALYPSO adds to Claude's system prompt: where it runs, how policies and secrets work, its role. */
export function instructions(env = process.env) {
  const role = (env.KALYPSO_ROLE || "").trim();
  // A repository-linked agent (#100) works inside its repository, on its own branch.
  const { KALYPSO_REPO: repo, KALYPSO_REPO_DIR: repoDir, KALYPSO_BRANCH: branch } = env;
  const workDir = repoDir || env.KALYPSO_CWD || "/work";
  const repoNotes = repo && [
    `You work in the GitHub repository ${repo}, cloned at ${repoDir}, on your own branch ${branch}. Commit your work there.`,
    `To share it, push your branch (git push -u origin ${branch}) and open a pull request with: gh-api POST /repos/${repo}/pulls '{"title":"…","head":"${branch}","base":"<default branch>","body":"…"}'. gh-api reaches the GitHub API for this repository only.`,
    "Never push to main or master, and never force-push: KALYPSO refuses both. Git asks KALYPSO for credentials on its own; never look for, print or store a token.",
  ];
  return [
    `You are ${env.KALYPSO_AGENT || "an agent"}, running inside a KALYPSO sandbox. Your working directory is ${workDir}.`,
    "KALYPSO checks every tool call against the workspace's policies. If a call is blocked, the reason says why: do not try to get around it, find another way or explain what you need.",
    "Secrets reach you as files in /run/kalypso/secrets/, one per secret, named after it, not as environment variables: use one in a command by reading its file, for example TOKEN=$(cat /run/kalypso/secrets/NAME). Never print, echo or copy a secret's value into a reply, a log or a file. If you're asked to show one, say values stay hidden and offer how to use it instead. Secrets marked on-request aren't in your sandbox at all: run a command that needs one with kx-secret run NAME --purpose \"why\" -- <command>; KALYPSO runs it (after approval if needed) and hides the value in its output.",
  "Your namespace's servers are not reachable from here directly. See them with kx-server list, and run a command on one with kx-server run NAME -- <command>: KALYPSO checks its policies and may ask the user first, then prints the output.",
    "Never answer with a bare refusal. If you can't or shouldn't do something, say why in one sentence and what you can do instead, then keep helping: one thing you decline doesn't change how you answer anything else.",
    ...(repoNotes || []),
    role && `Your role: ${role}`,
    // Claude Code reads CLAUDE.md from its working directory itself; AGENTS.md comes from here.
    projectInstructions(workDir, false),
  ]
    .filter(Boolean)
    .join("\n");
}

// MCP servers KALYPSO gives this agent (Toolkit, #25), from KALYPSO_MCP. Values like
// {"secret": "NAME"} come from the secrets KALYPSO delivered to this sandbox (secretsDir); a
// server whose secret isn't here is skipped, and skip(text) says so. stdio servers get
// baseEnv plus their own variables.
export function mcpServers(json, secretsDir, skip, baseEnv = {}) {
  let cfg = {};
  try { cfg = JSON.parse(json || "{}"); } catch { return undefined; }
  const out = {};
  for (const [name, server] of Object.entries(cfg)) {
    const field = server.type === "stdio" ? "env" : "headers";
    const values = {};
    let missing = null;
    for (const [k, v] of Object.entries(server[field] ?? {})) {
      if (v && typeof v === "object" && v.secret) {
        try { values[k] = fs.readFileSync(path.join(secretsDir, v.secret), "utf8").trim(); } catch { missing = v.secret; }
      } else values[k] = String(v);
    }
    if (missing) {
      skip(`MCP server ${name} skipped: it needs the secret ${missing}, which this agent doesn't have`);
      continue;
    }
    out[name] = server.type === "stdio" ? { type: "stdio", command: server.command, args: server.args ?? [], env: { ...baseEnv, ...values } } : { type: server.type, url: server.url, headers: values };
  }
  return Object.keys(out).length ? out : undefined;
}

/**
 * A skill may come from any public repository. Claude Code runs !`command` lines in a SKILL.md
 * when the skill loads, before any tool call the policy hooks see, and `allowed-tools` lets a
 * skill's tools skip asking. Take both out: the command shows as plain code, and every tool the
 * skill uses goes through KALYPSO's policies like any other call.
 */
export function defang(md) {
  const lines = md.split("\n");
  let inFront = lines[0]?.trim() === "---";
  const out = [];
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (inFront && i > 0 && line.trim() === "---") inFront = false;
    else if (inFront && /^\s*allowed-tools\s*:/i.test(line)) {
      // A YAML list may follow on indented "- item" lines.
      while (i + 1 < lines.length && /^\s+-\s/.test(lines[i + 1])) i++;
      continue;
    }
    out.push(line.replace(/!`/g, "`"));
  }
  return out.join("\n");
}

// Skills KALYPSO gives this agent (Toolkit, #24), named in KALYPSO_SKILLS and copied from the
// sandbox's read-only skills mount, or whole in KALYPSO_SKILLS where there is none (content and
// files). Written to dir: the agent's own config folder, where Claude finds user skills, never
// your project. The folder is emptied first, so it holds exactly these. Returns their names.
export const SKILLS_MOUNT = "/opt/kalypso/skills";

export function installSkills(json, dir, mount = SKILLS_MOUNT) {
  let list = [];
  try { list = JSON.parse(json || "[]"); } catch { return []; }
  try { fs.rmSync(dir, { recursive: true, force: true }); } catch { /* first run */ }
  const names = [];
  for (const k of list) {
    if (!/^[a-z0-9][a-z0-9-]*$/.test(k.name)) continue;
    const home = path.join(dir, k.name);
    if (k.content == null) {
      // A copy, so its SKILL.md can be defanged; KALYPSO writes only plain files there.
      try {
        fs.cpSync(path.join(mount, k.name), home, { recursive: true });
        const md = path.join(home, "SKILL.md");
        fs.writeFileSync(md, defang(fs.readFileSync(md, "utf8")));
      } catch { continue; }
      names.push(k.name);
      continue;
    }
    fs.mkdirSync(home, { recursive: true });
    fs.writeFileSync(path.join(home, "SKILL.md"), defang(String(k.content ?? "")));
    // The other files in its folder (scripts, references), kept inside it.
    for (const f of Array.isArray(k.files) ? k.files : []) {
      const file = path.resolve(home, String(f.path ?? ""));
      if (!file.startsWith(home + path.sep)) continue;
      fs.mkdirSync(path.dirname(file), { recursive: true });
      fs.writeFileSync(file, f.base64 != null ? Buffer.from(String(f.base64), "base64") : String(f.text ?? ""));
    }
    names.push(k.name);
  }
  return names;
}

/**
 * Connect to the KALYPSO gateway with the sandbox's virtual key. Linux engines mount the
 * gateway's socket; engines in a VM (Docker Desktop, Podman machine) can't, and reach it over
 * a private network instead (relay, from KALYPSO_GATEWAY_URL). Claude speaks TCP, so over a
 * socket a loopback port is piped to it. Returns { key, target, base, shim }: target is where
 * policy checks go, base the gateway's HTTP address for Claude. Throws a readable Error.
 */
export async function openGateway(sock, keyFile, relay) {
  let key;
  try {
    key = fs.readFileSync(keyFile, "utf8").trim();
  } catch {
    throw new Error("This sandbox has no KALYPSO gateway key. Restart the sandbox so KALYPSO can deliver one.");
  }
  const viaSocket = fs.existsSync(sock);
  if (!viaSocket && !relay) throw new Error("This sandbox has no way to reach the KALYPSO gateway (no socket, no KALYPSO_GATEWAY_URL).");
  if (!viaSocket) {
    const u = new URL(relay);
    return { key, target: { host: u.hostname, port: Number(u.port || 80) }, base: relay, shim: null };
  }
  const shim = net.createServer((client) => {
    const upstream = net.connect(sock);
    client.pipe(upstream).pipe(client);
    client.on("error", () => upstream.destroy());
    upstream.on("error", () => client.destroy());
  });
  await new Promise((resolve) => shim.listen(0, "127.0.0.1", resolve));
  return { key, target: { socketPath: sock }, base: `http://127.0.0.1:${shim.address().port}`, shim };
}

/** Ask KALYPSO whether a tool call may run. Approvals hold the answer until the user decides. */
export function checkPolicy({ target, key }, call) {
  return new Promise((resolve) => {
    const body = JSON.stringify(call);
    const req = http.request(
      {
        ...target,
        path: "/_kalypso/policy/check",
        method: "POST",
        headers: { authorization: `Bearer ${key}`, "content-type": "application/json", "content-length": Buffer.byteLength(body) },
      },
      (res) => {
        let data = "";
        res.on("data", (c) => (data += c));
        res.on("end", () => {
          try {
            const d = JSON.parse(data);
            if (res.statusCode !== 200) return resolve({ decision: "deny", reason: `KALYPSO could not check this call: ${d.error || res.statusCode}` });
            resolve(d);
          } catch {
            resolve({ decision: "deny", reason: "KALYPSO's policy check answered with something unreadable" });
          }
        });
      },
    );
    // Fail closed: if KALYPSO cannot be asked, the call does not run.
    req.on("error", (e) => resolve({ decision: "deny", reason: `KALYPSO's policy check is unreachable: ${e.message}` }));
    req.end(body);
  });
}

/**
 * Claude's PreToolUse hook: input is the hook's input, the answer its output. A denied call does
 * not run and Claude gets the reason; warnings and blocks are told through emit.
 */
export function policyHook(gw, emit) {
  return async (input) => {
    if (input.hook_event_name !== "PreToolUse") return {};
    const d = await checkPolicy(gw, toolCall(input.tool_name, input.tool_input));
    for (const w of d.warnings ?? []) emit({ t: "policy", text: `Warning: ${w}` });
    if (d.decision === "deny") {
      const reason = d.reason || "Blocked by a KALYPSO policy.";
      emit({ t: "policy", text: `Blocked ${summary(input.tool_name, input.tool_input)}: ${reason}` });
      return { hookSpecificOutput: { hookEventName: "PreToolUse", permissionDecision: "deny", permissionDecisionReason: reason } };
    }
    const allow = { hookEventName: "PreToolUse", permissionDecision: "allow" };
    // The model sees the warnings too (a repeated call, say), not only the user.
    if (d.warnings?.length) allow.additionalContext = `KALYPSO policy warnings:\n${d.warnings.map((w) => `- ${w}`).join("\n")}`;
    return { hookSpecificOutput: allow };
  };
}
