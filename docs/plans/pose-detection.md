# Plan: swing capture and pose detection

Status, 2026-12-31: the live viewer and live pose with one-view metrics are built
(milestone 2), ahead of milestones 0 and 1. Not started: recording and replay, the
10 test swings per arrangement, event detection, pro comparison, and turn. So pose
accuracy on real swings is still unknown. Written 2026-12-29 against `8e4459d`.

## Goal

One trakr app that (1) bridges the launch monitor to simulators, as today,
(2) records each swing with its pose data and shot, and (3) shows live body
angles next to professional reference values.

Scope: two cameras, Linux only, one local user. Existing Windows support for the
launch monitor bridge stays as it is; it just won't have camera features.

## What we know

| Fact | Basis |
|---|---|
| PS4 camera streams both eyes at 640x400/120 fps, 1280x800/60 fps, 320x192/240 fps | Measured on this PC |
| 26-keypoint RTMPose-m (body + feet), both eyes: 5.8 ms on the GTX 1070 | Measured, random input, inference only |
| Same model on the CPU (i7-8700K, 6 threads): 17 ms for both eyes, 9.5 ms for one | Measured |
| GPU needs old libraries: ONNX Runtime 1.22 + cuDNN 9.8 works, cuDNN 9.29 fails on this card | Measured |
| `ort` (Rust) defaults to ONNX Runtime 1.32 but has `load-dynamic` and optional API levels | Its Cargo.toml; loading 1.22 from Rust is untested |
| Webcam is a Logitech C920 (USB 2.0): 30 fps maximum in every mode, up to 1080p MJPEG | Listed by the camera |
| Both cameras together, 8 s: PS4 120.1 fps at 1748x408, C920 30.0 fps at 720p, no missed frames, both on the monotonic clock | Measured |
| C920 auto exposure in the dark fell to 16 fps; manual exposure held 30 fps | Measured |
| C920 accepts manual exposure and focus lock | Settings accepted; effect in good light not checked |
| PS4 camera has no working manual exposure through Linux's standard controls: only modes 0 and 2 are offered, and `exposure_time_absolute` is refused in both. Its sensor registers may be another way in | Measured |
| Webcam first, then PS4: both run at full rate. PS4 first: Linux refuses the webcam at every resolution (USB bandwidth), so trakr pauses the PS4 camera while a webcam starts | 5 of 5 starts and 8 of 8 refusals on ports 1-8 and 2-4 |
| Closing the webcam while the PS4 camera streams leaves it running, and it then locked up until replugged. trakr now pauses the PS4 camera for that too, and turns cameras off in order when it quits | Refused release seen 7 of 7 times, followed by a lockup; verified fixed on the real pair across repeated start/mode-switch/stop cycles and SIGINT/SIGTERM shutdowns (0 kernel warnings) |

Pose model input, measured on 300 full-body people from COCO val2017 (still photos,
not swings), tracking from the previous pose as live video does. Wrist error is a
share of body height:

| Input | Wrist error | Mean OKS |
|---|---|---|
| BGR, 1.35 tracking margin (as first built) | 2.13% | 0.934 |
| RGB, 1.35 | 1.80% | 0.939 |
| RGB, 1.1 (now) | 1.69% | 0.945 |

Not yet known: pose accuracy on real swings from this camera and motion blur at
garage light levels.

## Cameras

One camera faces the golfer, the other looks down the target line. **Either camera
can take either role**: role is a setting, not code.

Default: **PS4 face-on, webcam down the line.** Face-on is where hands and arms
cross the image fastest and where impact and tempo are read, so it should get the
120 fps camera. Down the line is mostly posture, which tolerates a slower webcam.
Milestone 0 records both arrangements before we settle.

The C920 tops out at 30 fps: fine for posture, but only about 8 frames in a 0.25 s
downswing, so turn is measured well at address and the top and only roughly near
impact. Always set manual exposure, `exposure_dynamic_framerate=0` and fixed focus.
A 60+ fps webcam is a later upgrade if impact turn matters.

