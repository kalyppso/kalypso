import { useEffect, useRef, useState } from "react";
import type { MemoryGraph as Graph } from "../bindings/MemoryGraph";

/**
 * Memories as a living network (#129). Each memory is a node (solid when shared, a dashed ring
 * when private, its halo breathing more the more it's recalled), linked by curved lines to the
 * memories it shares the most with; agents are hexagons tied to what they saved. Signals fire
 * along the links now and then, and in a burst from a memory you hover. A small force layout on
 * a canvas settles and fits the frame; drag nodes, drag the background to pan, scroll to zoom,
 * click a memory to open it. With reduced motion it lays out once and stays still.
 */

interface Sim {
  id: string;
  kind: string;
  label: string;
  shared: boolean;
  recalled: number;
  r: number;
  x: number;
  y: number;
  vx: number;
  vy: number;
  pinned: boolean;
  phase: number;
}

interface Link {
  a: number;
  b: number;
  saved: boolean;
  strength: number;
  /** Which side the curve bows to. */
  bow: number;
}

interface Pulse {
  link: number;
  /** 0 → 1 along the link, from `from`. */
  t: number;
  from: number;
  speed: number;
}

interface Ripple {
  x: number;
  y: number;
  t: number;
}

interface Hover {
  label: string;
  kind: string;
  shared: boolean;
  recalled: number;
  links: number;
  x: number;
  y: number;
}

const css = (name: string, fallback: string) => getComputedStyle(document.documentElement).getPropertyValue(name).trim() || fallback;
const reduced = () => window.matchMedia("(prefers-reduced-motion: reduce)").matches;
/** A stable small number from a string, so curves bow the same way every time. */
const hash = (s: string) => [...s].reduce((h, c) => (h * 31 + c.charCodeAt(0)) | 0, 7);

/** A colour with an alpha, for trails and fades. Hex and rgb() are understood; others pass through. */
function withAlpha(color: string, a: number) {
  const m = color.match(/^#([0-9a-f]{6})$/i);
  if (m) {
    const n = parseInt(m[1], 16);
    return `rgba(${(n >> 16) & 255}, ${(n >> 8) & 255}, ${n & 255}, ${a})`;
  }
  const r = color.match(/rgba?\(([^)]+)\)/);
  if (r) {
    const [x, y, z] = r[1].split(",").map((v) => v.trim());
    return `rgba(${x}, ${y}, ${z}, ${a})`;
  }
  return color;
}

