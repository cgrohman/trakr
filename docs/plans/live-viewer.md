# Plan: live viewer

Camera support in trakr itself: see both cameras live, assign their roles, adjust
them, and drive all of it over the API. No separate scripts. This is the first
slice of [pose-detection.md](pose-detection.md); pose is drawn on top of it later.

## What it does

- Lists connected cameras, starts and stops each one, shows both side by side.
- Roles (`face_on`, `down_the_line`) are a setting. Giving a role to one camera
  hands the other camera the role it replaced, so swapping is one call.
- Exposure, gain, focus and other controls come from the camera itself.
- Remembers roles, modes and controls between runs.
- **A camera only turns on when asked.** Never at launch.

## Design

```
V4L2 -> capture thread (one per camera) -> newest frame -> JPEG -> WebSocket -> viewer
                     |                                         \-> snapshot -> agent
                     +-> counters (fps, missed) -> GET /v1/cameras
```

- New crate `trakr-capture`: `CameraSource` (V4L2, simulated), PS4 eye crop, JPEG.
  Linux only; elsewhere it builds and reports no cameras.
- Capture runs on its own threads and never touches the simulator link.
- The newest frame replaces the last one. A slow viewer skips frames; it never
  falls behind. The viewer acknowledges each frame, and at most two are in flight.
- The C920 already sends JPEG, so its frames pass through untouched. PS4 frames are
  cropped to one eye and encoded only when someone is watching.
- The daemon also serves the viewer page at `/`, so it opens in any local browser
  (and an agent can look at the same page), as well as in the desktop app.
- A simulated camera allows tests without hardware.

## API

| Method | Path | Purpose |
|---|---|---|
| GET | `/v1/cameras` | Cameras with state, role, modes, controls, live stats |
| GET | `/v1/cameras/{id}` | One camera |
| PATCH | `/v1/cameras/{id}` | Set `role`, `mode`, `controls` |
| POST | `/v1/cameras/{id}/start` | Returns once a frame has arrived, or with the reason it failed |
| POST | `/v1/cameras/{id}/stop` | Returns once the camera is released |
| GET | `/v1/cameras/{id}/snapshot` | Current frame as JPEG |
| GET | `/v1/cameras/{id}/stream` | WebSocket live video |

## Done when

1. Both cameras run in the viewer with no missed frames at 120 and 30 fps.
2. Unplugging a camera shows an error there and nothing else breaks.
3. Starting, swapping, adjusting and looking at a camera all work from an agent
   using only the skill and API.
4. Existing tests still pass, and the simulator link behaves as before.

## Status

Built. Verified: both real cameras together (PS4 at 120 fps and C920 at 30 fps,
no missed frames, zero kernel USB errors across repeated start/mode-switch/stop
cycles and SIGINT/SIGTERM shutdowns); two simulated cameras side by side; swap,
start, stop, unplug, and refusal of other websites. Still to verify: the desktop
app window and a lit room.

## Not in this slice

Recording, pose, two-camera calibration, and loading PS4 firmware from Rust (the
systemd unit does that; trakr explains what to do if it did not run).
