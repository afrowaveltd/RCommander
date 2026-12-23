# PDF pre-approval volume and >16 MiB progressive sources (2026-12-23)

* Remote review's `source_extracted_volume` now extracts a PDF through `rc_viewer`
  (bounded by the finite 16 MiB whole-source ceiling) once at explicit review time and
  reports the real extracted text volume for the preview, token estimate and approved
  request bound. A textless PDF (zero extracted text), incomplete extraction, unsupported
  viewer/poppler failure or over-ceiling result returns `None`, preserving the
  conservative container bound and progressive range fallback rather than pretending
  the document is empty.
* New `source_beyond_whole_source_ceiling_continues_through_progressive_ranges`:
  a 16 MiB + 4 KiB text source skips the whole-source single-request guard and is read
  through safe progressive ranges; total bytes are known, the first request is far
  smaller than the source, progress is recorded and continuation remains available.
* `document_pages` suite: 34 passed, 0 failed, 2 intentional ignored.
* Remaining: OCR pipeline/multimodal provider choice and image accounting, document
  container expansion bomb stress beyond existing viewer bounds, and Windows native
  re-run for this slice.