export function MemoryGraph({ graph, onOpen }: { graph: Graph; onOpen: (id: string) => void }) {
  const wrap = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const [hover, setHover] = useState<Hover | null>(null);

  useEffect(() => {
    const el = canvas.current;
    const box = wrap.current;
    if (!el || !box) return;
    const ctx = el.getContext("2d")!;
    const still = reduced();
    let w = box.clientWidth;
    let h = box.clientHeight;
    const dpr = window.devicePixelRatio || 1;
    const size = () => {
      w = box.clientWidth;
      h = box.clientHeight;
      el.width = w * dpr;
      el.height = h * dpr;
      el.style.width = `${w}px`;
      el.style.height = `${h}px`;
    };
    size();

    // Start on a spiral, so the layout unfolds the same way each time.
    const n = graph.nodes.length;
    const nodes: Sim[] = graph.nodes.map((g, i) => {
      const a = i * 2.39996;
      const d = 30 + Math.sqrt(i) * 28;
      return {
        id: g.id, kind: g.kind, label: g.label, shared: g.scope !== "agent", recalled: Math.max(0, g.weight - 1),
        // On-screen sizes in pixels, the same at any zoom.
        r: g.kind === "agent" ? 7 : 2.6 + Math.min(4.5, Math.sqrt(g.weight) * 1.4),
        x: Math.cos(a) * d, y: Math.sin(a) * d, vx: 0, vy: 0, pinned: false,
        phase: (Math.abs(hash(g.id)) % 628) / 100,
      };
    });
    const at = new Map(nodes.map((s, i) => [s.id, i]));
    const links: Link[] = graph.edges
      .map((e) => ({ a: at.get(e.from)!, b: at.get(e.to)!, saved: e.kind === "saved", strength: e.strength, bow: hash(e.from + e.to) % 2 ? 1 : -1 }))
      .filter((l) => l.a !== undefined && l.b !== undefined);
    const byNode = new Map<number, number[]>();
    links.forEach((l, i) => {
      for (const end of [l.a, l.b]) {
        if (!byNode.has(end)) byNode.set(end, []);
        byNode.get(end)!.push(i);
      }
    });
    const related = links.map((l, i) => (l.saved ? -1 : i)).filter((i) => i >= 0);

    // ---------- Layout ----------
    let alpha = 1;
    const tick = () => {
      for (let i = 0; i < n; i++) {
        const p = nodes[i];
        for (let j = i + 1; j < n; j++) {
          const q = nodes[j];
          let dx = q.x - p.x;
          let dy = q.y - p.y;
          let d2 = dx * dx + dy * dy;
          if (d2 < 0.01) { dx = Math.random() - 0.5; dy = Math.random() - 0.5; d2 = 0.5; }
          if (d2 > 250000) continue;
          const f = (2600 * alpha) / d2;
          const d = Math.sqrt(d2);
          p.vx -= (dx / d) * f; p.vy -= (dy / d) * f;
          q.vx += (dx / d) * f; q.vy += (dy / d) * f;
        }
      }
      for (const l of links) {
        const p = nodes[l.a];
        const q = nodes[l.b];
        const dx = q.x - p.x;
        const dy = q.y - p.y;
        const d = Math.sqrt(dx * dx + dy * dy) || 1;
        const rest = l.saved ? 140 : 90 - l.strength * 30;
        const f = ((d - rest) / d) * (l.saved ? 0.02 : 0.06) * alpha;
        p.vx += dx * f; p.vy += dy * f;
        q.vx -= dx * f; q.vy -= dy * f;
      }
      for (const p of nodes) {
        p.vx -= p.x * 0.002 * alpha;
        p.vy -= p.y * 0.002 * alpha;
        if (p.pinned) { p.vx = 0; p.vy = 0; continue; }
        p.vx *= 0.6; p.vy *= 0.6;
        p.x += p.vx; p.y += p.vy;
      }
      alpha *= 0.985;
    };

    // ---------- View ----------
    const view = { x: 0, y: 0, k: 1 };
    // Until you pan or zoom, the view keeps the whole network in frame.
    let follow = true;
    const fit = () => {
      if (!follow || !nodes.length) return;
      const xs = nodes.map((p) => p.x);
      const ys = nodes.map((p) => p.y);
      const [x0, x1, y0, y1] = [Math.min(...xs), Math.max(...xs), Math.min(...ys), Math.max(...ys)];
      const k = Math.min(1.6, Math.min((w - 120) / Math.max(1, x1 - x0), (h - 120) / Math.max(1, y1 - y0)));
      view.k = k;
      view.x = -((x0 + x1) / 2) * k;
      view.y = -((y0 + y1) / 2) * k;
    };
    const screen = (x: number, y: number) => ({ x: w / 2 + view.x + x * view.k, y: h / 2 + view.y + y * view.k });

    /** The curve of a link: its ends and the control point it bows through. */
    const curve = (l: Link) => {
      const p = nodes[l.a];
      const q = nodes[l.b];
      const dx = q.x - p.x;
      const dy = q.y - p.y;
      const bend = l.saved ? 0.08 : 0.16;
      return { p, q, cx: (p.x + q.x) / 2 - dy * bend * l.bow, cy: (p.y + q.y) / 2 + dx * bend * l.bow };
    };
    const along = (l: Link, t: number) => {
      const { p, q, cx, cy } = curve(l);
      const u = 1 - t;
      return { x: u * u * p.x + 2 * u * t * cx + t * t * q.x, y: u * u * p.y + 2 * u * t * cy + t * t * q.y };
    };

    // ---------- Signals ----------
    const pulses: Pulse[] = [];
    const ripples: Ripple[] = [];
    const fire = (link: number, from: number) => {
      if (pulses.length < 60) pulses.push({ link, t: 0, from, speed: 0.008 + Math.random() * 0.01 });
    };
    let lastFire = 0;

    // ---------- Drawing ----------
    let hot = -1;
    let time = 0;
    const draw = () => {
      const accent = css("--accent-hi", "#8b7bff");
      const text = css("--text", "#e8e8e8");
      const muted = css("--text-3", "#777");
      const bg = css("--card", "#111");
      fit();
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, w, h);

      // A faint dot grid that moves with the view.
      const step = 26 * view.k;
      if (step > 9) {
        ctx.fillStyle = withAlpha(muted, 0.16);
        const ox = (((w / 2 + view.x) % step) + step) % step;
        const oy = (((h / 2 + view.y) % step) + step) % step;
        for (let x = ox; x < w; x += step) for (let y = oy; y < h; y += step) ctx.fillRect(x, y, 1, 1);
      }

      ctx.save();
      ctx.translate(w / 2 + view.x, h / 2 + view.y);
      ctx.scale(view.k, view.k);
      const px = 1 / view.k;
      const near = hot >= 0 ? new Set((byNode.get(hot) ?? []).flatMap((i) => [links[i].a, links[i].b]).concat(hot)) : null;
      const lit = (i: number) => !near || near.has(i);

      // Links: curved, brighter for stronger ones and around what you hover.
      for (const l of links) {
        const { p, q, cx, cy } = curve(l);
        const on = !near || l.a === hot || l.b === hot;
        ctx.beginPath();
        ctx.moveTo(p.x, p.y);
        ctx.quadraticCurveTo(cx, cy, q.x, q.y);
        if (l.saved) {
          ctx.setLineDash([2 * px, 4 * px]);
          ctx.strokeStyle = withAlpha(muted, on ? 0.45 : 0.08);
          ctx.lineWidth = 0.8 * px;
        } else {
          ctx.setLineDash([]);
          ctx.strokeStyle = withAlpha(accent, on ? (near ? 0.85 : 0.18 + l.strength * 0.5) : 0.05);
          ctx.lineWidth = (0.8 + l.strength * 1.4) * px;
        }
        ctx.stroke();
      }
      ctx.setLineDash([]);

      // Signals travelling along links, with a short fading trail; only their heads glow.
      for (const s of pulses) {
        const l = links[s.link];
        const forward = s.from === l.a;
        for (let k = 0; k < 5; k++) {
          const t = s.t - k * 0.035;
          if (t < 0 || t > 1) continue;
          const pt = along(l, forward ? t : 1 - t);
          ctx.beginPath();
          ctx.arc(pt.x, pt.y, (k === 0 ? 2.2 : 1.6 - k * 0.25) * px, 0, Math.PI * 2);
          ctx.fillStyle = withAlpha(k === 0 ? text : accent, k === 0 ? 0.95 : 0.6 - k * 0.12);
          if (k === 0) {
            ctx.shadowColor = accent;
            ctx.shadowBlur = 10;
          }
          ctx.fill();
          ctx.shadowBlur = 0;
        }
      }

      // Ripples from a click.
      for (const r of ripples) {
        ctx.beginPath();
        ctx.arc(r.x, r.y, (6 + r.t * 46) * px, 0, Math.PI * 2);
        ctx.strokeStyle = withAlpha(accent, 0.7 * (1 - r.t));
        ctx.lineWidth = 1.2 * px;
        ctx.stroke();
      }

      // Nodes.
      nodes.forEach((p, i) => {
        const r = p.r * px;
        ctx.globalAlpha = lit(i) ? 1 : 0.15;
        if (p.kind === "agent") {
          // A hexagon station with a lit core.
          ctx.beginPath();
          for (let k = 0; k < 6; k++) {
            const a = Math.PI / 6 + (k * Math.PI) / 3;
            const hx = p.x + Math.cos(a) * r * 1.25;
            const hy = p.y + Math.sin(a) * r * 1.25;
            if (k) ctx.lineTo(hx, hy);
            else ctx.moveTo(hx, hy);
          }
          ctx.closePath();
          ctx.fillStyle = bg;
          ctx.fill();
          ctx.strokeStyle = text;
          ctx.lineWidth = 1.3 * px;
          ctx.stroke();
          ctx.beginPath();
          ctx.arc(p.x, p.y, 1.8 * px, 0, Math.PI * 2);
          ctx.fillStyle = text;
          ctx.fill();
          ctx.font = `600 ${9.5 * px}px ui-monospace, SFMono-Regular, monospace`;
          ctx.textAlign = "center";
          ctx.fillStyle = muted;
          ctx.fillText(p.label.toUpperCase().split("").join(" "), p.x, p.y + r * 1.25 + 14 * px);
        } else {
          // A breathing halo: wider and brighter the more the memory is recalled.
          const breath = still ? 0.5 : (Math.sin(time * 1.6 + p.phase) + 1) / 2;
          const used = Math.min(5, p.recalled);
          ctx.beginPath();
          ctx.arc(p.x, p.y, r + (3 + used * 0.9 + breath * 2.5) * px, 0, Math.PI * 2);
          ctx.strokeStyle = withAlpha(accent, (0.12 + used * 0.05) * (0.6 + breath * 0.4));
          ctx.lineWidth = px;
          ctx.stroke();
          ctx.beginPath();
          ctx.arc(p.x, p.y, r, 0, Math.PI * 2);
          if (p.shared) {
            ctx.fillStyle = i === hot ? text : accent;
            ctx.fill();
          } else {
            ctx.fillStyle = bg;
            ctx.fill();
            ctx.setLineDash([1.6 * px, 1.6 * px]);
            ctx.strokeStyle = accent;
            ctx.lineWidth = 1.4 * px;
            ctx.stroke();
            ctx.setLineDash([]);
          }
        }
      });
      ctx.globalAlpha = 1;
      ctx.restore();

      // The frame: corner brackets.
      ctx.strokeStyle = withAlpha(muted, 0.55);
      ctx.lineWidth = 1;
      const c = 14;
      const m = 10;
      for (const [x, y, sx, sy] of [[m, m, 1, 1], [w - m, m, -1, 1], [m, h - m, 1, -1], [w - m, h - m, -1, -1]] as const) {
        ctx.beginPath();
        ctx.moveTo(x, y + sy * c);
        ctx.lineTo(x, y);
        ctx.lineTo(x + sx * c, y);
        ctx.stroke();
      }
    };

    // ---------- Loop ----------
    let frame = 0;
    let prev = performance.now();
    const loop = (now: number) => {
      const dt = Math.min(0.05, (now - prev) / 1000);
      prev = now;
      time += dt;
      if (alpha > 0.02) tick();
      // A signal now and then along a random link; stronger links fire more often.
      if (related.length && now - lastFire > 420) {
        lastFire = now;
        const li = related[Math.floor(Math.random() * related.length)];
        if (Math.random() < 0.4 + links[li].strength) fire(li, Math.random() < 0.5 ? links[li].a : links[li].b);
      }
      for (const s of pulses) s.t += s.speed * (dt * 60);
      for (let i = pulses.length - 1; i >= 0; i--) if (pulses[i].t > 1.18) pulses.splice(i, 1);
      for (const r of ripples) r.t += dt * 1.6;
      for (let i = ripples.length - 1; i >= 0; i--) if (ripples[i].t >= 1) ripples.splice(i, 1);
      draw();
      frame = requestAnimationFrame(loop);
    };
    if (still) {
      while (alpha > 0.02) tick();
      draw();
    } else {
      frame = requestAnimationFrame(loop);
    }
    const wake = () => {
      alpha = Math.max(alpha, 0.3);
      if (still) {
        while (alpha > 0.02) tick();
        draw();
      }
    };

    // ---------- Pointer ----------
    const toWorld = (e: PointerEvent) => {
      const r = el.getBoundingClientRect();
      return { x: (e.clientX - r.left - w / 2 - view.x) / view.k, y: (e.clientY - r.top - h / 2 - view.y) / view.k };
    };
    const pick = (x: number, y: number) => {
      let best = -1;
      let bd = Infinity;
      nodes.forEach((p, i) => {
        const d = Math.hypot(p.x - x, p.y - y);
        if (d < (p.r + 7) / view.k && d < bd) {
          bd = d;
          best = i;
        }
      });
      return best;
    };
    let drag: { node: number; ox: number; oy: number; moved: boolean } | null = null;
    const down = (e: PointerEvent) => {
      const p = toWorld(e);
      const i = pick(p.x, p.y);
      drag = { node: i, ox: e.clientX, oy: e.clientY, moved: false };
      if (i >= 0) nodes[i].pinned = true;
      el.setPointerCapture(e.pointerId);
    };
    const move = (e: PointerEvent) => {
      const p = toWorld(e);
      if (drag) {
        if (Math.abs(e.clientX - drag.ox) + Math.abs(e.clientY - drag.oy) > 3) drag.moved = true;
        if (drag.node >= 0) {
          nodes[drag.node].x = p.x;
          nodes[drag.node].y = p.y;
          wake();
        } else {
          follow = false;
          view.x += e.movementX;
          view.y += e.movementY;
        }
        if (still) draw();
        return;
      }
      const i = pick(p.x, p.y);
      if (i !== hot) {
        hot = i;
        // A burst of signals out of the memory you point at.
        if (i >= 0 && !still) for (const li of byNode.get(i) ?? []) if (!links[li].saved) fire(li, i);
        if (still) draw();
      }
      el.style.cursor = i >= 0 ? "pointer" : "grab";
      if (i >= 0) {
        const q = nodes[i];
        const s = screen(q.x, q.y);
        const count = (byNode.get(i) ?? []).filter((li) => !links[li].saved).length;
        setHover({ label: q.label, kind: q.kind, shared: q.shared, recalled: q.recalled, links: count, x: s.x, y: s.y });
      } else setHover(null);
    };
    const up = () => {
      if (drag && drag.node >= 0) {
        const q = nodes[drag.node];
        q.pinned = false;
        if (!drag.moved && q.kind === "memory") {
          ripples.push({ x: q.x, y: q.y, t: 0 });
          setTimeout(() => onOpen(q.id), still ? 0 : 280);
        }
      }
      drag = null;
    };
    const wheel = (e: WheelEvent) => {
      e.preventDefault();
      follow = false;
      view.k = Math.max(0.3, Math.min(3, view.k * (e.deltaY < 0 ? 1.1 : 0.9)));
      if (still) draw();
    };
    const leave = () => {
      hot = -1;
      setHover(null);
      if (still) draw();
    };
    el.addEventListener("pointerdown", down);
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerup", up);
    el.addEventListener("pointerleave", leave);
    el.addEventListener("wheel", wheel, { passive: false });
    const ro = new ResizeObserver(() => {
      size();
      draw();
    });
    ro.observe(box);
    return () => {
      cancelAnimationFrame(frame);
      ro.disconnect();
      el.removeEventListener("pointerdown", down);
      el.removeEventListener("pointermove", move);
      el.removeEventListener("pointerup", up);
      el.removeEventListener("pointerleave", leave);
      el.removeEventListener("wheel", wheel);
    };
  }, [graph]);

  const memories = graph.nodes.filter((n) => n.kind === "memory").length;
  const agents = graph.nodes.length - memories;
  const linkCount = graph.edges.filter((e) => e.kind === "related").length;
  return (
    <div className="mem-graph card flush">
      <div className="mem-graph-hud">
        <span><i className="dot shared" />SHARED</span>
        <span><i className="dot private" />PRIVATE</span>
        <span><i className="hex" />AGENT</span>
        <span className="spacer" />
        <span>NODES <b>{memories}</b></span>
        <span>LINKS <b>{linkCount}</b></span>
        <span>AGENTS <b>{agents}</b></span>
      </div>
      <div ref={wrap} className="mem-graph-canvas">
        <canvas ref={canvas} aria-label={`A network of ${memories} memories and how they connect`} role="img" />
        {hover && (
          <div className="mem-graph-tip" style={{ left: Math.max(8, Math.min(hover.x + 16, (wrap.current?.clientWidth ?? 800) - 300)), top: hover.y + 14 }}>
            <div className="mem-graph-tip-head">
              {hover.kind === "agent"
                ? "AGENT"
                : `MEMORY · ${hover.shared ? "SHARED" : "PRIVATE"} · RECALLED ${hover.recalled}× · ${hover.links} LINK${hover.links === 1 ? "" : "S"}`}
            </div>
            <div className="mem-graph-tip-body">{hover.label}</div>
          </div>
        )}
        <div className="mem-graph-hint">DRAG · SCROLL TO ZOOM · CLICK TO OPEN</div>
      </div>
    </div>
  );
}
