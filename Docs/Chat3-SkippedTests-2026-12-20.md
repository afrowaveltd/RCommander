# CHAT.3 — skipped and opt-in test inventory (2026-12-20)
At the CHAT.3 review point the workspace test suite reported **45 ignored tests**; the follow-up real file-write crash test added one parent test and one child helper, so the current total at CHAT.3 closure was **47 ignored tests**; the follow-up live Ollama Cloud reasoning test adds one opt-in entry, giving **48** at the present revision. These are intentional opt-in/live/helper tests, not silently skipped failures. The authoritative hosted gate is `.github/workflows/quality-gates.yml`; live/provider tests are separate evidence and are not run in CI.
## Why the count grew from 35 to 45 (+10)
| Added | Count | Purpose |
|---|---:|---|
| CHAT.2a/CHAT.3 practical multi-route room acceptance (`live_three_route_room_answers_in_order`) | 1 | Real three-model room order check; needs three local models. |
| CHAT.3 live handover suite (`live_handover.rs`) | 5 | Real cloud/local handover, transport injection, real output length, cloud-to-cloud, confirmed-partial continuation. |
| Real workspace process-kill pair (`document_pages.rs`) | 2 | Parent crash test plus child helper; sends SIGKILL and checks recovery. |
| Cross-process queue race pair (`handover_queue.rs`) | 2 | Parent race test plus child helper; two real OS processes. |
| **Total** | **10** | 35 baseline + 10 = 45 at the review point. |
| Closure follow-up: real file-publish crash parent + child helper (`transaction.rs`) | 2 | Real SIGKILL during a staged 512 MB write; verifies original untouched and backup verified. |
| Closure follow-up: live Ollama Cloud reasoning allowance (`live_cloud_reasoning_uses_a_scaled_allowance_after_a_million_token_window_choice`) | 1 | Real DeepSeek cloud reasoning with a chosen 1M window; checks a visible answer and no reasoning-limit stop. |
| **Current total** | **48** | 45 + 2 closure crash-test entries + 1 live reasoning entry. |
## Inventory grouped by suite
### rc-remote — live OpenSSH fixture
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `a_key_exchange_mismatch_is_reported_as_negotiation_not_as_a_rejected_password` | Negotiation error against a server with no common KEX, not a wrong password. | Requires the local OpenSSH fixture started by `.github/scripts/test-local-sftp.py` (Docker/OpenSSH, allocated ports). |
| `an_additional_host_key_type_is_added_and_never_replaces_the_trusted_one` | A new host-key type is added as another identity without replacing the trusted one. | Requires the local OpenSSH fixture started by `.github/scripts/test-local-sftp.py` (Docker/OpenSSH, allocated ports). |
| `a_trusted_host_connects_without_a_new_question_and_without_a_duplicate_entry` | A trusted host reconnects without a second prompt or duplicate known-host entry. | Requires the local OpenSSH fixture started by `.github/scripts/test-local-sftp.py` (Docker/OpenSSH, allocated ports). |
| `each_single_host_key_type_the_fixture_offers_can_complete_a_session` | Every host-key type offered by the fixture completes a session. | Requires the local OpenSSH fixture started by `.github/scripts/test-local-sftp.py` (Docker/OpenSSH, allocated ports). |
| `sftp_round_trips_files_against_a_real_server` | Real SFTP listing/upload/stat/download/mkdir/delete round trip. | Requires the local OpenSSH fixture started by `.github/scripts/test-local-sftp.py` (Docker/OpenSSH, allocated ports). |
| `the_interactive_policy_asks_once_and_cancelling_stores_nothing` | Interactive host-key policy asks once; cancel stores nothing. | Requires the local OpenSSH fixture started by `.github/scripts/test-local-sftp.py` (Docker/OpenSSH, allocated ports). |

### rc-runtime — live analysis
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `a_real_model_reads_and_consolidates_a_czech_transcript_within_the_budget` | Real local model reads and consolidates a Czech transcript inside the budget. | `RCOMMANDER_LIVE_ANALYSIS=1` plus a reachable local Ollama model. |

### rcommander — live model context
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `a_real_hosted_alias_asks_for_its_window_before_a_reviewed_analysis_spends_the_stand_in` | Hosted alias is asked for its context window before a reviewed analysis. | `RCOMMANDER_LIVE_CONTEXT=1`, local Ollama; the hosted alias also needs access to that cloud model. |
| `a_real_local_model_that_reports_its_window_is_not_asked_and_keeps_its_own_budget` | Local model reporting its window is not asked and keeps its own budget. | `RCOMMANDER_LIVE_CONTEXT=1`, local Ollama; the hosted alias also needs access to that cloud model. |

