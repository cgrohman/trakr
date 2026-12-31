# Plan: an API an agent can drive

Audit of `8e4459d`, then the changes.

## Already good

Daemon is the single source of truth; UI and CLI are thin clients. Stable error
codes with a `help` text. Idempotent connect and disconnect. Every route is in the
OpenAPI file. A simulated launch monitor for practice.

## Gaps

| # | Gap | Effect |
|---|---|---|
| 1 | Any website open in a browser on this PC can call the API (CORS allows every origin, and origins are not checked) | Could fire shots today; would expose camera video |
| 2 | Commands return `202 accepted`, not the result | Agent must guess when to poll, and cannot tell "refused" from "not yet" |
| 3 | If connecting fails, the session stays as "(connecting)" and blocks new ones | Agent is stuck until it thinks to `DELETE` |
| 4 | Malformed JSON and unknown routes do not use the documented error format | Breaks the stated contract |
| 5 | OpenAPI is hand-written: no operation ids, no shared schemas, most success bodies missing | No reliable generated client; can drift silently |
| 6 | Events have no ids and no replay, and a slow reader loses events without notice | A missed shot is invisible |
| 7 | Only the last shot is kept | "How were my last ten?" cannot be answered |
| 8 | Whether the simulator is connected is not exposed | Agent cannot verify the thing trakr is for |
| 9 | Only `trakr events` has `--json` | Scripts must parse display text |
| 10 | No skill | Every agent starts from zero |

## Changes

**Phase 1, with the live viewer (built).** Gaps 1, 4, 10, and a drift test for 5.
- Only trakr's own pages may call from a browser. CLI, curl and agents, which send
  no origin, are unaffected. Requests addressed to unknown domain names are refused.
- All errors use the documented format.
- Camera endpoints are the model: they return the resulting state, not "accepted".
- `.claude/skills/trakr/SKILL.md`, and `trakr camera ...` commands with `--json`.

**Phase 2, state an agent can trust.** Gaps 2, 3, 6, 7, 8.
- `GET /v1/state`: session, simulator link, cameras and settings in one call.
- Session commands wait briefly and return the new state, or a clear timeout.
- Failed connections end the session and record why.
- Numbered events, replay with `Last-Event-ID`, explicit notice when some are lost.
- `GET /v1/shots`: stored history with filters.

**Phase 3, typed contract.** Gaps 5, 9.
- Request and response types in Rust generate the OpenAPI file.
- `--json` on every command.

Changes add to `/v1` where possible. The exception is phase 2 session commands
returning state instead of `202`; the UI and CLI change with them.

## Skill rules

The skill teaches the workflow and where to look, not a copy of the spec: check
state first, act, verify from the response. It must not start a camera, arm the
launch monitor or delete a player unless the user asked for that.
