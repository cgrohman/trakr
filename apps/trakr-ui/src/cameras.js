// Live camera viewer. State comes from GET /v1/cameras and `camera` events;
// video comes from each camera's WebSocket. See docs/api.md.
import { API, api } from "./api.js";
import { TileOverlay, overlayConfig } from "./overlay.js";

const VIEWS = [
  { role: "face_on", title: "Face-on" },
  { role: "down_the_line", title: "Down the line" },
];
// The controls worth having in reach; the API offers all of them.
const CONTROLS = {
  auto_exposure: "Exposure",
  exposure_time_absolute: "Exposure time",
  gain: "Gain",
  brightness: "Brightness",
  focus_automatic_continuous: "Auto focus",
  focus_absolute: "Focus",
};

const $ = (id) => document.getElementById(id);
const make = (tag, props = {}, ...children) => {
  const node = Object.assign(document.createElement(tag), props);
  node.append(...children);
  return node;
};

let cameras = [];
let poseState = { enabled: false, available: false, backend: "unavailable", model: "none", help: null };
const tiles = new Map(); // role -> Tile
const pending = new Set(); // camera ids with a request in progress

// --- Video ---------------------------------------------------------------

class Video {
  constructor(canvas, overlay, onDelay, onPose) {
    this.canvas = canvas;
    this.context = canvas.getContext("2d");
    this.overlay = overlay;
    this.onDelay = onDelay;
    this.onPose = onPose;
    this.id = null;
    this.socket = null;
  }

  show(id) {
    if (this.id === id && this.socket?.readyState <= WebSocket.OPEN) return;
    this.hide();
    this.id = id;
    const url = `${API.replace(/^http/, "ws")}/v1/cameras/${encodeURIComponent(id)}/stream`;
    const socket = new WebSocket(url);
    socket.binaryType = "arraybuffer";
    // A reply per frame is what lets the daemon skip frames when we are slow.
    socket.onmessage = async (ev) => {
      try {
        await this.draw(ev.data, socket);
      } catch (e) {
        console.warn("skipped a camera frame", e);
      }
      if (socket.readyState === WebSocket.OPEN) socket.send("shown");
    };
    this.socket = socket;
  }

  async draw(data, socket) {
    const arrived = performance.now();
    const headerLength = new DataView(data).getUint32(0, true);
    const info = JSON.parse(new TextDecoder().decode(new Uint8Array(data, 4, headerLength)));
    const jpeg = new Blob([new Uint8Array(data, 4 + headerLength)], { type: "image/jpeg" });
    const image = await createImageBitmap(jpeg);
    if (socket === this.socket) {
      if (this.canvas.width !== info.width || this.canvas.height !== info.height) {
        this.canvas.width = info.width;
        this.canvas.height = info.height;
      }
      this.context.drawImage(image, 0, 0);
      this.overlay.draw(this.context, info.pose ?? null);
      this.onDelay(info.age_ms + performance.now() - arrived);
      // No pose means nobody in view, which leaves a locked address as it was.
      if (info.pose) this.onPose(info.pose);
    }
    image.close();
  }

  hide() {
    const socket = this.socket;
    this.socket = null;
    this.id = null;
    this.overlay.clearTrail();
    this.onPose(null);
    socket?.close();
  }
}

// --- One view --------------------------------------------------------------

