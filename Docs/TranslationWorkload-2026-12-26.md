# Translation batches and tools to evaluate

Research notes, 2026-12-26. See [the localization plan](../ImplementationPlan.md#self1--agent-accessible-localization-methods) and [resource coordination](ResourceCoordination-2026-12-26.md).

## Direction agreed with the owner

Translation is a separate, tunable workload. Keep the Argos integration already being worked on
as the starting point. The tools below are optional comparisons and complements. No additional
implementation, automatic downloads or changes to the current milestone are implied.

**The Radeon RX 6600 (8 GB) can be reserved for an entire translation batch.** The practical
question is how long it takes to deliver a usable translated batch, including checks and export.
Interactive chat latency and peak tokens per second alone cannot answer it.

## Proposed batch behaviour

- Offer shared, CPU-only and dedicated GPU runs. In dedicated mode, queue competing RC GPU jobs
  while the batch owns the reservation. Check available resources before loading. If an external
  engine already occupies the card, report the conflict and offer to wait. Leave that process alone.
- Keep a compatible model loaded across segments. Group work by language direction, model and
  terminology profile. Tune batch size and concurrency within the measured memory budget.
  CPU extraction, validation and export can overlap inference.
- Save progress by stable segment ID. Resume only unchanged work with matching source, language,
  context and glossary versions. Preserve approved edits. Release the reservation on completion,
  cancellation or failure, and recover abandoned reservations after restart.
- Reuse UnderstandMe and the existing localization path. Extract only translatable values,
  check approved translation memory first, then translate missing or changed segments.
  Keep keys, placeholders, code, URLs and markup under deterministic control. Handle localized
  link rewriting separately. Reassemble, validate and show a diff before applying.

## Tools and models worth comparing

| Candidate | First experiment |
| --- | --- |
| [Argos Translate](https://github.com/argosopentech/argos-translate) and [LibreTranslate](https://github.com/LibreTranslate/LibreTranslate) | Establish a baseline with installed language packages. Record direct versus pivot translation. Treat HTTP access to the same Argos package as a deployment comparison. |
| [CTranslate2](https://github.com/OpenNMT/CTranslate2) and OPUS-MT [EN → CS](https://huggingface.co/Helsinki-NLP/opus-mt-en-cs) / [CS → EN](https://huggingface.co/Helsinki-NLP/opus-mt-cs-en) | Compare CPU batching and quantization for short strings. Record the actual weights behind each engine to avoid double counting. |
| [TranslateLocally](https://github.com/XapaJIaMnu/translateLocally) and [TranslatePsy-EuroNano](https://huggingface.co/qvac/TranslatePsy-EuroNano) | Try the offline Marian/Bergamot CLI and compact English–Czech models on a CPU-only machine. Check package compatibility before pairing them. |
| Tencent Hy-MT3 [1.8B](https://huggingface.co/tencent/Hy-MT3-1.8B-GGUF), [7B](https://huggingface.co/tencent/Hy-MT3-7B-GGUF) and [30B-A3B](https://huggingface.co/tencent/Hy-MT3-30B-A3B-GGUF) | Start with 1.8B Q8_0 and 7B Q4_K_M for Czech, English and Arabic. Test terminology, style and placeholder preservation. Reserve the larger MoE for a quality comparison. |
| [TranslateGemma on Ollama](https://ollama.com/library/translategemma) | Start with 4B and its prescribed translation prompt. Compare 12B or 27B only if useful. Evaluate text in images separately from plain text. |
| TranslatePsy-AfriSLM [2B](https://huggingface.co/qvac/TranslatePsy-AfriSLM-2B-Q4-GGUF) and [4B](https://huggingface.co/qvac/TranslatePsy-AfriSLM-4B-Q4-GGUF) | Prioritize English ↔ Kinyarwanda. Also investigate Luganda, Swahili, Hausa, Igbo and Yoruba. Check each direction and use full language names as specified by the model. |
| [MADLAD-400 3B MT](https://huggingface.co/google/madlad400-3b-mt) | Explore coverage gaps. Verify the exact source and target languages and test direct translation before considering an English pivot. |

For a first Ollama trial, the candidate identifiers are `translategemma:4b`,
`hf.co/tencent/Hy-MT3-1.8B-GGUF:Q8_0` and `hf.co/qvac/TranslatePsy-AfriSLM-4B-Q4-GGUF:Q4_K_M`.
Check runtime support, prompt templates, artifact revision, size and model terms before fetching.
Download size alone does not determine peak VRAM. Verify acceleration per runtime on Windows and
Linux independently. No throughput or compatibility on this Radeon has been measured here.

## Review and supporting tools

- [Okapi Tikal](https://okapiframework.org/help/applications/tikal/index.html) for extraction to XLIFF and reconstruction of documents, HTML
  and subtitles. Test an untranslated round trip first. [OmegaT](https://omegat.org/) for bilingual
  review, glossaries and exchange of approved translations using TMX.
- For Czech or Arabic ↔ Kinyarwanda, evaluate an English pivot as a separate route.
  Preserve the intermediate text for review and check both legs for omissions and meaning drift.
  Compare against a direct route where available. Involve a fluent reviewer for release.
- [KinyCOMET](https://huggingface.co/chrismazii/kinycomet_unbabel) and its [paper](https://aclanthology.org/2026.lrec-1.383/) are leads for English ↔ Kinyarwanda
  evaluation with trusted reference translations. Check how results transfer to software UI.
  A score alone cannot approve a translation.
- Keep language identification, OCR, transcription, subtitle timing, proofreading and speech
  synthesis independently selectable. Measure their errors separately from translation errors.

## First comparison to run

Use the same frozen sample of real UI strings, Markdown help and longer prose for each route.
Include ambiguous labels such as “Open”, plural forms, numbers, placeholders and Arabic RTL text.
Compare cold and warm runs with identical translation-memory state. Record wall time to a validated
export, accepted segments per minute, peak RAM/VRAM, failed checks, retries and human correction time.
Report results per direction, domain, OS, runtime, model revision and quantization. Record review
time separately so a fast draft that needs extensive repairs is visible.

These are proposed experiments. No models were installed or benchmarked for this note.
## KIT.2 translation routing (2026-12-31)

Translation is the first routed capability (`translate_text_from_to`). A real built-in local
executable binding (`native.local_lexicon.translate_text_from_to`) provides bounded deterministic
EN/CS/AR translation with direct EN↔CS/EN↔AR pairs and CS↔AR via English pivot, preserving
placeholders/tags/URLs. Argos is reported only as an unavailable/unconfigured descriptor; no
LibreTranslate, AfuTrans or colleague implementation is claimed, installed or downloaded. Private
or local-only input never falls back to remote providers without explicit disclosure
authorization; quality remains unknown. See
[CapabilityRouting-KIT2-2026-12-31.md](CapabilityRouting-KIT2-2026-12-31.md).
