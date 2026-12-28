# Hermes interoperability test guide (Milestone 2E.6)

28 December 2026 · Reproducible local tests only. Every test uses temporary or scratch
profiles, real on-disk SQLite and local stdio. Never point `RCOMMANDER_CONFIG_DIR` at a real
owner profile, and never switch the user's active `HERMES_HOME`.

## 1. Automated fixture verification

From the repository root on Windows (with the MSVC/vcpkg environment described in
`AGENTS.md`):

```sh
export VCPKG_ROOT="C:/Users/mukwano/vcpkg"
export VCPKGRS_TRIPLET=x64-windows-static-md
export OPENSSL_DIR="C:/Users/mukwano/vcpkg/installed/x64-windows-static-md"
export OPENSSL_STATIC=1

cargo test --locked -p rc-runtime --lib agent_consultation::tests
cargo test --locked -p rc-runtime --lib external_sessions::tests
cargo test --locked -p rcommander --test external_sessions_mcp
```

The focused conversation and interoperability tests cover session binding, permission
isolation, idempotency conflicts, duplicate delivery/response, stale attachments, correlation
mismatch, cross-thread isolation, unavailable/revoked recipients, expiry, malicious text as
data, secret rejection, oversized payload, turn budget, delegation depth, independent
conflicting opinions, zero-inference passive waiting, restart/reconnect and measurements.

### Deterministic revocation-during-wait test

`external_sessions::tests::concurrent_revocation_during_pending_wait_refuses_publication_and_preserves_task_evidence`
runs a client thread with its **own** SQLite connection and service instance behind two
`std::sync::Barrier`s:

1. the active session submits a task and registers a durable `task_completion` wait;
2. barrier 1 confirms the wait is registered;
3. the owner revokes the session on the separate owner connection;
4. barrier 2 confirms revocation is committed before work proceeds;
5. the owner executor (`execute_queued_tasks`) still completes the queued deterministic task
   and records its evidence;
6. the client then calls poll events, inspect result, inspect wait and retrieve evidence; all
   return `session_revoked`;
7. the owner store still holds the completed task and evidence rows.

No `sleep` is used as correctness evidence.

## 2. Actual installed Hermes MCP client probe (no inference)

The installed Hermes Agent package exposes `hermes mcp test <name>` (alias of `get --probe`),
which performs the real MCP initialize handshake and lists tools/resources without starting a
model turn. It does **not** call individual tools; there is no model-free `mcp call` CLI in the
installed version.

On this machine the binary is under the installed package payload, e.g.:

```
C:\Program Files\WindowsApps\NousResearchInc.HermesAgent_2026.8665.2170.0_x64__sznbd6dv1j3v4\
  app\resources\agent-payload\bin\hermes.exe
```

Prepare a scratch isolated Hermes home and a scratch RCommander profile:

```powershell
$probe = "C:\Users\<user>\AppData\Local\hermes\cache\scratch\hermes-2e6-probe"
New-Item -ItemType Directory -Force "$probe\hermes-home", "$probe\rc-profile" | Out-Null
@"
mcp_servers:
  rcommander:
    command: E:/Programming/RCommander/target/debug/rcommander.exe
    args:
      - external-mcp
    env:
      RCOMMANDER_CONFIG_DIR: C:/Users/<user>/AppData/Local/hermes/cache/scratch/hermes-2e6-probe/rc-profile
    enabled: true
"@ | Set-Content "$probe\hermes-home\config.yaml"
$env:HERMES_HOME = "$probe\hermes-home"
& "C:\Program Files\WindowsApps\NousResearchInc.HermesAgent_2026.8665.2170.0_x64__sznbd6dv1j3v4\app\resources\agent-payload\bin\hermes.exe" mcp test rcommander
```

Expected result (fixture run on 2026-12-28): exit 0; `✓ Connected`; `✓ Tools discovered: 23`
including `rc_handshake`, the 2E.5 task/wait/event tools and the 2E.6
`rc_agent_inbox`, `rc_agent_message_ack`, `rc_agent_respond`. Output was 31 lines / 2,495 bytes;
the probe took about 3.7 s including server startup. This is the **actual installed Hermes MCP
client**, but only connection + discovery, not tool execution.

ACP availability can be checked read-only without inference:

```powershell
& "<payload>\bin\hermes.exe" acp --version    # prints 1.1.2 on this install
& "<payload>\bin\hermes.exe" acp --check      # prints "Hermes ACP check OK", exit 0
```

This confirms dependencies/imports only. No ACP session was negotiated in 2E.6.

## 3. Full 14-step flow with an independent compatible MCP client