class Tile {
  constructor({ role, title }) {
    this.role = role;
    this.camera = null;
    this.settingsKey = null;
    this.delays = [];

    this.picker = make("select", { ariaLabel: `Camera for ${title}` });
    this.picker.onchange = () => assign(this.role, this.picker.value, this.camera?.id);
    this.toggle = make("button");
    this.toggle.onclick = () =>
      this.camera && act(this.camera.id, this.camera.state === "streaming" ? "stop" : "start");
    this.addressLocked = false;
    this.btnAddress = make("button", {
      textContent: "Lock address",
      title: "Capture current posture as address reference (shortcut: A)",
      className: "hidden",
    });
    this.btnAddress.onclick = () => this.toggleAddress();
    this.canvas = make("canvas", { width: 640, height: 400 });
    this.overlay = new TileOverlay(this.canvas);
    this.message = make("div", { className: "camera-message" });
    this.stats = make("div", { className: "camera-stats" });
    this.settings = make("div", { className: "camera-settings" });
    this.details = make("details", {}, make("summary", { textContent: "Camera settings" }), this.settings);
    this.details.ontoggle = () => this.loadSettings();
    this.settingsError = make("div", { className: "camera-error" });

    this.root = make(
      "section",
      { className: "panel camera-tile" },
      make(
        "div",
        { className: "panel-head" },
        make("h2", { textContent: title }),
        make("div", { className: "controls" }, this.picker, this.btnAddress, this.toggle),
      ),
      make("div", { className: "camera-frame" }, this.canvas, this.message),
      this.stats,
      this.details,
    );
    this.root.dataset.role = role;
    this.video = new Video(
      this.canvas,
      this.overlay,
      (ms) => {
        this.delays.push(ms);
        if (this.delays.length > 30) this.delays.shift();
      },
      (pose) => {
        const locked = !!pose?.address;
        if (locked !== this.addressLocked) {
          this.addressLocked = locked;
          this.updateAddressButton();
        }
        // The launch monitor can change it too.
        if (pose && pose.handedness !== poseState.handedness) {
          poseState.handedness = pose.handedness;
          renderPoseBar();
        }
      },
    );
  }

  render() {
    this.camera = cameras.find((c) => c.role === this.role) ?? null;
    const c = this.camera;
    const on = c?.state === "streaming";
    const busy = c && (pending.has(c.id) || c.state === "starting");

    if (document.activeElement !== this.picker) {
      this.picker.replaceChildren(
        make("option", { value: "", textContent: "No camera" }),
        ...cameras.map((o) => make("option", { value: o.id, textContent: o.name })),
      );
      this.picker.value = c?.id ?? "";
    }
    this.toggle.textContent = busy ? "Working…" : on ? "Stop" : "Start";
    this.toggle.className = on ? "" : "primary";
    this.toggle.disabled = !c || busy || c.state === "disconnected" || c.state === "blocked";
    this.root.dataset.state = c?.state ?? "none";

    this.updateAddressButton();
    if (on && !document.hidden && viewerOpen()) this.video.show(c.id);
    else this.video.hide();

    this.canvas.classList.toggle("hidden", !on);
    this.message.classList.toggle("hidden", on);
    this.message.textContent = !c
      ? "Choose a camera for this view."
      : c.problem
        ? c.problem.help
        : { stopped: "Camera is off.", starting: "Starting…", disconnected: "Not plugged in." }[c.state] ?? c.state;
    this.message.classList.toggle("camera-error", !!c?.problem);

    if (on) {
      const delay = this.delays.reduce((a, b) => a + b, 0) / (this.delays.length || 1);
      const { width, height } = c.mode;
      this.stats.textContent =
        `${width}×${height} · ${Math.round(c.stats.fps)} of ${c.mode.fps} fps · ` +
        `${c.stats.missed} missed · ${Math.round(delay)} ms delay`;
    } else {
      this.stats.textContent = "";
      this.delays = [];
    }
    this.details.classList.toggle("hidden", !c || c.state === "disconnected" || c.state === "blocked");
    if (this.settingsKey !== c?.id) {
      this.settingsKey = c?.id;
      this.loadSettings();
    }
  }

  updateAddressButton() {
    const canLock = this.camera?.state === "streaming" && poseState.enabled;
    this.btnAddress.classList.toggle("hidden", !canLock);
    this.btnAddress.textContent = this.addressLocked ? "Clear address" : "Lock address";
  }

  async toggleAddress() {
    if (!this.camera) return;
    const method = this.addressLocked ? "DELETE" : "POST";
    const { ok, body } = await api(`/v1/cameras/${encodeURIComponent(this.camera.id)}/address`, { method });
    if (ok) {
      this.addressLocked = !!body?.address;
      this.updateAddressButton();
    } else if (body?.help) {
      this.settingsError.textContent = body.help;
    }
  }

  async loadSettings() {
    if (!this.details.open || !this.camera) return;
    const id = this.camera.id;
    const { ok, body } = await api(`/v1/cameras/${encodeURIComponent(id)}`);
    if (ok && id === this.camera?.id) this.renderSettings(body);
  }

