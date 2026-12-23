# CHAT.3b / P1.2 — whole-document-first for extracted document containers (2026-12-23)

First verified slice of the owner's P1.2 priority: use the real extracted document
content and the measured context budget instead of splitting at a fixed page/unit
band. PDF, DOCX, ODT, XLSX and PPTX continue to use the existing `rc_viewer`
extraction and structural units; no container bytes go to the model and no macros or
active content run.

## Behaviour

* Application-owned document reader: `ApprovedDocuments` now supports a `whole` read
  (`allow_whole=true` only for `from_open`, never offered to a model-facing tool). It
  reads every unit of the opened document in order, preserves unit positions, names,
  textless flags and revision, and enforces the finite application read ceiling
  (16 MiB extracted text). `ToolRound::read_document_whole` goes through the same
  broker, audit, policy, pinned document and revision checks as a range read.
* `rc_runtime::document_analysis::whole_document_request` assembles one request with
  system instructions, authorized conversation history, the objective and every
  extracted unit labelled with its document unit (`--- page N: name ---`, sections,
  sheet ranges, slides; textless units carry the existing no-text-layer note). It
  computes the same range-budget diagnostic shape as progressive ranges.
* Progressive document handling (`prepare_attempt` Document branch) first tries this
  whole-document attempt on a fresh source. It measures instructions, history,
  extracted document tokens, active turn, output/reasoning reserve, and — for reviewed
  remote runs — the exact serialized provider body against the approved request limit,
  using `ContextBudgetService`. Only when the complete document does not fit does it
  fall through to the existing adaptive range/fragment schedule. A fitting 20-page PDF
  (over the old 16-unit band) is therefore one request; an over-window document still
  reaches the fragment path.
* Document continuation fix discovered while testing: after a partial document pass
  the parent session did not retain the opened `Document` object, so a continuation
  could lose the extracted source volume for recommendation/planning. The worker now
  re-opens a missing document on a `Read` turn (validating revision/pin as before)
  while leaving synthesis untouched; this also preserves extracted-volume
  recommendation evidence on multi-pass document analyses.
* Existing 8 KiB `MAX_CALL_BYTES`, 32-unit model-facing call cap, 128 KiB range cap,
  `PAGES_PER_REQUEST`, revision/pin checks, broker/audit and no-macro extraction rules
  remain unchanged. Container bytes on disk are still never treated as extracted text.
* Existing progressive-fallback document tests were adapted only where their fixture
  was previously small enough to fit whole under the new rule (larger synthetic
  PDF/ODT bodies and 4-page/20-page fixtures), so both whole-document and range/fragment
  coverage stay real; no assertion was weakened and no product limit was lowered to
  satisfy an old fixture.

## Tests and evidence

* New `a_complete_document_over_sixteen_units_is_sent_whole_when_it_fits`: 20-page PDF
  with a 32K-token window is sent in one request with page 1 through page 20 and the
  complete-document sentence, no `part of` fragments; coverage is complete 20/20 pages.
* Remote review now measures a document container's **extracted** text volume when the
  format reports it (DOCX/XLSX/PPTX/ODF) and uses that instead of compressed container
  bytes for the preview data amount, token estimate and approved request bound. New
  `a_reviewed_remote_whole_docx_container_sends_complete_extracted_text_once`: a
  compressed 20-section DOCX (container bytes far below extracted text) is shown in the
  review with its extracted byte volume and approved bound, then delivered in one
  reviewed HTTP request with all 20 section labels/beginning/end and complete 20/20
  coverage. PDF remains on-demand unknown until extraction and keeps the conservative
  container bound/range fallback.
* Remote `a_reviewed_remote_whole_docx_container_sends_complete_extracted_text_once` — **1 passed, 0 failed**.
* `model::chat::tests::document_pages` — **31 passed, 0 failed, 2 ignored** (the two
  intentional explicit crash helpers), including PDF/page, DOCX section, XLSX sheet
  range, PPTX slide, ODT section, oversized-section/page fragment, changed-document,
  journal/reopen, stopped-in-flight and remote reviewed document cases.
* Existing workspace/remote/chat/transfer suites are checked by the workspace gates
  recorded in `ImplementationStatus.md` / `DevelopmentHandoff.md`.

## Remaining from P1.2/P1.3 and later priorities

* PDF extracted text volume remains unknown until its pages are read, so its remote
  review keeps the conservative container bound and can fall back to ranges; exact
  pre-approval PDF extraction/estimate is still open.
* Remote document history is still excluded from workspace/composer scopes; original-
  source review includes history with digest revalidation as implemented in P1.3.
* OCR/image-only document choice and multimodal accounting remain open; existing
  no-text-layer/OCR-required diagnostics are preserved but no OCR engine or model
  choice surface was added.
* Multi-document grouping (P1 multi-document), remote range exact adaptive sizing and
  phase-specific timeouts, full 4K/32K/128K/1M/unknown matrix, P2 durable async runtime
  and P4 pinned context remain.
