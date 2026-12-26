# Priority 7 — integration coverage matrix (2026-12-26)

Automated tests covering the assignment scenarios (Windows host; real Chromium means
Microsoft Edge 143 because Google Chrome is not installed on this host):

| Scenario | Evidence |
| --- | --- |
| A — one agent browses slowly while another uses the inference slot | `rc-runtime` `agent_scheduler::tests::browser_page_wait_releases_the_inference_slot_for_another_task` (real Chromium, asynchronous wait) |
| B — agent asks for access, waits, owner approves, continues with sources | `agent_scheduler::tests::browser_agent_asks_access_and_then_navigates_and_cites_sources` |
| C — automatic context regeneration during long research preserves assignment/history | `context_regeneration::tests::*` (7 tests), `agent_scheduler::tests::automatic_context_regeneration_preserves_assignment_and_original_history` |
| D — owner changes assignment during a wait | `agent_scheduler::tests::user_changes_the_assignment_while_a_browser_page_is_still_loading` |
| E — tiny local model in a small sample project | **Not run live**: installed Ollama models are 8B+; no tiny model pulled/downloaded. Capacity-detection defect found and fixed with tests (`Docs/SmallModelContextAndContinuity-2026-12-26.md`). |
| F — desktop task board real browser load, revoke, restore through Inbox | `rcommander` `browser_board::tests::desktop_task_board_real_chrome_loads_page_revokes_and_restores_through_inbox` and related 7 board tests |
| Restart — live sessions interrupted, cleanup purges, fresh session opens | `browser_sessions` / `browser_tool::tests::a_new_process_recovers_interrupted_scheduler_sessions_and_opens_fresh`, `a_restart_marks_live_sessions_interrupted_and_cleanup_purges_them` |
| Takeover — fenced lease refuses stale holder | `browser_tool::tests::a_foreign_lease_takeover_fences_the_old_holder_before_the_next_action`, browser board lease tests |
| Desktop wake after browser action | `rcommander` `agentflow::tests::desktop_scheduler_wakes_when_a_browser_operation_completes` (real Chromium) |
| Visual observation, masking, evidence | `browser_tool::tests::real_chromium_visual_observe_click_is_frame_checked_and_evidence_is_masked`; `browser_chrome::tests::visual_capture_masks_sensitive_dom_and_pixels_before_provider_or_storage`; `browser_evidence` 4 tests; `visual_provider` 4 tests |
| Two agents on one model with different personalities; restart persistence | `agent_provider::tests::scheduler_prompt_includes_each_agents_soul_once_and_keeps_protocol_intact`; `agent_scheduler::tests::scheduled_task_persists_owner_selected_soul_prompt_across_rounds_and_regeneration`; `agent_soul` 6 tests; UI smoke SOUL editor test |
| Regeneration keeps personality and evidence distinctions | `context_regeneration::tests::regeneration_preserves_the_agent_soul_prompt_and_never_treats_it_as_authority`; repeated-regeneration test with verified/hypothesis/constraint/self-assessment fields |
| Data isolation / profile boundaries | `browser_evidence::tests::separate_profiles_keep_evidence_boundaries`; `agent_soul` owner-scoping test; `browser_sessions` lease/identity tests |

Not yet automated at this revision:
- live cooperative visual assistance by two agents with MolmoWeb2 (protocol codec and
  provider-neutral helper are tested; no live MolmoWeb2 model is installed);
- real owner takeover via a visible browser window in an automated GUI run (visible
  window option and owner-return/fenced-lease contracts exist; hidden headless visual
  flow is tested);
- an end-to-end tiny local model run for scenario E.
