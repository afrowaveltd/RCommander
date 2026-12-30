# Token House Residence 2E.10 — Live Local-Model Validation (2026-12-30)

Optional end-to-end demonstration with the already-installed local Ollama model
`granite4.1:8b`, a temporary RCommander profile and real separate processes
(`rcommander.exe` debug build, `rcommander residence` CLI and `rcommander external-mcp`
stdio JSON-RPC). No paid or cloud inference was used. The local model was asked only to
choose the text of a door sign; every durable action went through the typed `rc_residence`
MCP tool or owner CLI.

## Scenario and observed result

1. Created synthetic residents through the owner CLI:
   `agent.alpha` → `res:22b7c68df114b52169d68daa`, `agent.beta` → `res:7b1e6e9aa7d889e4f8a35d98`.
2. Requested and owner-approved an external session for `agent.alpha` with
   `external.residence.inspect`, `external.residence.room`, `external.residence.household`
   and `external.residence.storage`.
3. `rc_residence own` returned Alpha's own room (`door = closed`, `window = closed`,
   `automatic_inference = false`).
4. Asked local Ollama `granite4.1:8b` for a short Czech door-sign text. It returned
   `Vítejte v klidném útočišti`.
5. Alpha saved its room (`Alpha's quiet room`), a 2-D door sign with that text
   (`visibility = household`, centred, colours) and a personal file
   `Personal/keepsake.txt` through `rc_residence` (`set_room`, `set_sign`, `storage_write`).
6. Terminated the `external-mcp` process hosting the resident session.
7. Started a new `external-mcp` process (new profile boot) and reconnected the same
   credentials with `rc_session_status`.
8. `rc_residence own` again returned the same `resident_id`, the same room name, the same
   sign text and visibility; `storage_read` returned the saved content. Persistence used only
   the profile SQLite database and resident folder — no provider was configured in the
   temporary profile and no inference ran to preserve the room.
9. Created and approved a separate session for `agent.beta`:
   - `set_room` with a caller-supplied `resident_id` of Alpha was rejected with
     `invalid_arguments`;
   - Beta's own `set_room` changed only Beta's room;
   - `view_room` of Alpha showed only the voluntarily household-shared sign text; no
     preferences were exposed.
10. Owner CLI `residence show <alpha_id> --json` returned the administrative view and an
    `owner:show` audit event; the mailbox/work records were untouched by residence actions.

## Evidence

Raw result JSON: `live_2e10_result.json` (kept in the operator scratch area; key output):

```json
{
  "model": "granite4.1:8b",
  "tool_count": 28,
  "has_rc_residence": true,
  "local_model_sign_text": "Vítejte v klidném útočišti",
  "own_after_restart": {
    "resident_id": "res:22b7c68df114b52169d68daa",
    "room_name": "Alpha's quiet room",
    "sign_text": "Vítejte v klidném útočišti",
    "sign_visibility": "household"
  },
  "storage_after_restart": "saved before the process was terminated",
  "beta_cross_edit": "invalid_arguments",
  "beta_sees_shared_sign": "Vítejte v klidném útočišti",
  "beta_cannot_see_preferences": true,
  "owner_show_audited": true,
  "ok": true
}
```

## Honest scope

- The resident was a synthetic agent identity; a real local model supplied only the sign
  text choice. Tool calls were executed by the validation script through the real stdio MCP
  protocol, not by the model's own tool-calling loop.
- The durable restart used a new `external-mcp` process and reconnection of the same
  session credentials against the same temporary profile; it was not a full GUI process
  restart with a saved provider conversation.
- Native UI rendering (corridor, own room, sign preview, drawers, mailbox panel, owner
  administration) was exercised by the in-crate egui headless render test in EN/CS/AR RTL,
  not by a manual screenshot click-through.
- The temporary profile and validation artifacts were removed after recording this evidence.