  async change(patch) {
    const { ok, body } = await api(`/v1/cameras/${encodeURIComponent(this.camera.id)}`, {
      method: "PATCH",
      body: JSON.stringify(patch),
    });
    this.settingsError.textContent = ok ? "" : (body?.help ?? "That setting was not accepted.");
    // Refresh on failure too, so the page shows what the camera really has.
    await this.loadSettings();
    refreshCameras();
  }

  renderSettings(camera) {
    const row = (label, input) => make("label", { className: "settings-row" }, make("span", { textContent: label }), input);
    const mode = make("select");
    for (const m of camera.modes ?? []) {
      const text = `${m.width}×${m.height} at ${m.fps} fps`;
      mode.append(make("option", { value: JSON.stringify(m), textContent: text }));
    }
    mode.value = JSON.stringify(camera.mode);
    mode.onchange = () => this.change({ mode: JSON.parse(mode.value) });

    const rows = [row("Video", mode)];
    for (const c of camera.controls ?? []) {
      if (!CONTROLS[c.name]) continue;
      const set = (value) => this.change({ controls: { [c.name]: value } });
      let input;
      if (c.kind === "boolean") {
        input = make("input", { type: "checkbox", checked: !!c.value });
        input.onchange = () => set(input.checked);
      } else if (c.kind === "menu") {
        input = make("select", {}, ...c.options.map((o) => make("option", { value: o.value, textContent: o.label })));
        input.value = c.value;
        input.onchange = () => set(Number(input.value));
      } else {
        input = make("input", { type: "range", min: c.min, max: c.max, step: c.step, value: c.value, title: c.value });
        input.onchange = () => set(Number(input.value));
      }
      input.disabled = !c.active;
      rows.push(row(CONTROLS[c.name], input));
    }
    this.settings.replaceChildren(...rows, this.settingsError);
  }
}

// --- Actions -----------------------------------------------------------------

async function act(id, action) {
  pending.add(id);
  render();
  await api(`/v1/cameras/${encodeURIComponent(id)}/${action}`, { method: "POST" }).catch(() => {});
  pending.delete(id);
  await refreshCameras();
}

async function assign(role, id, previousId) {
  const [target, patch] = id ? [id, { role }] : [previousId, { role: null }];
  if (target) {
    await api(`/v1/cameras/${encodeURIComponent(target)}`, { method: "PATCH", body: JSON.stringify(patch) });
  }
  document.activeElement?.blur();
  await refreshCameras();
}

const inView = () => cameras.filter((c) => c.role);
const viewerOpen = () => !$("view-cameras").classList.contains("hidden");

function render() {
  for (const tile of tiles.values()) tile.render();
  const usable = inView().filter((c) => !["disconnected", "blocked"].includes(c.state));
  $("btn-cameras-start").disabled = !usable.some((c) => c.state !== "streaming");
  $("btn-cameras-stop").disabled = !usable.some((c) => c.state === "streaming");
  $("btn-cameras-swap").disabled = inView().length === 0;
  // Visible from every page: a camera that is on should never be a surprise.
  const on = cameras.filter((c) => c.state === "streaming").length;
  $("camera-indicator").classList.toggle("hidden", on === 0);
  $("camera-indicator").textContent = on === 1 ? "1 camera on" : `${on} cameras on`;
}

export async function refreshCameras() {
  try {
    const { ok, body } = await api("/v1/cameras");
    if (ok) cameras = body.cameras;
  } catch {
    return; // The header already says the daemon is unreachable.
  }
  render();
}

// --- Pages -------------------------------------------------------------------

function showPage() {
  const page = location.hash === "#cameras" ? "cameras" : "monitor";
  for (const name of ["monitor", "cameras"]) {
    $(`view-${name}`).classList.toggle("hidden", name !== page);
    $(`tab-${name}`).setAttribute("aria-current", name === page ? "page" : "false");
  }
  render();
  refreshPose(); // The golfer's hand may have been changed on the other page.
}

