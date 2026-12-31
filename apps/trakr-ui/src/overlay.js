// Layered golf pose & coaching overlay rendered client-side on the camera canvas.
//
// Layers (each independently toggleable):
//   1. skeleton  - Halpe26 bones & joints, side-coded (lead cyan, trail amber,
//                  spine white) with opacity scaled by confidence.
//   2. guides    - Address reference lines (Face-On: head circle, hip sway walls,
//                  address spine; DTL: tush line, address spine, head height).
//   3. trail     - Fading lead-wrist hand path trace (~48 frames).
//   4. metrics   - Compact corner HUD pills with live values, address deltas,
//                  and tour-range status colors.
//   5. drawings  - Optional manual coach lines, 3-point angle protractors, and
//                  circles drawn directly onto the live feed.

const MIN_CONF = 0.35;
const TRAIL_MAX = 48;

// Halpe26 bone pairs with anatomical side color key.
const BONES = [
  // Spine & torso (center)
  [17, 18, "center"],
  [18, 19, "center"],
  [5, 6, "center"],
  [11, 12, "center"],
  // Left side (lead for right-handed golfer)
  [5, 7, "left"],
  [7, 9, "left"],
  [11, 13, "left"],
  [13, 15, "left"],
  [15, 24, "left"],
  [15, 20, "left"],
  [20, 22, "left"],
  // Right side (trail for right-handed golfer)
  [6, 8, "right"],
  [8, 10, "right"],
  [12, 14, "right"],
  [14, 16, "right"],
  [16, 25, "right"],
  [16, 21, "right"],
  [21, 23, "right"],
];

const COLORS = {
  center: "#f8fafc",
  lead: "#38bdf8",   // cyan
  trail: "#f59e0b",  // amber
  ok: "#22c55e",
  warn: "#f59e0b",
  alert: "#ef4444",
  guide: "rgba(248, 250, 252, 0.55)",
  draw: "#e879f9",   // vivid magenta for manual coach lines
};

export const overlayConfig = {
  skeleton: true,
  guides: true,
  trail: true,
  metrics: true,
  tool: "off", // "off" | "line" | "angle" | "circle"
};

function sideColor(side, handedness) {
  if (side === "center") return COLORS.center;
  const leadIsLeft = handedness !== "left";
  const isLead = (side === "left") === leadIsLeft;
  return isLead ? COLORS.lead : COLORS.trail;
}

function statusColor(status) {
  if (status === "alert") return COLORS.alert;
  if (status === "warn") return COLORS.warn;
  if (status === "in_range") return COLORS.ok;
  return "#cbd5e1";
}

function kp(keypoints, idx) {
  const p = keypoints?.[idx];
  return p && p.confidence >= MIN_CONF ? p : null;
}

/** Per-camera overlay state (hand trail + manual coach drawings). */
export class TileOverlay {
  constructor(canvas) {
    this.canvas = canvas;
    this.trail = [];       // [{ x, y }]
    this.drawings = [];    // persisted shapes in normalized [0..1] coords
    this.draft = null;     // in-progress drawing shape
    this.anglePts = [];    // 3-point angle accumulator
    this._bindPointer();
  }

  clearTrail() {
    this.trail = [];
  }

  clearDrawings() {
    this.drawings = [];
    this.draft = null;
    this.anglePts = [];
  }

  /** Render all active overlay layers onto `ctx` (after video image is drawn). */
  draw(ctx, overlay) {
    const w = this.canvas.width;
    const h = this.canvas.height;
    if (!w || !h) return;

    if (overlay?.pose?.keypoints) {
      const kps = overlay.pose.keypoints;
      const handedness = overlay.handedness ?? "right";
      const leadWristIdx = handedness === "left" ? 10 : 9;
      const wrist = kp(kps, leadWristIdx);
      if (wrist) {
        this.trail.push({ x: wrist.x, y: wrist.y });
        if (this.trail.length > TRAIL_MAX) this.trail.shift();
      } else if (this.trail.length > 0) {
        this.trail.shift();
      }

      if (overlayConfig.guides && overlay.address) {
        this._drawGuides(ctx, w, h, overlay);
      }
      if (overlayConfig.trail && this.trail.length >= 2) {
        this._drawTrail(ctx, w);
      }
      if (overlayConfig.skeleton) {
        this._drawSkeleton(ctx, w, kps, handedness);
      }
      if (overlayConfig.metrics) {
        this._drawMetrics(ctx, w, overlay);
      }
    } else if (this.trail.length > 0) {
      this.trail = [];
    }

    // Manual coach drawings render even when pose is off.
    if (this.drawings.length > 0 || this.draft || this.anglePts.length > 0) {
      this._drawManual(ctx, w, h);
    }
  }

