// Guards for the OpenAI-compatible agent loop, so weaker models don't stall, loop or claim success
// they haven't shown: evidence before finishing, both ends of long output, a stuck detector with
// a way out (after OpenHands), notes recited each turn (after Manus), and a mid-run checkpoint.

import crypto from "node:crypto";
import fs from "node:fs";

/** At most `n` characters: the first third and the last two thirds, since errors and test summaries come last. */
export function clip(s, n) {
  if (s.length <= n) return s;
  const head = Math.floor(n / 3);
  return `${s.slice(0, head)}\n… ${s.length - n} chars omitted …\n${s.slice(s.length - (n - head))}`;
}

/** Collects a stream's text, keeping the first `max` and a rolling last `max` characters. */
export function collector(max) {
  let head = "";
  let tail = "";
  let total = 0;
  return {
    add(c) {
      c = String(c);
      total += c.length;
      if (head.length < max) {
        const room = max - head.length;
        head += c.slice(0, room);
        c = c.slice(room);
      }
      if (c) tail = (tail + c).slice(-max);
    },
    text() {
      const omitted = total - head.length - tail.length;
      return omitted > 0 ? `${head}\n… ${omitted} chars omitted …\n${tail}` : head + tail;
    },
  };
}

export const DONE_NUDGE = "You stopped without calling a tool. If the task is done, quote the command and output from this conversation that show it. Otherwise call the next tool.";

/**
 * Whether a stop without a tool call gets the nudge: once per task, and only when the agent was
 * working (it called a tool in this task) or said nothing. A plain chat answer finishes as it is.
 */
export const shouldNudge = ({ nudged, usedTools, content }) => !nudged && (usedTools || !content?.trim());

/** Arguments the model sent, or `{ error }` (the tool result) when they aren't a JSON object. */
export function parseArgs(raw) {
  if (raw && typeof raw === "object" && !Array.isArray(raw)) return { args: raw };
  const text = raw == null || raw === "" ? "{}" : String(raw);
  try {
    const v = JSON.parse(text);
    if (v && typeof v === "object" && !Array.isArray(v)) return { args: v };
  } catch { /* reported below */ }
  return { error: `Your arguments were not valid JSON: ${text.slice(0, 200)}. Call the tool again with valid JSON.` };
}

/** A 413, or a 400 that says the prompt is too long: worth one retry after compacting. */
export function overflowed(status, body) {
  if (status === 413) return true;
  const msg = typeof body === "object" ? JSON.stringify(body ?? "") : String(body ?? "");
  // Not a bare "token": a 400 about max_tokens is a bad request, not a full window.
  return status === 400 && /context (length|window)|too long|maximum context|exceeds the (model's )?(maximum|context)|input tokens exceed/i.test(msg);
}

/** A 429 that waiting won't fix: no quota for this model on this key (Google's "limit: 0"), a daily cap, or no credit. */
export function quotaGone(status, body) {
  const msg = typeof body === "object" ? JSON.stringify(body ?? "") : String(body ?? "");
  return status === 429 && /limit:\s*0\b|PerDay|insufficient_quota/i.test(msg);
}

/** Turns at which to ask the model how it is going: a third and two thirds of the way. */
export function checkpoint(turns, max) {
  if (turns < 2 || (turns !== Math.floor(max / 3) && turns !== Math.floor((2 * max) / 3))) return null;
  return `You've used ${turns} of ${max} turns. List what is verified done, what is left, and whether your approach is working. If it isn't, change it now.`;
}

/** The agent's notes file as text for the end of the prompt (not stored), or null. */
export function notesText(file, cap = 2000) {
  let text;
  try { text = fs.readFileSync(file, "utf8").trim(); } catch { return null; }
  if (!text) return null;
  if (text.length > cap) text = "…" + text.slice(-cap);
  return `Your notes (${file}):\n${text}`;
}

/**
 * The messages with `text` added for the model as a user message. When the last message already
 * is one, the text joins it: local chat templates (Mistral, Gemma) refuse two user messages in a
 * row. Returns a new array; the messages given are not changed.
 */
export function withUserText(messages, text) {
  const last = messages.at(-1);
  if (last?.role !== "user") return [...messages, { role: "user", content: text }];
  const content = Array.isArray(last.content) ? [...last.content, { type: "text", text }] : `${last.content ?? ""}\n\n${text}`;
  return [...messages.slice(0, -1), { ...last, content }];
}

const hash = (s) => crypto.createHash("sha1").update(String(s)).digest("hex");
// A failed step: a non-zero exit, or one of the tools' own failure messages.
const failed = (r) => /\[exit (?!0\])[^\]]*\]/.test(r) || /^(failed:|could not run|not changed:|Blocked by KALYPSO|There is no tool|Your arguments were not valid JSON)/.test(r);
// Waiting on something that changes by itself: the same command seeing the same output is no loop.
const polls = (tool, args) => tool === "bash" && /\b(sleep|wait|timeout|watch)\b|\btail\s+-\w*[fF]|--follow/.test(String(args?.command ?? ""));
// The error, without numbers (times, pids, line counts) that change between identical failures.
const errorOf = (r) => hash(r.slice(-300).replace(/\d+/g, "#"));

/**
 * Watches each tool call and its result. `observe` returns null, or `{ pattern, count, note }`
 * when the agent looks stuck: the same action with the same result 3 times, the same action
 * failing with the same error 3 times, two actions alternating over 6 steps, or 8 steps that
 * found nothing new. `note` goes on the tool result; a pattern that fires again also suggests kx-ask.
 */
export function stuckDetector({ ask = false } = {}) {
  const steps = [];
  const seen = new Set();
  const fires = new Map();
  let stale = 0;
  const fire = (pattern, count, key) => {
    const n = (fires.get(key) ?? 0) + 1;
    fires.set(key, n);
    let note = `You have tried this ${count} times with the same result. Stop repeating it. Write three different hypotheses for why it isn't working, pick one you have not tried yet, and test it.`;
    if (n > 1 && ask) note += " If you still can't get past it, ask the user with kx-ask.";
    return { pattern, count, note };
  };
  return {
    observe(tool, args, result) {
      result = String(result);
      const s = { action: hash(`${tool} ${JSON.stringify(args ?? {})}`), result: hash(result), error: failed(result) ? errorOf(result) : null };
      const poll = polls(tool, args);
      // Nothing new: this action has given this result before (an edit saying "edited" is new work).
      const pair = `${s.action} ${s.result}`;
      if (!poll) stale = seen.has(pair) ? stale + 1 : 0;
      seen.add(pair);
      steps.push(s);
      const last = steps.at(-1);
      let same = 0;
      while (same < steps.length && steps.at(-1 - same).action === last.action && steps.at(-1 - same).result === last.result) same++;
      if (same >= 3 && !poll) return fire("repeat", same, `repeat ${last.action}`);
      let errs = 0;
      while (last.error && errs < steps.length && steps.at(-1 - errs).action === last.action && steps.at(-1 - errs).error === last.error) errs++;
      if (errs >= 3) return fire("error", errs, `error ${last.action}`);
      let alt = 2;
      while (alt < steps.length && steps.at(-1 - alt).action === steps.at(-1 - (alt - 2)).action && steps.at(-1 - alt).result === steps.at(-1 - (alt - 2)).result) alt++;
      if (alt >= 6 && last.action !== steps.at(-2).action) return fire("alternate", alt, `alternate ${[last.action, steps.at(-2).action].sort().join(" | ")}`);
      if (stale >= 8) {
        const r = fire("stale", stale, "stale");
        stale = 0;
        return r;
      }
      return null;
    },
  };
}
