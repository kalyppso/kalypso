#!/usr/bin/env node
// kx-ask: ask the user multiple-choice questions and wait for the answers. The app shows
// them as a form; the answers come back as JSON on stdout.

import fs from "node:fs";
import http from "node:http";

const SOCK = process.env.KALYPSO_GATEWAY_SOCK || "/run/kalypso/gateway/gateway.sock";
const KEY_FILE = process.env.KALYPSO_GATEWAY_KEY_FILE || "/run/kalypso/secrets/KALYPSO_GATEWAY_KEY";

const USAGE = `usage: kx-ask '<json>'   or   kx-ask --file questions.json   or   kx-ask --wait ID

Asks the user one to four multiple-choice questions and waits (up to 30 minutes) for the
answers, which it prints as JSON. The JSON:

  {"questions": [{"header": "Database", "question": "Which database should the app use?",
                  "options": [{"label": "Postgres (Recommended)", "description": "..."},
                              {"label": "SQLite", "description": "..."}],
                  "multi": false}]}

header: at most 16 characters. options: two to four; the user can also write their own.
Waits at most 9 minutes per call (run it with a 10 minute timeout). If the user hasn't answered
by then it exits 4 and prints the --wait command that keeps waiting for the same questions.
Exits 0 with the answers, 3 if the user cancelled.`;

function die(msg, code = 2) {
  process.stderr.write(`kx-ask: ${msg}\n`);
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

let body;
if (args[0] === "--wait") {
  if (!args[1]) die(`give the id kx-ask printed\n\n${USAGE}`);
  body = { id: args[1] };
} else {
  const text = args[0] === "--file" ? (() => { try { return fs.readFileSync(args[1], "utf8"); } catch (e) { die(`can't read ${args[1]}: ${e.message}`); } })() : args.join(" ");
  try { body = JSON.parse(text); } catch (e) { die(`not JSON: ${e.message}\n\n${USAGE}`); }
  if (Array.isArray(body)) body = { questions: body };
}
const out = await call("POST", "/_kalypso/questions", body);
if (out.waiting) {
  process.stdout.write(`The user hasn't answered yet. Keep waiting with: kx-ask --wait ${out.waiting}\n`);
  process.exit(4);
}
if (out.cancelled) {
  process.stdout.write("The user cancelled the questions without answering.\n");
  process.exit(3);
}
const lines = out.answers.map((a, i) => {
  const said = [...a.picked, ...(a.other ? [a.other] : [])].join(", ") || "(no answer)";
  return `${body.questions?.[i]?.header || `Question ${i + 1}`}: ${said}`;
});
process.stdout.write(lines.join("\n") + "\n");
process.stdout.write(JSON.stringify(out.answers) + "\n");