  _drawSkeleton(ctx, w, kps, handedness) {
    const lw = Math.max(1.8, w / 340);
    const r = Math.max(2.6, w / 230);
    ctx.save();
    ctx.lineCap = "round";
    ctx.lineJoin = "round";

    for (const [aIdx, bIdx, side] of BONES) {
      const a = kp(kps, aIdx);
      const b = kp(kps, bIdx);
      if (!a || !b) continue;
      const conf = Math.min(a.confidence, b.confidence);
      ctx.globalAlpha = Math.min(0.92, Math.max(0.25, conf));
      ctx.strokeStyle = sideColor(side, handedness);
      ctx.lineWidth = side === "center" ? lw * 1.15 : lw;
      ctx.beginPath();
      ctx.moveTo(a.x, a.y);
      ctx.lineTo(b.x, b.y);
      ctx.stroke();
    }

    // Draw joints (skip eyes/ears to keep face clean; keep head/neck/hips/limbs/feet)
    const show = [5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 24, 25];
    for (const idx of show) {
      const p = kp(kps, idx);
      if (!p) continue;
      const side =
        idx === 17 || idx === 18 || idx === 19
          ? "center"
          : (idx < 17) === (idx % 2 === 1) // Halpe26: left is odd on the body, even on the feet
            ? "left"
            : "right";
      ctx.globalAlpha = Math.min(0.96, Math.max(0.3, p.confidence));
      ctx.fillStyle = sideColor(side, handedness);
      ctx.beginPath();
      ctx.arc(p.x, p.y, idx === 17 ? r * 1.15 : r, 0, Math.PI * 2);
      ctx.fill();
      ctx.strokeStyle = "rgba(15, 17, 23, 0.85)";
      ctx.lineWidth = 1;
      ctx.stroke();
    }
    ctx.restore();
  }

  _drawGuides(ctx, w, h, overlay) {
    const addr = overlay.address;
    const metricsById = new Map((overlay.metrics ?? []).map((m) => [m.id, m]));
    const lw = Math.max(1.4, w / 460);

    ctx.save();
    ctx.setLineDash([6, 5]);
    ctx.lineWidth = lw;

    // Address spine ghost line (both views)
    const spineMetric = metricsById.get("spine_angle") ?? metricsById.get("spine_tilt");
    ctx.strokeStyle = spineMetric?.status ? statusColor(spineMetric.status) : COLORS.guide;
    ctx.globalAlpha = 0.7;
    const dx = addr.neck.x - addr.hip.x;
    const dy = addr.neck.y - addr.hip.y;
    ctx.beginPath();
    ctx.moveTo(addr.hip.x - dx * 0.25, addr.hip.y - dy * 0.25);
    ctx.lineTo(addr.neck.x + dx * 0.35, addr.neck.y + dy * 0.35);
    ctx.stroke();

    if (addr.role === "face_on") {
      // Head circle
      const headMetric = metricsById.get("head_drift");
      ctx.strokeStyle = headMetric?.status ? statusColor(headMetric.status) : COLORS.guide;
      ctx.globalAlpha = 0.8;
      ctx.beginPath();
      ctx.arc(addr.head.x, addr.head.y, Math.max(14, addr.scale_px * 0.26), 0, Math.PI * 2);
      ctx.stroke();

      // Lead & trail hip sway walls
      const hipMetric = metricsById.get("hip_sway");
      ctx.strokeStyle = hipMetric?.status ? statusColor(hipMetric.status) : COLORS.guide;
      ctx.globalAlpha = 0.65;
      for (const hipPt of [addr.lead_hip, addr.trail_hip]) {
        if (!hipPt) continue;
        ctx.beginPath();
        ctx.moveTo(hipPt.x, Math.max(0, addr.head.y - addr.scale_px * 0.3));
        ctx.lineTo(hipPt.x, h);
        ctx.stroke();
      }
    } else {
      // Down-the-line: Tush line (vertical tangent behind address hip)
      const tushMetric = metricsById.get("tush_drift");
      ctx.strokeStyle = tushMetric?.status ? statusColor(tushMetric.status) : COLORS.guide;
      ctx.globalAlpha = 0.85;
      const tushX = addr.hip.x - addr.facing_x * addr.scale_px * 0.14;
      ctx.beginPath();
      ctx.moveTo(tushX, Math.max(0, addr.head.y - 20));
      ctx.lineTo(tushX, h);
      ctx.stroke();

      // Head height horizontal line
      const hhMetric = metricsById.get("head_height");
      ctx.strokeStyle = hhMetric?.status ? statusColor(hhMetric.status) : COLORS.guide;
      ctx.globalAlpha = 0.7;
      ctx.beginPath();
      ctx.moveTo(Math.max(0, addr.head.x - addr.scale_px * 0.55), addr.head.y);
      ctx.lineTo(Math.min(w, addr.head.x + addr.scale_px * 0.55), addr.head.y);
      ctx.stroke();
    }

    ctx.restore();
  }