### Why two views fix turn

The PS4 lenses are close together (about 8 cm; unconfirmed). At 2.5 m a one-pixel
error is roughly 20 degrees of shoulder turn at 1280x800, or 36 at 640x400. With
views about 90 degrees apart, depth in one view is sideways position in the other,
and the same error is roughly 1 to 2 degrees. This is geometry, not a measured result.

What will limit it instead:
- **Hidden joints.** Down the line, one shoulder and hip are often behind the body
  and the model guesses. Weight joints by confidence; show no value when too low.
- **Timing.** The cameras are not synchronised. At an assumed 700 degrees/s of
  torso rotation, 5 ms of mismatch is about 3.5 degrees and 16 ms about 11. The top
  of the swing is slow and forgiving; impact is not.
- **Joint definitions.** Our "shoulder" is a model keypoint, not a lab marker.

### Timing and calibration

- Timestamp frames with the kernel's monotonic capture time, and interpolate joint
  positions from the faster camera to the slower camera's times.
- Measure the fixed delay between cameras with an event both can see (a light
  flash or clap), then store it per camera mode.
- Calibrate each lens once with a printed board. Calibrate relative position with
  the board visible to both, and **redo it whenever a camera moves or swaps role**.
- Detect a moved camera from the static background and warn; do not show stale turn.

### Metrics by view

- **Face-on only:** shoulder and hip tilt, lead arm bend, head movement, hip sway,
  stance width, tempo.
- **Down the line only:** spine angle, hip hinge, knee flex, posture loss.
- **Both, calibrated:** shoulder turn, hip turn, X-factor, 3D joint angles.

If one camera is missing, the other view keeps working and two-view metrics are
hidden. Club tracking is out of scope for the first version.

## Reference data

| Source | What it gives | Terms | Use |
|---|---|---|---|
| Meister et al. 2011 | 3D averages for 10 professionals | Published paper; cite it | First benchmark for turn |
| GolfDB | 1,400 clips, 248 PGA/LPGA/Champions players, 8 labelled events, face-on and down-the-line | Repo is CC BY-NC 4.0; footage is from YouTube | Run our own model over both views to get pro ranges per event |
| CaddieSet | 1,757 shots, 8 golfers, joint features **with ball data** | MIT | Link body metrics to ball flight; mixed skill, not a pro reference |
| GolfPose | Golf-specific 2D/3D and club models, 3D motion capture | Email for the data; no redistribution; trained models allowed | Fallback if hidden joints spoil the two-view result |

Meister, hard swings (mean ± SD): peak X-factor 56 ± 4, X-factor at impact
33 ± 6, peak upper-torso turn 99 ± 6, peak pelvis turn 46 ± 6 degrees.

Rules:
- Pros and user go through the **same model and metric code**, so model bias
  largely cancels. Compare like with like: view, club type and handedness.
- Keep GolfDB footage and ranges on this PC; do not commit them to the public repo.
- GolfDB clips are single-view, so they give pro ranges for one-view metrics only.
  Pro turn and X-factor come from Meister's published figures.
- Show ranges, not one "correct" number. Pros vary.

## Architecture

```
PS4 camera -+
            +-> trakr-capture -> ring buffers ----> recorder -> swings/<id>/
webcam -----+       |                                 ^
                    v (latest frame only)             | shot / motion trigger
              trakr-pose -> trakr-swing -> daemon API + WebSocket -> desktop UI
SkyTrak -> trakr-skytrak -> event bus ---------^----> simulator (unchanged)
```

| Crate | Responsibility |
|---|---|
| `trakr-capture` (new) | `CameraSource` trait, V4L2 capture for PS4 (firmware, eye split) and any webcam, roles, timestamps, file replay |
| `trakr-pose` (new) | `PoseEstimator` trait, `ort` backend, crop tracking, smoothing |
| `trakr-swing` (new) | Pure maths, no I/O: two-view fusion, angles, event detection, tempo, comparison |
| `trakr-daemon` | Owns the camera session and swing store; new endpoints |
| `trakr-ui` | Live view, swing library, comparison |