### rcommander — real workspace process-kill tests (added in CHAT.3)
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `a_real_process_kill_during_workspace_analysis_keeps_data_and_reports_uncertainty` | Parent spawns a real child analysis, sends SIGKILL while an ODT range request is pending, then reopens the profile and checks unchanged original bytes, interrupted state, confirmed coverage and uncertain range notice. | Explicit `--ignored`; temporary profile/workspace; Linux/Unix `kill -9` (the test is for isolated crash evidence, not CI). |
| `live_workspace_process_kill_helper` | Child test process that runs the real analysis and waits to be killed; not a standalone test. | Explicit `--ignored`; temporary profile/workspace; Linux/Unix `kill -9` (the test is for isolated crash evidence, not CI). |

### rcommander — live editing
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `live_edit_small_and_large_files_are_reviewed_before_promotion` | Small and large files are edited on copies and reviewed before original promotion. | `RCOMMANDER_LIVE_EDIT=1` and the owner's loopback engine; takes minutes. |

### rcommander — live CHAT.3 handover (5 added in CHAT.3)
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `live_retired_cloud_error_to_local_handover` | Real retired `glm-5:cloud` HTTP 410 before output hands over to real local `granite4.1:8b`. | `RCOMMANDER_LIVE_HANDOVER=1`, local Ollama at `127.0.0.1:11434` (overridable via env), cloud models as named in the tests; no production Ollama configuration change. |
| `live_cloud_transport_injection_hands_over_to_local` | HTTP proxy cuts a real cloud stream; observed before-output handover (negative partial-event injection result). | `RCOMMANDER_LIVE_HANDOVER=1`, local Ollama at `127.0.0.1:11434` (overridable via env), cloud models as named in the tests; no production Ollama configuration change. |
| `live_local_provider_output_limit_reports_length` | Real local request with `max_output_tokens = 8` returns `done_reason = length`. | `RCOMMANDER_LIVE_HANDOVER=1`, local Ollama at `127.0.0.1:11434` (overridable via env), cloud models as named in the tests; no production Ollama configuration change. |
| `live_retired_cloud_to_cloud_handover` | Real retired `glm-5:cloud` 410 hands over to real `gemma4:31b-cloud` with known prices and grants. | `RCOMMANDER_LIVE_HANDOVER=1`, local Ollama at `127.0.0.1:11434` (overridable via env), cloud models as named in the tests; no production Ollama configuration change. |
| `live_confirmed_partial_local_output_continues_on_second_local` | Real `granite4.1:8b` partial event is delivered, backend failure is injected, real `lfm2.5:latest` continues with the partial and correction permission. | `RCOMMANDER_LIVE_HANDOVER=1`, local Ollama at `127.0.0.1:11434` (overridable via env), cloud models as named in the tests; no production Ollama configuration change. |

### rcommander — workspace editing live
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `live_local_model_edits_a_script_larger_than_its_context` | Local model edits a script larger than its context and promotes after review. | Running local Ollama model; opt-in, takes minutes. |

### rcommander — live room (1 added for CHAT.2a multi-route acceptance)
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `live_three_route_room_answers_in_order` | Room with three local models answers in exact roster order. | Named local Ollama models (`granite4.1:8b`, `lfm2.5:latest`, `granite4.1:30b`) available in local Ollama. |

### rcommander — Craft live tools (10)
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `live_craft_an_approved_definition_runs_in_the_next_answer_without_a_description` | Approved app definition runs in the next answer without a description. | Opt-in: real Craft gateway and installed Craft apps. |
| `live_craft_checks_a_real_dispatcher_command_against_the_apps_own_list` | Dispatcher command checked against the app's own list. | Opt-in: real Craft gateway and installed Craft apps. |
| `live_craft_keeps_a_workbook_open_across_messages` | Workbook stays open across messages. | Opt-in: real Craft gateway and installed Craft apps. |
| `live_craft_ocr_makes_a_real_image_only_pdf_searchable` | OCR makes an image-only PDF searchable. | Opt-in: real Craft gateway and installed Craft apps. |
| `live_craft_offers_a_missing_app_and_checks_access_after_registration` | Missing app offer and access check after registration. | Opt-in: real Craft gateway and installed Craft apps. |
| `live_craft_opens_and_reads_a_real_pdf_through_the_reviewed_route` | Opens and reads a real PDF through the reviewed route. | Opt-in: real Craft gateway and installed Craft apps. |
| `live_craft_refuses_calls_it_never_reviewed_and_arguments_the_app_never_sees` | Refuses unreviewed calls and hides arguments the app never receives. | Opt-in: real Craft gateway and installed Craft apps. |
| `live_craft_reports_an_app_that_will_not_start_and_keeps_the_answer_going` | Reports an app that fails to start and keeps answering. | Opt-in: real Craft gateway and installed Craft apps. |
| `live_craft_two_real_gateways_are_two_decisions` | Two real gateways are two separate decisions. | Opt-in: real Craft gateway and installed Craft apps. |
| `live_craft_validates_pdfcraft_command_params_for_the_open_document` | Validates PDFCraft params for the open document. | Opt-in: real Craft gateway and installed Craft apps. |

