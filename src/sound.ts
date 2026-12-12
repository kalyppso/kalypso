// Notification sounds: synthesized with Web Audio, so there is no audio file to ship or load.
// Two low, soft sine notes, like a desk bell heard from across the room: a rounded attack (no
// click), a long decay, and a low-pass filter so nothing bright or sharp gets through.
// - "notify": rising (something needs you: an approval, a finished task, an Inbox item).
// - "fail": falling and lower (something went wrong).
// Off with Settings > Preferences > Notifications > Sounds. At most one sound per second, so a
// burst of failures is one chime, not a stack of them.

export type Chime = "notify" | "fail";

// Notes in Hz. notify: G4 then C5 (a fourth up). fail: E4 then B3 (a fourth down).
const NOTES: Record<Chime, [number, number]> = { notify: [392, 523.25], fail: [329.63, 246.94] };
const PEAK = 0.06; // About -24 dBFS: low notes sound quieter, so a touch more than before.
const LOWPASS_HZ = 1400;
const GAP_MS = 1000;

let ctx: AudioContext | null = null;
let last = 0;
let enabled = true;

/** Follow the user's preference. */
export function setSoundsEnabled(on: boolean) {
  enabled = on;
}

function audio(): AudioContext | null {
  if (typeof window === "undefined") return null;
  const AC = window.AudioContext ?? (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
  if (!AC) return null;
  ctx ??= new AC();
  // Browsers start audio suspended until the page has been used; resuming is harmless otherwise.
  if (ctx.state === "suspended") void ctx.resume().catch(() => {});
  return ctx;
}

function note(ac: AudioContext, out: AudioNode, freq: number, start: number, length: number) {
  const osc = ac.createOscillator();
  const gain = ac.createGain();
  osc.type = "sine";
  osc.frequency.setValueAtTime(freq, start);
  gain.gain.setValueAtTime(0, start);
  gain.gain.linearRampToValueAtTime(PEAK, start + 0.025);
  gain.gain.exponentialRampToValueAtTime(0.0001, start + length);
  osc.connect(gain).connect(out);
  osc.start(start);
  osc.stop(start + length + 0.02);
}

/** Play a chime, unless sounds are off or one just played. */
export function chime(kind: Chime) {
  if (!enabled) return;
  const now = Date.now();
  if (now - last < GAP_MS) return;
  last = now;
  const ac = audio();
  if (!ac) return;
  const [a, b] = NOTES[kind];
  const t = ac.currentTime + 0.01;
  const soft = ac.createBiquadFilter();
  soft.type = "lowpass";
  soft.frequency.value = LOWPASS_HZ;
  soft.connect(ac.destination);
  note(ac, soft, a, t, 0.45);
  note(ac, soft, b, t + 0.12, 0.7);
}
