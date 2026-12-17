#!/usr/bin/env node
// kx-server: run a command on one of your namespace's servers (#72).
//
//   kx-server list
//   kx-server run NAME -- df -h /
//
// KALYPSO checks its policies first, and asks you before anything runs on a server tagged
// prod. It logs in with the server's key from its vault, which never reaches this sandbox,
// prints the output (secret values hidden) and exits with the command's exit code.

import fs from "node:fs";
import http from "node:http";

const SOCK = process.env.KALYPSO_GATEWAY_SOCK || "/run/kalypso/gateway/gateway.sock";
const KEY_FILE = process.env.KALYPSO_GATEWAY_KEY_FILE || "/run/kalypso/secrets/KALYPSO_GATEWAY_KEY";

const USAGE = `usage: kx-server list
       kx-server run NAME -- command [args...]

Runs one shell line on the server NAME once KALYPSO's policies (or you, for servers
tagged prod) allow it. It runs as the server's login user, for up to 20 seconds.`;

function die(msg, code = 2) {
  process.stderr.write(`kx-server: ${msg}\n`);
  process.exit(code);
}

const args = process.argv.slice(2);
if (!args.length || args[0] === "-h" || args[0] === "--help") {
  process.stdout.write(USAGE + "\n");
  process.exit(args.length ? 0 : 2);
}

let key;
try {
  key = fs.readFileSync(KEY_FILE, "utf8").trim();
} catch {
  die("this sandbox has no KALYPSO gateway key; restart the sandbox");
}
// The gateway socket on Linux engines, or the relay on engines that run in a VM.
const RELAY = process.env.KALYPSO_GATEWAY_URL;
const target = fs.existsSync(SOCK) || !RELAY ? { socketPath: SOCK } : (() => { const u = new URL(RELAY); return { host: u.hostname, port: Number(u.port || 80) }; })();

function call(method, path, body) {
  return new Promise((resolve) => {
    const data = body ? JSON.stringify(body) : "";
    const req = http.request(
      { ...target, path, method, headers: { authorization: `Bearer ${key}`, "content-type": "application/json", "content-length": Buffer.byteLength(data) } },
      (res) => {
        let buf = "";
        res.setEncoding("utf8");
        res.on("data", (c) => (buf += c));
        res.on("end", () => {
          let json;
          try { json = JSON.parse(buf); } catch { json = { error: buf.trim() } }
          if (res.statusCode !== 200) die(json.error || `KALYPSO answered ${res.statusCode}`, 126);
          resolve(json);
        });
      },
    );
    req.on("error", (e) => die(`can't reach KALYPSO's gateway: ${e.message}`, 126));
    req.end(data);
  });
}

if (args[0] === "list") {
  const list = await call("GET", "/_kalypso/servers");
  if (!list.length) process.stdout.write("This namespace has no servers.\n");
  for (const s of list) process.stdout.write(`${s.name}\t${s.status}\t${s.os || "-"}\t${s.tags.join(",")}\n`);
  process.exit(0);
}
if (args[0] !== "run") die(`unknown command "${args[0]}"\n\n${USAGE}`);
const name = args[1];
const sep = args.indexOf("--");
if (!name || name === "--" || sep !== 2 || sep === args.length - 1) die(`name the server, then put the command after --\n\n${USAGE}`);
// One shell line on the server: arguments are joined as typed.
const out = await call("POST", "/_kalypso/servers/exec", { server: name, command: args.slice(sep + 1).join(" ") });
process.stdout.write(out.output);
process.exit(out.exit);