### rc-llm — live paid provider
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `live_acceptance` | Provider adapter acceptance against a real paid provider. | Only with `RCOMMANDER_LIVE_PROVIDER` and `RCOMMANDER_LIVE_API_KEY`; not run to avoid paid quota use. |

### rc-llm — live Strata server (7)
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `live_strata_cancellation_stops_delivery` | Cancellation stops delivery. | Opt-in: talks to a Strata server the owner already runs. |
| `live_strata_identity_locality_and_capabilities` | Identity, locality and capability reporting. | Opt-in: talks to a Strata server the owner already runs. |
| `live_strata_local_file_analysis_stays_local` | Local file analysis stays on-device. | Opt-in: talks to a Strata server the owner already runs. |
| `live_strata_ordinary_conversation_reports_visible_text_and_usage` | Ordinary conversation reports visible text and usage. | Opt-in: talks to a Strata server the owner already runs. |
| `live_strata_reasoning_controls_change_hidden_work_not_the_answer` | Reasoning controls change hidden work, not the visible answer. | Opt-in: talks to a Strata server the owner already runs. |
| `live_strata_streaming_is_live_and_keeps_reasoning_hidden` | Streaming is live and keeps reasoning hidden. | Opt-in: talks to a Strata server the owner already runs. |
| `live_strata_structured_tool_call_is_correlated_when_supported` | Structured tool call is correlated when supported. | Opt-in: talks to a Strata server the owner already runs. |

### rcommander — manual UI snapshots / helper processes
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `render_snapshots` | Renders UI screens to PNGs for manual inspection. | `render_snapshots` writes screenshots intentionally; `serve` is launched by its supervisor, not run standalone. |
| `serve` | Child process used by recovery scripts (generated Ollama start command). | `render_snapshots` writes screenshots intentionally; `serve` is launched by its supervisor, not run standalone. |

### rc-runtime — installed app-server / local service
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `the_installed_app_server_answers_a_read_only_capacity_request` | Read-only capacity exchange with the installed app-server. | Opt-in live checks against installed tools (codex CLI/app-server or local engine). |
| `the_installed_app_server_still_offers_the_capacity_protocol_this_adapter_reads` | Checks the installed CLI still exposes the protocol fields this adapter reads. | Opt-in live checks against installed tools (codex CLI/app-server or local engine). |
| `the_installed_engine_can_be_identified_started_and_used` | Identifies, starts and uses an installed local engine. | Opt-in live checks against installed tools (codex CLI/app-server or local engine). |

### rcommander — live GitHub / rc-core queue races
| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `live_github_reads_a_public_repository_read_only` | Reads a real public repository read-only over the network. | GitHub test needs network; queue tests explicit `--ignored` and spawn child test processes. |
| `two_processes_race_for_one_queue_item` | Two real OS child processes race one queued handover; exactly one wins. | GitHub test needs network; queue tests explicit `--ignored` and spawn child test processes. |
| `process_race_helper` | Child helper for the queue race; not standalone. | GitHub test needs network; queue tests explicit `--ignored` and spawn child test processes. |

## Run commands
```sh
# Live CHAT.3 handover suite (local + cloud Ollama, no server config change)
RCOMMANDER_LIVE_HANDOVER=1 cargo test --locked -p rcommander --lib live_handover -- --ignored --nocapture
# Real workspace process kill
cargo test --locked -p rcommander --lib a_real_process_kill_during_workspace_analysis -- --ignored --nocapture
# Two real OS process queue race
cargo test --locked -p rc-core --lib two_processes_race_for_one_queue_item -- --ignored --nocapture
```

### rc-core — real file publish process-kill pair (closure follow-up, +2)

| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `a_real_process_kill_during_file_publish_keeps_original_and_verified_backup` | Child writes a 512 MB staged replacement; parent sees `.rc-replace-*.partial` and sends SIGKILL, then verifies the original target bytes are unchanged and the recorded backup matches the original. | Explicit `--ignored`; temporary directory; Unix `kill -9`; run `cargo test --locked -p rc-core --lib a_real_process_kill_during_file_publish -- --ignored --nocapture`. |
| `real_write_kill_helper` | Child helper for the real write crash test; not standalone. | Spawned by its parent test. |

### rcommander — live reasoning allowance (follow-up, +1)

| Test | Purpose | Why skipped / how to run |
|---|---|---|
| `live_cloud_reasoning_uses_a_scaled_allowance_after_a_million_token_window_choice` | Real Ollama Cloud reasoning model (default `deepseek-v4.1-flash:cloud`) is asked for its unknown window, the owner chooses 1M, and the resumed request must reach a visible answer without the 1,024-token reasoning stop. | `RCOMMANDER_LIVE_HANDOVER=1 cargo test --locked -p rcommander --lib live_cloud_reasoning_uses_a_scaled_allowance -- --ignored --nocapture`; contacts Ollama Cloud through local Ollama and may incur normal provider charge. |
