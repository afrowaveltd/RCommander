# CHAT.3b / P1.2 + P3 partial — workspace whole prompt with extracted documents (2026-12-23)

Next verified slice after whole-source-first document analysis: the workspace whole-prompt
path now includes extracted document containers instead of rejecting them to the old
progressive range path.

## Behaviour

* `whole_workspace_prompt` (known local window) reads each selected workspace copy:
  plain text uses the existing whole-source read; PDF/DOCX/ODT/XLSX/PPTX uses the
  existing `rc_viewer::Document` extraction (no macros/active content, revision from
  the pinned copy) and renders every structural unit with its own label and textless
  note. Extracted text volume is bounded by the same finite 16 MiB safety ceiling;
  compressed container bytes on disk are not treated as the model's source volume.
* All files — e.g. a workbook plus an explaining Markdown document, or `.h` + `.c`
  sources — are combined into one workspace untrusted-data prompt in deterministic
  order. `ContextBudgetService` measures instructions, full document tokens, active
  turn and output reserve; the whole prompt is sent only when all sources fit together.
  Otherwise the existing workspace range/fallback path remains.
* The review/remote-workspace policy is unchanged: workspace copies still go through
  the existing prompt/review boundary, no chat history is added to workspace scopes,
  and container XML/bytes never enter the prompt.

## Tests and evidence

* New `workspace_whole_prompt_combines_workbook_and_explaining_text_in_one_request`:
  workspace with `figures.xlsx` and `notes.md` is sent as one request containing both
  file names, the workbook's extracted `--- sheet range 1: Data!A1:A1 ---` content and
  the explaining notes, without `xl/worksheets` container XML.
* Small workspace PDF test now verifies the whole workspace prompt contains all three
  extracted pages with page labels and no `%PDF-` bytes; the old byte-journal recovery
  fixture uses a genuinely over-window PDF so progressive recovery remains covered.
* `model::chat::tests::document_pages` — **33 passed, 0 failed, 2 ignored**.
* Workspace gates/CI/Windows evidence are recorded after the gate run in
  `ImplementationStatus.md` / `DevelopmentHandoff.md`.

## Remaining

Original-selection multi-source grouping in one request (P3 A/B/C/D), exact PDF remote
volume before approval, adaptive logical-boundary range sizing with per-pass token
re-measurement, OCR/multimodal choice, remaining P1.3 timeouts/matrix and P2/P4.
