# CHAT.3 — implementation closure and audit notes (2026-12-20)

## Status

CHAT.3 is **implementationally complete** for the defined contract: automatic
continuation within authorized compatible routes, durable waiting work,
per-destination grants, safe mid-stream handover, no silent duplicate actions and
localized transparency. Verification limits below are explicit; they are not
claims of live provider behaviour that was not observed.

## 1. Interrupted document analysis vs interrupted mutating write

These are two different failure surfaces and are tested separately:

1. **Document analysis (read-only source, uncertain range result).**
   `a_real_process_kill_during_workspace_analysis_keeps_data_and_reports_uncertainty`
   SIGKILLs a child during an in-flight ODT range **analysis** request. The
   original ODT bytes are unchanged; the recovery record is
   `workspace.checkpoint.interrupted`; already confirmed sections remain; the
   pending range is shown as uncertain and is not treated as confirmed. This is
   an interrupted inference request whose *response* is unknown, not a mutated
   workspace file.
2. **Mutating file publish (staged replacement).**
   `a_real_process_kill_during_file_publish_keeps_original_and_verified_backup`
   SIGKILLs a child while it is writing a real 512 MB staged replacement next to
   the target (`.rc-replace-*.partial` exists). The original target bytes are
   unchanged because publication uses write → sync → version check → atomic
   rename; the transaction backup was written and verified before the write and
   matches the original hash. This exercises the same `Transaction` used by
   `apply_workspace_review` for original promotion. It does not simulate a
   hardware power loss before fsync, nor a crash during multi-file rename of
   several reviewed targets (each rename is atomic; a multi-file transaction can
   leave earlier files promoted and later files in backup, recoverable from the
   manifest and backups).

## 2. In-flight queue lifecycle after a process crash

A send is claimed atomically with the exact lease token (`claim_send`). If a
process dies after claiming, the queue keeps `sending_token`; this is shown to
the user as an **unknown-result in-flight item**, not as an ordinary waiting
question:

- UI label `handover.in_flight_visible` explains that a previous client may have
  sent the question, that the outcome is unknown and will not be repeated
  automatically, and asks the owner to check the conversation/provider result.
- The **Cancel waiting work** action (now placed before the notice so a long
  localized message cannot push it off the surface) explicitly discards the
  item; only an explicit owner cancellation removes an unknown claim. A new
  client/resume never auto-repeats it (`claim_send` returns `None`; wait reason
  `handover.wait.in_flight`).
- The owner can inspect the frozen question, attempts and wait reason through
  `queued_handovers()` / the visible notice; there is no hidden automatic retry.

## 3. Provider failure taxonomy and recovery strategy

`ProviderFailure::classify_message` separates output length, context window,
rate limit, quota exhausted, insufficient credit, model unavailable and
transport. Output length stays with the existing continuation path; other
classes may use another authorized route. Unknown paid price stays a distinct
wait (`handover.wait.unknown_price`) and is never bypassed. Real local output
length (`done_reason = length`) and real cloud retired-model 410 were observed;
rate-limit/quota/credit/context classes have deterministic pattern tests and
faithful transport-boundary injection notes, not intentional paid exhaustion.

## 4. Model quality observation — LFM (not a CHAT.3 scope expansion)

During `live_confirmed_partial_local_output_continues_on_second_local`,
`granite4.1:8b` produced a real 80-character partial, then `lfm2.5:latest` was
given the preserved partial and the correction permission. The second model
produced verbose self-referential reasoning about the missing context, echoed
RCommander panel metadata embedded in the prompt, and triggered its bounded
additional continuation attempts. The application delivered the partial and
continuation context correctly; the model did not use it well. This is recorded
as a product-quality observation for future capability/quality-based model
selection (not merely availability or price) and does not change CHAT.3 code or
scope.

## 5. Remaining technical limits and independent audit scenarios

- Provider exactly-once execution is not guaranteed after an in-flight request
  reaches a provider; the local fence prevents duplicate automatic sends and
  exposes unknown outcomes, but network/provider duplicate execution on client
  crash is outside local control.
- No live paid quota or credit exhaustion was intentionally triggered; those
  classes rely on deterministic message classification and faithful injection
  notes. Rate-limit/credit/quota semantics can vary by provider wording.
- The HTTP proxy transport-cut test still observed before-output handover rather
  than a partial stream event; the confirmed-partial path was verified with two
  real local models and a backend transport-boundary injection. A real provider
  mid-stream disconnect across the network remains an audit scenario.
- Lease TTL is 300 s; `heartbeat` is used during resume and available to holders,
  but there is no daemon-wide heartbeat for arbitrary external operations. The
  cross-process queue lock breaks a stale lock after 30 s.
- Workspace crash coverage verifies one in-flight ODT analysis and one staged
  file publish; hardware power loss, full-disk during promotion, and multi-file
  promotion crash windows remain audit scenarios.
- Native Windows interaction verified the real room answer flow (typing,
  keyboard activation, transcript and room JSON persistence); other new
  handover controls are covered by headless egui tests and the native build.
- Skipped/opt-in test inventory: [Chat3-SkippedTests-2026-12-20.md](Chat3-SkippedTests-2026-12-20.md).
- No production Ollama server configuration was changed for any test.

## 6. Independent audit checklist

1. Start a fresh isolated profile; verify grants match exact route/endpoint/account,
   strict `Only` never falls back, revocation during waiting leaves the item
   waiting with `handover.wait.revoked`, and no credential is present in queue JSON.
2. Repeat real cloud→cloud and cloud→local handover; verify known-price requirement,
   unknown-price wait, one question line and visible provider-change notice.
3. Kill a claimant between claim and send, and after send; verify in-flight UI
   notice, no automatic repeat, explicit cancel, and transcript/provider state.
4. Interrupt a multi-file promotion and a large staged write in a temporary
   workspace; verify original/backup integrity and recovery reporting.
5. Exercise a real provider context-window and rate-limit response if safely
   available; compare against the classified strategy and avoid paid exhaustion.
6. Exercise native Windows room answer, waiting/in-flight cancel, and chat
   recovery; inspect JSON and screenshots.