  _drawTrail(ctx, w) {
    const n = this.trail.length;
    const baseW = Math.max(1.5, w / 300);
    ctx.save();
    ctx.lineCap = "round";
    for (let i = 1; i < n; i++) {
      const t = i / n;
      ctx.strokeStyle = COLORS.lead;
      ctx.globalAlpha = t * t * 0.85;
      ctx.lineWidth = baseW * (0.4 + 0.9 * t);
      ctx.beginPath();
      ctx.moveTo(this.trail[i - 1].x, this.trail[i - 1].y);
      ctx.lineTo(this.trail[i].x, this.trail[i].y);
      ctx.stroke();
    }
    ctx.restore();
  }

  _drawMetrics(ctx, w, overlay) {
    const metrics = overlay.metrics ?? [];
    if (!metrics.length) return;
    const fontSize = Math.max(11, Math.round(w / 56));
    const padX = Math.round(fontSize * 0.65);
    const padY = Math.round(fontSize * 0.42);
    const rowH = fontSize + padY * 2;
    const gap = Math.round(fontSize * 0.35);

    ctx.save();
    ctx.font = `600 ${fontSize}px ui-monospace, SFMono-Regular, Menlo, monospace`;
    ctx.textBaseline = "middle";

    let y = 10;
    const x = 10;
    for (const m of metrics.slice(0, 5)) {
      const deltaStr =
        typeof m.delta === "number"
          ? ` (${m.delta >= 0 ? "+" : ""}${m.delta.toFixed(1)}${m.unit})`
          : "";
      const valStr = `${m.value.toFixed(m.unit === "×" ? 2 : 1)}${m.unit}${deltaStr}`;
      const labelText = `${m.label}: `;
      const tw = ctx.measureText(labelText + valStr).width;
      const boxW = tw + padX * 2 + 8;

      ctx.fillStyle = "rgba(15, 17, 23, 0.72)";
      roundRect(ctx, x, y, boxW, rowH, 6);
      ctx.fill();

      // Status bar on left edge
      ctx.fillStyle = statusColor(m.status);
      roundRect(ctx, x, y, 4, rowH, 2);
      ctx.fill();

      const midY = y + rowH / 2 + 0.5;
      ctx.fillStyle = "#94a3b8";
      ctx.fillText(labelText, x + padX + 4, midY);
      const lw = ctx.measureText(labelText).width;
      ctx.fillStyle = "#f8fafc";
      ctx.fillText(valStr, x + padX + 4 + lw, midY);

      y += rowH + gap;
    }

    // Tiny inference badge in top-right corner
    if (overlay.pose?.inference_ms != null) {
      const badge = `${overlay.pose.backend} · ${overlay.pose.inference_ms.toFixed(1)} ms`;
      const bw = ctx.measureText(badge).width + padX * 2;
      ctx.fillStyle = "rgba(15, 17, 23, 0.68)";
      roundRect(ctx, w - bw - 10, 10, bw, rowH, 6);
      ctx.fill();
      ctx.fillStyle = "#94a3b8";
      ctx.fillText(badge, w - bw - 10 + padX, 10 + rowH / 2 + 0.5);
    }
    ctx.restore();
  }

  // --- Manual coach drawing tools (Line, 3-pt Angle, Circle) ---

