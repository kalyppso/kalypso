#!/usr/bin/env node
// kx-proof: leave proof that something works, for the user to see on the Proofs page.
//
//   kx-proof run "tests pass" -- npm test
//   kx-proof note "PR opened" --link https://github.com/o/r/pull/7
//
// A run is done by KALYPSO, not by you: the output kept is the output it saw.

import fs from "node:fs";
import http from "node:http";

const SOCK = process.env.KALYPSO_GATEWAY_SOCK || "/run/kalypso/gateway/gateway.sock";
const KEY_FILE = process.env.KALYPSO_GATEWAY_KEY_FILE || "/run/kalypso/secrets/KALYPSO_GATEWAY_KEY";

const USAGE = `usage: kx-proof run "what it shows" -- command [args...]
       kx-proof note "what it is" [--link URL] [text...]

run:  KALYPSO runs the command in this sandbox itself (where you'd run it) and keeps the
      exit code and output as proof for the user. Exits with the command's exit code.
note: keeps what you say, with a link (a pull request, a deploy). Not checked.`;

function die(msg, code = 2) {
  process.stderr.write(`kx-proof: ${msg}\n`);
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

const [what, title, ...rest] = args;
if (!title || title === "--") die(`give a title first\n\n${USAGE}`);
if (what === "run") {
  const sep = rest.indexOf("--");
  if (sep !== 0 || rest.length < 2) die(`put the command after --\n\n${USAGE}`);
  // Printing a file you wrote proves only that you wrote it. Proof checks the work itself.
  const cmd = rest.slice(1).join(" ").trim();
  if (/^(cat|less|more|head|tail|bat|ls|echo|printf|stat|wc|file|tree)\b/.test(cmd) && !/[|;&]/.test(cmd))
    die(`that only prints something, which proves nothing. Run what shows the work works:\n  tests passing, curl getting the fixed page, the exploit returning the flag, a scan finding the port.\nTo hand over a report, say where it is in your reply instead.`);
  // One shell line: arguments are joined as typed.
  const out = await call("POST", "/_kalypso/proofs", { title, command: rest.slice(1).join(" ") });
  process.stdout.write(out.output.endsWith("\n") || !out.output ? out.output : out.output + "\n");
  process.stdout.write(`kx-proof: kept as proof #${out.id} (exit ${out.exit ?? "none: timed out"})\n`);
  process.exit(out.exit ?? 124);
}
if (what === "note") {
  const at = rest.indexOf("--link");
  const link = at >= 0 ? rest[at + 1] || "" : "";
  const note = rest.filter((_, i) => at < 0 || (i !== at && i !== at + 1)).join(" ");
  const out = await call("POST", "/_kalypso/proofs", { title, note, link });
  process.stdout.write(`kx-proof: kept as proof #${out.id}\n`);
  process.exit(0);
}
die(`unknown command "${what}"\n\n${USAGE}`);