Decisions:
- **Dedicated threads** for capture and inference, not the async runtime.
- **Live view drops old frames; the recorder never does.** After a swing, every
  recorded frame is processed again at full quality.
- **Camera failures never touch the simulator link.** Separate session and
  channels. Pose frames do not go on the existing event bus, where volume could
  push out shots; only `swing_recorded` does.
- **WebSocket for live video and pose**; SSE stays for events.
- **Link swings to shots** by monotonic time. Trigger on `ShotStarted`/`Shot`,
  with motion detection when no launch monitor is connected.
- **Camera code is Linux-only**, behind a cargo feature, so the existing Windows
  CI and builds are unaffected.
- **GPU, then CPU fallback.** Pinned runtime files in trakr's data folder with
  checksums. Live pose uses one PS4 eye plus the webcam: two images, the same load
  as the 5.8 ms benchmark. On CPU, alternate the views.

Live delay target: under 50 ms from capture to screen at 640x400/120 fps.

Storage per swing: one video per camera, calibration used, `pose.json`, `metrics.json`, linked shot, player, club,
and model version (so old swings can be reprocessed). Local only.

API sketch: `GET /v1/cameras`, `POST|DELETE /v1/camera/session`,
`GET /v1/camera/live` (WebSocket), `GET /v1/swings`, `GET|DELETE /v1/swings/{id}`,
`GET /v1/swings/{id}/compare`, `GET /v1/references`.

## Milestones

**0. Prove the risky parts.** Build the [live viewer](live-viewer.md) into trakr
first and test through it, no separate scripts. Then record 10 real swings in each
arrangement. Check blur, exposure, keypoint quality, hidden joints, timing between
cameras, and that Rust `ort` runs on the GTX 1070.
*Done when:* joints track through impact on at least 8 of 10 swings and the
arrangement is chosen, or we know what lighting or webcam change is needed.

**1. Capture and record.** `trakr-capture` with both cameras, swing store, CLI.
*Done when:* 20 swings in a row save from both cameras with no dropped frames
while the simulator link stays up.

**2. Live pose.** `trakr-pose`, WebSocket, both views side by side with
skeletons and one-view angles.
*Done when:* measured delay is under 50 ms.

**3. Swing analysis.** Event detection, tempo, metrics, slow-motion replay, shot
link. *Done when:* detected events are within 2 frames of hand labels on our swings.

**4. Pro comparison.** Offline tool to process GolfDB; ranges per event, view and
club; side-by-side view. *Done when:* a pro clip held out of the ranges scores
sensibly.

**5. Turn and X-factor.** Calibration flow, time alignment, two-view fusion.
*Done when:* a board or stick turned to known angles reads within 5 degrees, and
the UI shows that measured error. Can move ahead of 4 if turn matters more.

Testing: `trakr-swing` gets unit tests on synthetic skeletons; everything else
runs from recorded clips through the replay source, so CI needs no camera or GPU.

## Decisions

- Two cameras, roles swappable; PS4 face-on is the starting default.
- Linux only for camera features; personal, local use.

Open: whether the space allows both [camera positions](../simulator-area.md).
The face-on camera needs 2.3 m to the golfer, the webcam 2.85 m.

## Sources

- Meister et al., Rotational Biomechanics of the Elite Golf Swing: https://people.stfx.ca/smackenz/Courses/DirectedStudy/Articles/Meister%20-%20Rotational%20Biomechanics%20of%20the%20Elite%20Golf%20Swing.pdf
- GolfDB: https://github.com/wmcnally/golfdb and https://arxiv.org/abs/1903.06528
- CaddieSet: https://github.com/damilab/CaddieSet
- GolfPose: https://github.com/MingHanLee/GolfPose
- RTMPose (Apache-2.0): https://github.com/open-mmlab/mmpose
- ort: https://github.com/pykeio/ort
