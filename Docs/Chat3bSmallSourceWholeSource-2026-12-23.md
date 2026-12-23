# CHAT.3b — whole-source-first for small original sources (2026-12-23)

This slice removes the artificial `128 KiB` lower boundary from the original-selection
whole-source-first path: any authorized text source up to the existing finite 16 MiB
application read ceiling is now considered for one complete measured request first. A
source that fits with its mandatory instructions, active turn, authorized local history and
output reserve is sent once without range instructions; a source that does not fit still
falls back to the existing progressive range schedule unchanged.

## Change

- `ProgressivePass::prepare_attempt` no longer requires
  `total_bytes > MAX_ANALYSIS_RANGE_BYTES` before trying `read_original_source` and the
  measured `whole_source_request`. The pinned handle, policy check, encoding/revision
  verification, EOF/offset checks, audit record and 16 MiB safety ceiling are unchanged.
- The same measured fit logic stays authoritative: transport/window reserves must fit;
  otherwise the existing adaptive range path runs. No byte-band heuristic decides the route.
- Existing range-path coverage was preserved by moving the affected test fixtures to sources
  that genuinely exceed their working window (e.g. 30 KB at 8K, 150 KB at 32K) rather than
  relying on the removed 128 KiB threshold. Small-source assertions now verify the complete
  source wrapper and absence of range instructions; remote workspace edit fixtures verify the
  complete-source edit turn and the output-limit retry. The transport-limit fixture now uses
  a prompt whose actual serialized request exceeds the reviewed 64 KiB body limit rather than
  the old conservative estimated byte band.

## Verification (local, isolated profile, no paid calls)

- New test `whole_source_original_analysis_sends_a_small_source_once_without_ranges`:
  1M window, one small UTF-8 source with Czech/Arabic/emoji bytes; exactly one provider
  request contains the complete source, without the range-boundary instruction.
- Updated `model::chat` suite: **352 passed, 0 failed, 12 ignored** (was 351/0/12 after the
  technical-compression slice; the +1 is the new small-source test). This includes
  `analysis_budget` 13/0, `remote_workspace` 12/0 and progressive/document/workspace tests.
- Full workspace/all-targets/Clippy/release evidence is recorded in `ImplementationStatus.md`
  and `DevelopmentHandoff.md`.
- Native Windows VM (`SLAVEK-WIN11`, Rust 1.100.1 MSVC, vcpkg OpenSSL 3.5.10
  x64-windows-static-md) targeted tests on `fd44fef`: `whole_source_original_analysis`
  2/0, `analysis_budget` 13/0, `remote_workspace` 12/0, progressive UI lifecycle 8/0.
- Hosted CI for `fd44fef`: Quality gates `51314782983` success (Linux workspace and
  Windows authentication guard; opt-in jobs skipped). The Linux UI regressions workflow
  is path-filtered and did not trigger for this slice; its progressive lifecycle test ran
  in the Linux workspace job.

## Remaining CHAT.3b work

- Document containers (PDF/DOCX/ODT/XLSX/PPTX) and extracted-unit whole-source requests.
- Multi-document and multimodal whole-source requests with capability-aware accounting.
- Safe streaming/temporary-disk strategy for sources above the 16 MiB read ceiling.
- Exact serialized remote HTTP body measurement and an authorized broker path for larger
  reviewed requests without weakening global transport/egress limits.
- Adaptive progressive range sizing from the live budget/tokenization and full resume
  continuity.
- Live provider-reported/tokenizer-measured accuracy upgrades and the remaining mandatory
  matrix.