`cargo test --locked -p rcommander --test external_sessions_mcp` starts the real
`rcommander external-mcp` binary as a separate child process, speaks newline-delimited JSON-RPC
over stdio, and invokes a separate `rcommander external-sessions` owner CLI process for approval
and revocation. Mapping to the required steps:

| Step | Where exercised |
| --- | --- |
| 1–2. Connect + MCP initialize | `McpProcess::start` + `initialize()`; also Hermes `mcp test` above |
| 3. Capability discovery | `rc_handshake` compact + on-demand operation detail; Hermes probe lists 23 tools |
| 4. Session request | `rc_session_request`, returns one-time `rcs_…` secret once |
| 5. Explicit test-owner approval | separate `rcommander external-sessions approve <id> --confirm` process |
| 6. Authorized typed task submission | `rc_task_submit` with idempotency key |
| 7. Status check | `rc_session_status` / `rc_task_inspect` |
| 8. Register waiting | `rc_wait_register` (task completion or scheduled wait) |
| 9. Obtain result | owner `run-pending`; `rc_task_result` |
| 10. Obtain evidence | `rc_evidence_get` bounded preview, untrusted-data label |
| 11. Acknowledgement | `rc_event_ack` — explicitly not execution approval |
| 12. Disconnect | client process exits; durable task remains queued/visible |
| 13. Reconnect | new MCP process with same credentials, `rc_session_status` |
| 14. Revocation refusal | separate owner `revoke`; next call returns `session_revoked` |

The same test binary contains the 2E.6 conversation test (`rc_agent_inbox`,
`rc_agent_message_ack`, `rc_agent_respond`) using a separate owner `rcommander consultations`
CLI process for create/inspect/accept-result. That is an **independent compatible MCP client**
and deterministic fixture responder, not a Hermes model turn.

## 4. Live Hermes model-driven tool calls (not run; requires explicit owner decision)

The installed Hermes only invokes MCP tools inside an agent turn backed by a configured model
provider. Running that would be a paid model session, so 2E.6 deliberately did not do it. To run
it later manually with explicit approval:

1. Use a disposable Hermes profile/`HERMES_HOME` and a scratch `RCOMMANDER_CONFIG_DIR`.
2. Configure `mcp_servers.rcommander` as above and run `hermes mcp test rcommander` to confirm
   23 tools.
3. Start a Hermes session in that isolated home and ask it to run only the read-only discovery
   sequence: `rc_handshake` (compact), then `rc_handshake {operation:"rc_session_request"}`,
   then `rc_session_request` claiming a distinct client/agent identity and requesting
   `external.consultation.receive`. Do not grant task, file or shell permissions.
4. From a separate terminal, approve only that exact session with
   `RCOMMANDER_CONFIG_DIR=<scratch> rcommander external-sessions approve <session_id>
   --permissions external.consultation.receive --confirm`.
5. From RCommander owner CLI create a consultation for that session (`rcommander consultations
   create --kind consultation ... --confirm`).
6. Ask Hermes to call `rc_agent_inbox`, `rc_agent_message_ack`, then `rc_agent_respond` with
   `action: "reply"` quoting the `in_reply_to` message id. Confirm its reply is refused if it
   attempts to approve its own session or use an ungranted permission.
7. Inspect with `rcommander consultations inspect <id> --json`, then revoke the session with
   `rcommander external-sessions revoke <id> --confirm` and verify Hermes' next call is denied.

Record the Hermes version, provider/model used, prompt, tool-call transcript, timestamps, token
cost and whether the model obeyed the untrusted-data boundary. Do not reuse an owner profile.

## 5. Measurement commands

```sh
cargo test --locked -p rcommander --test external_sessions_mcp interoperability_measurements_are_recorded_on_a_fixture_profile -- --nocapture
cargo test --locked -p rc-runtime --lib measurement_fixture_reports_compact_envelope -- --nocapture
cargo test --locked -p rc-runtime --lib handshake_is_compact -- --nocapture
```

Expected fixture labels (debug test build, isolated warm profile, no network/inference):
`handshake_compact_bytes`, `tools_list_bytes`, `capability_summary_bytes`, submission/execution/
poll timings, `consultation_detail`, `work_receipt`, `inbox_two_messages`. These are local
fixture measurements, not production guarantees.

## 6. Cleanup

Delete only the scratch `hermes-2e6-probe` directory after retaining evidence. Do not delete the
active Hermes profile, the user's real `RCOMMANDER_CONFIG_DIR`, or any untracked files in the
repository (`hermes-backup-*.zip`, `package-lock.json` were left untouched).