for (const view of VIEWS) {
  const tile = new Tile(view);
  tiles.set(view.role, tile);
  $("camera-tiles").append(tile.root);
}
$("btn-cameras-start").onclick = async () => {
  // Webcams first: the daemon has to pause a running PS4 camera to start one.
  const off = inView().filter((c) => c.state !== "streaming");
  off.sort((a, b) => (a.kind === "ps4") - (b.kind === "ps4"));
  for (const c of off) await act(c.id, "start");
};
$("btn-cameras-stop").onclick = async () => {
  // The other way round, for the same reason.
  const on = inView().filter((c) => c.state === "streaming");
  on.sort((a, b) => (b.kind === "ps4") - (a.kind === "ps4"));
  for (const c of on) await act(c.id, "stop");
};
$("btn-cameras-swap").onclick = async () => {
  // Taking the other view's role hands this one's role over in the same step.
  const camera = inView()[0];
  await assign(camera.role === "face_on" ? "down_the_line" : "face_on", camera.id);
};
$("camera-indicator").onclick = () => (location.hash = "#cameras");
window.addEventListener("hashchange", showPage);
document.addEventListener("visibilitychange", render);

async function refreshPose() {
  try {
    const { ok, body } = await api("/v1/pose");
    if (ok) poseState = body;
  } catch {
    return;
  }
  renderPoseBar();
}

function renderPoseBar() {
  const btn = $("btn-pose-toggle");
  const badge = $("pose-badge");
  if (!btn || !badge) return;
  btn.disabled = !poseState.available;
  btn.textContent = poseState.enabled ? "Pose: On" : "Pose: Off";
  btn.classList.toggle("primary", poseState.enabled);
  btn.title = poseState.help ?? `Live Halpe26 pose (${poseState.model})`;
  badge.textContent = poseState.available
    ? `${poseState.backend} · ${poseState.model}`
    : "pose unavailable";
  badge.title = poseState.help ?? "";
  $("pose-hand").value = poseState.handedness ?? "right";
  for (const tile of tiles.values()) tile.updateAddressButton();
}

$("btn-pose-toggle").onclick = async () => {
  const btn = $("btn-pose-toggle");
  btn.disabled = true;
  btn.textContent = poseState.enabled ? "Stopping pose…" : "Starting pose…";
  const { ok, body } = await api("/v1/pose", {
    method: "PATCH",
    body: JSON.stringify({ enabled: !poseState.enabled }),
  }).catch(() => ({ ok: false, body: null }));
  if (ok) poseState = body;
  else if (body?.help) alert(body.help);
  renderPoseBar();
};

$("pose-hand").onchange = async () => {
  const { ok, body } = await api("/v1/pose", {
    method: "PATCH",
    body: JSON.stringify({ handedness: $("pose-hand").value }),
  }).catch(() => ({ ok: false, body: null }));
  if (ok) poseState = body;
  renderPoseBar();
};

for (const [id, key] of [
  ["layer-skeleton", "skeleton"],
  ["layer-guides", "guides"],
  ["layer-trail", "trail"],
  ["layer-metrics", "metrics"],
]) {
  const box = $(id);
  box.checked = overlayConfig[key];
  box.onchange = () => (overlayConfig[key] = box.checked);
}

const drawTool = $("draw-tool");
drawTool.onchange = () => {
  overlayConfig.tool = drawTool.value;
  for (const tile of tiles.values()) {
    tile.canvas.classList.toggle("drawing", overlayConfig.tool !== "off");
  }
};
$("btn-draw-clear").onclick = () => {
  for (const tile of tiles.values()) tile.overlay.clearDrawings();
};

// Keyboard shortcut: press 'A' on the Cameras page to lock address on all streaming cameras.
window.addEventListener("keydown", (ev) => {
  if (ev.key.toLowerCase() !== "a" || ev.metaKey || ev.ctrlKey || ev.altKey) return;
  if (!viewerOpen() || !poseState.enabled) return;
  if (["INPUT", "SELECT", "TEXTAREA"].includes(document.activeElement?.tagName)) return;
  for (const tile of tiles.values()) {
    if (tile.camera?.state === "streaming") {
      api(`/v1/cameras/${encodeURIComponent(tile.camera.id)}/address`, { method: "POST" }).then(({ ok, body }) => {
        if (ok) {
          tile.addressLocked = !!body?.address;
          tile.updateAddressButton();
        }
      });
    }
  }
});

showPage();
refreshCameras();
setInterval(refreshCameras, 1000);