  _canvasCoords(ev) {
    const rect = this.canvas.getBoundingClientRect();
    // Respect `object-fit: contain` letterboxing when computing canvas coordinates.
    const cw = this.canvas.width || 1;
    const ch = this.canvas.height || 1;
    const scale = Math.min(rect.width / cw, rect.height / ch);
    const drawW = cw * scale;
    const drawH = ch * scale;
    const ox = rect.left + (rect.width - drawW) / 2;
    const oy = rect.top + (rect.height - drawH) / 2;
    return {
      x: Math.max(0, Math.min(1, (ev.clientX - ox) / drawW)),
      y: Math.max(0, Math.min(1, (ev.clientY - oy) / drawH)),
    };
  }

  _bindPointer() {
    this.canvas.addEventListener("pointerdown", (ev) => {
      if (overlayConfig.tool === "off") return;
      ev.preventDefault();
      const pt = this._canvasCoords(ev);
      if (overlayConfig.tool === "angle") {
        this.anglePts.push(pt);
        if (this.anglePts.length === 3) {
          this.drawings.push({ type: "angle", pts: [...this.anglePts] });
          this.anglePts = [];
        }
        return;
      }
      this.canvas.setPointerCapture(ev.pointerId);
      this.draft = { type: overlayConfig.tool, a: pt, b: pt };
    });

    this.canvas.addEventListener("pointermove", (ev) => {
      if (!this.draft) return;
      this.draft.b = this._canvasCoords(ev);
    });

    const finish = () => {
      if (!this.draft) return;
      const dx = this.draft.b.x - this.draft.a.x;
      const dy = this.draft.b.y - this.draft.a.y;
      if (Math.hypot(dx, dy) > 0.01) {
        this.drawings.push(this.draft);
      }
      this.draft = null;
    };
    this.canvas.addEventListener("pointerup", finish);
    this.canvas.addEventListener("pointercancel", finish);
  }

  _drawManual(ctx, w, h) {
    const lw = Math.max(2, w / 320);
    const fontSize = Math.max(12, Math.round(w / 50));
    ctx.save();
    ctx.strokeStyle = COLORS.draw;
    ctx.fillStyle = COLORS.draw;
    ctx.lineWidth = lw;
    ctx.lineCap = "round";
    ctx.font = `600 ${fontSize}px ui-monospace, SFMono-Regular, Menlo, monospace`;

    const all = this.draft ? [...this.drawings, this.draft] : this.drawings;
    for (const s of all) {
      if (s.type === "line") {
        ctx.beginPath();
        ctx.moveTo(s.a.x * w, s.a.y * h);
        ctx.lineTo(s.b.x * w, s.b.y * h);
        ctx.stroke();
      } else if (s.type === "circle") {
        const cx = s.a.x * w;
        const cy = s.a.y * h;
        const r = Math.hypot((s.b.x - s.a.x) * w, (s.b.y - s.a.y) * h);
        ctx.beginPath();
        ctx.arc(cx, cy, r, 0, Math.PI * 2);
        ctx.stroke();
      } else if (s.type === "angle") {
        const [p0, v, p2] = s.pts.map((p) => ({ x: p.x * w, y: p.y * h }));
        ctx.beginPath();
        ctx.moveTo(p0.x, p0.y);
        ctx.lineTo(v.x, v.y);
        ctx.lineTo(p2.x, p2.y);
        ctx.stroke();
        const ux = p0.x - v.x, uy = p0.y - v.y;
        const vx = p2.x - v.x, vy = p2.y - v.y;
        const denom = Math.hypot(ux, uy) * Math.hypot(vx, vy);
        if (denom > 1e-4) {
          const deg = Math.acos(Math.max(-1, Math.min(1, (ux * vx + uy * vy) / denom))) * (180 / Math.PI);
          ctx.fillText(`${deg.toFixed(1)}°`, v.x + 8, v.y - 8);
        }
      }
    }

    // In-progress 3-point angle dots
    for (const p of this.anglePts) {
      ctx.beginPath();
      ctx.arc(p.x * w, p.y * h, 4, 0, Math.PI * 2);
      ctx.fill();
    }
    ctx.restore();
  }
}

function roundRect(ctx, x, y, w, h, r) {
  ctx.beginPath();
  ctx.moveTo(x + r, y);
  ctx.arcTo(x + w, y, x + w, y + h, r);
  ctx.arcTo(x + w, y + h, x, y + h, r);
  ctx.arcTo(x, y + h, x, y, r);
  ctx.arcTo(x, y, x + w, y, r);
  ctx.closePath();
}
