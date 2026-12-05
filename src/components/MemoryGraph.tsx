import { useEffect, useRef, useState } from "react";
import type { MemoryGraph as Graph } from "../bindings/MemoryGraph";

/**
 * Memories as a network (#129): each memory a node (filled when shared, outlined when private,
 * bigger the more it's recalled), linked to the memories it shares the most with, and to the
 * agent that saved it. A small force layout on a canvas: nodes push apart, links pull related
 * memories together, and it settles. Drag a node to move it, drag the background to pan, hover
 * to see a memory and its neighbours, click to open it.
 */

interface Sim {
  id: string;
  kind: string;
  label: string;
  shared: boolean;
  r: number;
  x: number;
  y: number;
  vx: number;
  vy: number;
  pinned: boolean;
}

const css = (name: string, fallback: string) => getComputedStyle(document.documentElement).getPropertyValue(name).trim() || fallback;
const reduced = () => window.matchMedia("(prefers-reduced-motion: reduce)").matches;

export function MemoryGraph({ graph, onOpen }: { graph: Graph; onOpen: (id: string) => void }) {
  const wrap = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const [hover, setHover] = useState<{ label: string; kind: string; x: number; y: number } | null>(null);

  useEffect(() => {
    const el = canvas.current;
    const box = wrap.current;
    if (!el || !box) return;
    const ctx = el.getContext("2d")!;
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

    // Start on a circle, so the layout unfolds the same way each time.
    const n = graph.nodes.length;
    const nodes: Sim[] = graph.nodes.map((g, i) => {
      const a = (i / Math.max(1, n)) * Math.PI * 2;
      const d = 40 + (i % 7) * 18;
      return {
        id: g.id, kind: g.kind, label: g.label, shared: g.scope !== "agent",
        // On-screen sizes in pixels, the same at any zoom.
        r: g.kind === "agent" ? 5 : 3 + Math.min(5, Math.sqrt(g.weight) * 1.6),
        x: Math.cos(a) * d, y: Math.sin(a) * d, vx: 0, vy: 0, pinned: false,
      };
    });
    const at = new Map(nodes.map((s, i) => [s.id, i]));
    const links = graph.edges
      .map((e) => ({ a: at.get(e.from)!, b: at.get(e.to)!, saved: e.kind === "saved", strength: e.strength }))
      .filter((l) => l.a !== undefined && l.b !== undefined);
    const neighbours = new Map<number, Set<number>>();
    for (const l of links) {
      if (!neighbours.has(l.a)) neighbours.set(l.a, new Set());
      if (!neighbours.has(l.b)) neighbours.set(l.b, new Set());
      neighbours.get(l.a)!.add(l.b);
      neighbours.get(l.b)!.add(l.a);
    }

    let alpha = 1;
    const tick = () => {
      // Repulsion between every pair, springs along links, a pull to the middle.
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

    const view = { x: 0, y: 0, k: 1 };
    // Until you pan or zoom, the view keeps the whole network in frame.
    let follow = true;
    const fit = () => {
      if (!follow || !nodes.length) return;
      const xs = nodes.map((p) => p.x);
      const ys = nodes.map((p) => p.y);
      const [x0, x1, y0, y1] = [Math.min(...xs), Math.max(...xs), Math.min(...ys), Math.max(...ys)];
      const k = Math.min(1.6, Math.min((w - 80) / Math.max(1, x1 - x0), (h - 80) / Math.max(1, y1 - y0)));
      view.k = k;
      view.x = -((x0 + x1) / 2) * k;
      view.y = -((y0 + y1) / 2) * k;
    };
    let hot = -1;
    const draw = () => {
      const accent = css("--accent-hi", "#7c5cff");
      const text = css("--text", "#111");
      const muted = css("--text-3", "#888");
      const bg = css("--card", "#fff");
      fit();
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, w, h);
      ctx.translate(w / 2 + view.x, h / 2 + view.y);
      ctx.scale(view.k, view.k);
      const near = hot >= 0 ? neighbours.get(hot) ?? new Set<number>() : null;
      const lit = (i: number) => !near || i === hot || near.has(i);
      for (const l of links) {
        const on = !near || l.a === hot || l.b === hot;
        ctx.strokeStyle = l.saved ? muted : accent;
        ctx.globalAlpha = on ? (l.saved ? 0.28 : 0.2 + l.strength * 0.6) : 0.05;
        ctx.lineWidth = (l.saved ? 0.8 : 1 + l.strength) / view.k;
        ctx.beginPath();
        ctx.moveTo(nodes[l.a].x, nodes[l.a].y);
        ctx.lineTo(nodes[l.b].x, nodes[l.b].y);
        ctx.stroke();
      }
      nodes.forEach((p, i) => {
        ctx.globalAlpha = lit(i) ? 1 : 0.18;
        const r = p.r / view.k;
        ctx.beginPath();
        if (p.kind === "agent") {
          ctx.rect(p.x - r, p.y - r, r * 2, r * 2);
          ctx.fillStyle = text;
          ctx.fill();
        } else {
          ctx.arc(p.x, p.y, r, 0, Math.PI * 2);
          if (p.shared) {
            ctx.fillStyle = accent;
            ctx.fill();
          } else {
            ctx.fillStyle = bg;
            ctx.fill();
            ctx.strokeStyle = accent;
            ctx.lineWidth = 1.5 / view.k;
            ctx.stroke();
          }
        }
        if (p.kind === "agent") {
          ctx.fillStyle = muted;
          ctx.font = `${11 / view.k}px ui-monospace, monospace`;
          ctx.textAlign = "center";
          ctx.fillText(p.label, p.x, p.y + r + 13 / view.k);
        }
      });
      ctx.globalAlpha = 1;
    };

    let frame = 0;
    const run = () => {
      tick();
      draw();
      if (alpha > 0.02) frame = requestAnimationFrame(run);
    };
    if (reduced()) {
      while (alpha > 0.02) tick();
      draw();
    } else {
      run();
    }
    const wake = () => {
      if (alpha <= 0.02) { alpha = 0.3; cancelAnimationFrame(frame); if (reduced()) { while (alpha > 0.02) tick(); draw(); } else run(); }
    };

    // Pointer: which node is under it, dragging nodes or the view.
    const toWorld = (e: PointerEvent) => {
      const r = el.getBoundingClientRect();
      return { x: (e.clientX - r.left - w / 2 - view.x) / view.k, y: (e.clientY - r.top - h / 2 - view.y) / view.k, sx: e.clientX - r.left, sy: e.clientY - r.top };
    };
    const pick = (x: number, y: number) => {
      let best = -1;
      let bd = Infinity;
      nodes.forEach((p, i) => {
        const d = Math.hypot(p.x - x, p.y - y);
        if (d < (p.r + 6) / view.k && d < bd) { bd = d; best = i; }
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
        draw();
        return;
      }
      const i = pick(p.x, p.y);
      if (i !== hot) {
        hot = i;
        draw();
      }
      el.style.cursor = i >= 0 ? "pointer" : "grab";
      setHover(i >= 0 ? { label: nodes[i].label, kind: nodes[i].kind, x: p.sx, y: p.sy } : null);
    };
    const up = () => {
      if (drag && drag.node >= 0) {
        nodes[drag.node].pinned = false;
        if (!drag.moved && nodes[drag.node].kind === "memory") onOpen(nodes[drag.node].id);
      }
      drag = null;
    };
    const wheel = (e: WheelEvent) => {
      e.preventDefault();
      follow = false;
      view.k = Math.max(0.3, Math.min(3, view.k * (e.deltaY < 0 ? 1.1 : 0.9)));
      draw();
    };
    const leave = () => { hot = -1; setHover(null); draw(); };
    el.addEventListener("pointerdown", down);
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerup", up);
    el.addEventListener("pointerleave", leave);
    el.addEventListener("wheel", wheel, { passive: false });
    const ro = new ResizeObserver(() => { size(); draw(); });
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
  return (
    <div className="mem-graph card flush">
      <div className="mem-graph-legend faint small">
        <span><i className="dot shared" />Shared</span>
        <span><i className="dot private" />Private</span>
        <span><i className="dot agent" />Agent</span>
        <span className="spacer" />
        <span>{memories} memories · {graph.edges.filter((e) => e.kind === "related").length} links · drag, scroll to zoom</span>
      </div>
      <div ref={wrap} className="mem-graph-canvas">
        <canvas ref={canvas} aria-label={`A graph of ${memories} memories and how they connect`} role="img" />
        {hover && (
          <div className="tip mem-graph-tip" style={{ left: hover.x + 12, top: hover.y + 12 }}>
            {hover.kind === "agent" ? <b>{hover.label}</b> : hover.label}
          </div>
        )}
      </div>
    </div>
  );
}
