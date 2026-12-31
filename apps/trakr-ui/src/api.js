// Plain fetch() against the documented HTTP API, the same as the CLI or an
// agent. In the desktop app the page is not served by the daemon, so it needs
// the address; in a browser it is, so the page's own address is right.
const servedByDaemon = location.protocol === "http:" && location.hostname !== "tauri.localhost";
export const API = servedByDaemon ? location.origin : "http://127.0.0.1:7011";

export async function api(path, opts = {}) {
  const res = await fetch(`${API}${path}`, {
    headers: opts.body ? { "content-type": "application/json" } : undefined,
    ...opts,
  });
  let body = null;
  try {
    body = await res.json();
  } catch {
    /* no body */
  }
  return { ok: res.ok, status: res.status, body };
}
