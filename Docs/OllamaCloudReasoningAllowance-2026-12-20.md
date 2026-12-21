# Ollama Cloud reasoning stop after choosing a 1M window (2026-12-20)

## Symptom

DeepSeek through an Ollama Cloud alias was used in an ordinary chat. The app
asked for the model's context window; the owner chose **1M**. After a few chat
turns the app reported `The model reached its generation limit during reasoning`
(with `done_reason = length`) and stopped without a visible answer.

## Root cause

The provider metadata reports a 1,048,576-token architecture window and
`thinking` controls with default `high`. The 1M choice was saved correctly in
the Chat generation profile. The failure was not the 1M context window: it was
the **application's routed-chat default output allowance of 1,024 tokens**
(`DEFAULT_MAX_OUTPUT_TOKENS`). DeepSeek spends output/`num_predict` tokens on
hidden reasoning first; a normal coding request consumed 1,024 tokens of
reasoning and returned `done_reason = length` with an empty visible message.
The reviewed remote path also skipped generation capability resolution, so a
model without an explicit owner output limit still sent `options.num_predict =
1024` even after the 1M context choice.

Verified directly against the local Ollama endpoint: the same prompt with
`num_predict = 1024` returned 0 visible characters and 4,075 reasoning
characters (`done_reason = length`); with `num_predict = 16384` it returned
`done_reason = stop`, 2,603 generated tokens and a 3,539-character answer.

## Fix

- For a reasoning-capable routed chat with no owner-set maximum generated
  tokens, the default output allowance is now
  `min(16_384, working_window / 4)`. A 1M window gives 16,384 tokens; a 4K
  window stays at 1,024 so the prompt still has room.
- An explicit owner output ceiling and an explicit continuation allowance remain
  hard caps; they are never raised.
- The reviewed remote path uses the catalogue's observed `Reasoning` capability
  plus the chosen/planned working context to apply the same scaled default,
  without performing discovery or widening any grant.
- Ordinary non-reasoning routed chat keeps the previous 1,024 default.

## Evidence

- Live: `live_cloud_reasoning_uses_a_scaled_allowance_after_a_million_token_window_choice`
  passed against real `deepseek-v4.1-flash:cloud`: the chosen 1M window resumed,
  produced a 2,350-character visible answer, no error, one real cloud exchange.
- Recording tests: `a_chosen_million_token_window_gives_a_reasoning_model_room_to_reach_a_visible_answer`,
  `a_small_reasoning_window_keeps_at_least_a_quarter_for_the_prompt`,
  `a_reviewed_remote_reasoning_chat_scales_its_default_allowance_after_a_million_token_choice`.
- Direct transport probe above distinguishes the provider behaviour from the
  app's allowance; no production Ollama configuration was changed.
