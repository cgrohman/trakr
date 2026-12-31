---
name: trakr
description: Drive the trakr golf app through its local API - swing cameras (start, stop, look, swap views, adjust exposure), launch monitor sessions, test shots, players and clubs. Use when asked to check, set up, control or troubleshoot trakr, its cameras, the SkyTrak, or shots.
---

# trakr

The trakr daemon serves everything at `http://127.0.0.1:7011`. The desktop app and
the `trakr` command are thin clients of the same API, so use whichever is handy.
Full contract: `GET /v1/openapi.json`. Read the part you need from there, not from
memory.

## How to work

1. **Look first.** `GET /v1/health`, then `GET /v1/cameras` or `GET /v1/session`.
   No answer means the daemon is not running: open the trakr app, or `trakr serve`.
2. **Act.**
3. **Verify.** Camera calls return the resulting camera; read `state` and `problem`.
   Session commands only return `202 accepted`, so read `GET /v1/session` after.

Every error is `{"error": "<stable code>", "help": "<what to do>"}`. Follow `help`.

## Ask before

- **Turning on a camera.** It films a room people are in. A request to see, check
  the picture, or set up a camera is permission; anything vaguer is not. If you
  turned one on only to check something, turn it off again.
- **Arming the launch monitor** (it fires lasers), or **firing a test shot** while a
  simulator is connected (it plays a real stroke in the round).
- **Deleting a player.**

Snapshots show people and their home. Keep them local and delete them when done.

## Cameras

```sh
API=http://127.0.0.1:7011/v1
curl -s $API/cameras
curl -s -X POST $API/cameras/ps4/start
curl -s $API/cameras/ps4/snapshot -o "$SCRATCH/ps4.jpg"    # then open the image
curl -s $API/cameras/ps4                                    # modes and controls
curl -s -X PATCH $API/cameras/ps4 -H 'content-type: application/json' -d '{"role":"face_on"}'
curl -s -X POST $API/cameras/ps4/stop
```

- Roles are `face_on` and `down_the_line`. Taking a role swaps the two cameras.
- Cameras can start in any order. Starting or stopping a webcam, or
  changing its mode, while the PS4 camera is on briefly pauses the PS4 camera.
- Dark or blurred swings: with `auto_exposure` manual, a shorter
  `exposure_time_absolute` freezes motion but needs more light or `gain`. Read the
  camera's own `controls` for names, ranges and menu values. `active: false` means
  an automatic setting is overriding that control.
- Healthy: `stats.fps` close to `mode.fps`, and `missed` not growing.

| Code | Meaning |
|---|---|
| `needs_firmware` | The PS4 camera needs its firmware loaded; `help` says how |
| `usb_bandwidth` | Stop the other cameras, including in other programs, and try again |
| `camera_not_responding`, `no_frames` | Someone has to unplug it and plug it back in |
| `camera_busy` | Another program has it open |

The user sees the same cameras at `http://127.0.0.1:7011/#cameras`.

## Launch monitor

`GET /v1/devices` finds one, `POST /v1/session` connects, `POST /v1/session/arm`
readies it, `GET /v1/events` streams what happens. To practise without hardware,
connect with `{"kind":"simulated"}` and use `POST /v1/session/shot`. If a session
stays at `(connecting)`, the connection failed: `DELETE /v1/session` and retry.
