# Office and OpenDocument extraction — design for STAB.4's next slices

Status: **t1–t5 implemented for original-document analysis.** The workspace
journal supports resumed document analysis on Linux and Windows, and F3
uses the shared text reader. OCR remains open. See
[ImplementationStatus.md](../ImplementationStatus.md) for per-slice evidence
and platform coverage.

Written 2026-12-11 on `development/saturday-workspace-followup` after the
PDF extraction slice `e8d9ebd`. It records what was investigated, the
decision the investigation supports, and how the work should be sliced, so
the next session starts from evidence rather than from a guess.

## Baseline for the Office slices

| Requirement (ImplementationPlan.md, STAB.4) | State before t5 |
| --- | --- |
| PDF text with page anchors and coverage | verified for real Poppler on Linux, synthetic documents |
| Source-versioned ranges (a change invalidates) | verified at extraction, request and composition boundaries |
| Encrypted / scanned / unsupported / failed extraction | distinct states, verified |
| **Extend to DOCX/XLSX/PPTX/ODF via the existing document contract** | **DOCX, XLSX and PPTX done**; ODF is recognised and refused |
| Tables where reliably available | not available (follows the Office work) |
| Optional OCR for scanned pages | not started |
| Windows PDF acceptance | unverified; needs a Windows machine |

The earlier PDF slice introduced the format-independent document contract.
The application classifies ZIP containers by suffix and delegates validation to
the reader. The document source, blocks, locations, coverage and refusals pass
through the same contract for PDF, OOXML and OpenDocument.

## What was checked, and where the facts come from

* `zip` **9.8.2** is already in `Cargo.lock` (through `rc-archive`). Its
  manifest declares `rust-version = "1.89"`, read from the extracted crate at
  `~/.cargo/registry/src/*/zip-9.8.2/Cargo.toml` on 2026-12-11.
* `quick-xml` **0.41.0** is already a pinned dependency of the application
  crate (`quick-xml = "=0.41.0"`, `default-features = false`) and is in the
  lock. Its manifest declares `rust-version = "1.79"`.
* `rc-viewer` declares `rust-version = "1.88"`; the application crate inherits
  the workspace minimum of 1.95. See [toolchain-msrv.md](toolchain-msrv.md)
  for how those values were measured and why a crate states its own.
* Poppler is the only external reader in use. Office and OpenDocument
  containers are ZIP archives of XML, so no external program is required, and
  no GPL tool has to be shipped or linked.

## The decision this supports

**Read OOXML and ODF natively, through the existing document contract, from
inside `rc-viewer`.** That keeps one extraction shared by the preview, the
model-facing page tool and the progressive analysis, which is the property
STAB.4 exists to preserve. The alternatives were considered and rejected:

| Option | Why not |
| --- | --- |
| An external extractor program (LibreOffice, `pandoc`) | Not installed by default on either target platform; a new optional dependency for a format a ZIP reader can serve; headless conversion is slow and writes temporary files of its own. |
| Implement in the application crate (`rcommander`) | `quick-xml` and a ZIP reader are already available there, but it would put a document reader in the GUI crate: no TUI, CLI or agent path could reuse it, against the headless-first rule. |
| A hand-written ZIP reader over `flate2` | Reinvention of a solved problem (AGENTS.md §2), for no gain over the maintained crate already in the lock. |
| A separate `rc-office` crate | Viable, and the reason to prefer it would be keeping `rc-viewer` at 1.88. It splits the document contract's extractors across two crates for one MSRV step, so it is the fallback rather than the default. |

Consequence: `rc-viewer` gains `zip = { version = "9", default-features =
false, features = ["deflate-flate2"] }` and `quick-xml`, and its declared
minimum rises from 1.88 to **1.89** (the `zip` requirement). That is a
manifest correction of the kind
[toolchain-msrv.md](toolchain-msrv.md) already documents, and it should be
made in the same slice as the dependency with the measured value, not before.

## The units question must be settled first

`rc_runtime::analysis_sources::SourceUnit` has exactly two variants: `Bytes`
and `Pages`. Its `noun()` feeds the owner-visible sentences ("3 of 12 pages
read"). A Word document read by heading-delimited *sections*, a workbook by
*sheet ranges* and a presentation by *slides* cannot be reported in pages
without printing a sentence about the wrong thing — the same class of
dishonesty that made `DraftSource` carry a unit at all.

So the first slice is not an extractor. It is:

> **STAB.4-t1 — the analysis schedule and the provenance sentence accept the
> document's own unit.** Add the units the contract already models
> (`LogicalLocation::{Section, SheetRange, Slide}` already exist and already
> own localisation keys), thread them through `AnalysisCheckpoint`/`PageCheckpoint`
> (today page-specific), the budget's `available_for_pages()`, the progress
> views and the two generated sentences. Done when a synthetic document of
> each unit reports its own noun end to end, and a page analysis still says
> pages.

That slice is verifiable without any extractor, which is exactly why it is
first: it can be finished and tested on its own.

**Implemented** (see the status entry `STAB.4 the schedule counts the
document's own unit`): `UnitText`/`UnitRange`/`UnitCheckpoint`/`UnitInput`/
`UnitRequest` around `SourceUnit`, `SourceUnit::Sections` with its nouns, the
per-source unit stored with its coverage, the set-level shared unit, the
application's `AnalysisUnit::Sections` and a unit-aware committed-range label.
Done for sections only; `Slides` and `SheetRanges` arrive with the extractors
that produce them, so the vocabulary never holds a unit nothing can emit. The
page schedule's output is byte-identical to before (its ten tests and the
application's page tests pass unchanged).

## Then the extractors, one format family per slice

Each slice reads the document through `Source::pin` — the private working copy
introduced in `e8d9ebd` — so an extractor inherits the revision guarantee: the
revision names the bytes it read. Each returns `Extraction` with `Coverage`
counted in its own unit, `Unsupported::OcrRequired` never claimed (a container
with no text layer is a *malformed or empty* document, not a scan), and
`DocumentError` vocabulary shared with the PDF path.

The extractors use the shared `Document` entry point and the pinned source
revision. OpenDocument stores the three body types in `content.xml`.

| Slice | Format | Unit | Where the text is | Notes |
| --- | --- | --- | --- | --- |
| t2 | DOCX | section (heading-delimited) | `word/document.xml`: `<w:p>` with `<w:r>/<w:t>`, heading style in `<w:pPr><w:pStyle w:val="Heading1">`, tables as `<w:tbl>/<w:tr>/<w:tc>` | **implemented**: `rc_viewer::DocxText`; paragraph and table text is reliable, "section" is this build's own division by heading, and track-changes, footnotes, comments and hyperlinks are not extracted |
| t3 | XLSX | sheet range | `xl/workbook.xml` (sheet names and order), `xl/sharedStrings.xml`, `xl/worksheets/sheetN.xml` (`<c>`/`<v>`/`<is>`) | **implemented**: `rc_viewer::XlsxText`, one unit per block of rows of one sheet named `Sheet2!A1:F200`; cached values only, gaps keep their columns, hidden sheets included and named |
| t4 | PPTX | slide | `ppt/slides/slideN.xml`: `<a:t>` runs, in slide order from `ppt/presentation.xml` and its relationships | **implemented**: `rc_viewer::PptxText`; the presentation's order is followed rather than the member names, a slide's title is its first paragraph, and notes, charts and embedded objects are not extracted |
| t5 | ODT/ODS/ODP | section / sheet range / slide | `content.xml`: `<text:h>`, `<text:p>`, `<table:table>`, `<draw:page>` | **Implemented** with `rc_viewer::OdfText`: heading-based sections, cell ranges with stored values and formula source, and slides in document order |

## Bounds and refusals the extractors must keep

* Container size: the existing `MAX_DOCUMENT_BYTES` (256 MiB) bound on the copy.
* One unit's text: the existing `MAX_PAGE_TEXT_BYTES` (1 MiB) per section,
  slide or sheet range, refused rather than truncated.
* A ZIP member the extractor reads is itself bounded, and the declared
  uncompressed size is checked before any inflation — a member that claims to
  expand past the bound is refused, not inflated.
* Total inflated bytes across one open document are bounded, so a
  compression-ratio bomb cannot be paid for by memory.
* XML: no DTD or external entity is resolved; a document whose member starts
  with a `<!DOCTYPE` is refused as malformed rather than parsed. Element
  nesting depth and the number of parsed nodes are bounded.
* Encrypted OOXML is an OLE2 compound file (`D0 CF 11 E0 A1 B1 1A E1`), not a
  ZIP: it is recognised and reported as `DocumentError::Encrypted`, not as a
  corrupt archive.
* A ZIP that is not the format its extension claims (no `word/document.xml`,
  no `xl/workbook.xml`) is `Malformed`, naming the missing member in the
  diagnostic rather than in the user-facing sentence.
* Cancellation is checked between members and between units; the deadline
  discipline is the one the PDF path already uses.

## OpenDocument implementation and acceptance

The reader matches ODF namespace URIs through the pinned `quick-xml` 0.41.0
`NsReader`. It validates the document-content root and the expected body,
checks the manifest for content encryption, and then reads the selected
package's visible text. The 256 MiB snapshot limit, 64 MiB uncompressed
content limit, 2 MiB manifest limit, 1 MiB per unit, 64 MiB retained text and
labels, 16,384 units, XML depth and event limits, and 30-second extraction
deadline bound the work. Cancellation is checked during inflation, XML parsing
and repeated row expansion. Empty spreadsheet rows advance the coordinates
without expansion when they fall outside a populated range. A workbook
retains a unit for each empty sheet.

ODT includes ordinary headings and paragraphs and text inside supported lists
and tables. ODS includes cached values and stored formula expressions without
calculation. ODP includes shape and table text and preserves empty slide
positions. Comments, tracked-change data, speaker notes, charts, embedded
objects, layout fidelity and rendered appearance are outside this text slice.
The workspace journal records a document's unit and range along with the copy
revision. It restores confirmed coverage and report continuity after checking
the full revision. Chat sends extracted text through the existing disclosure
review. F3 displays extracted text with the same section, cell-range and
slide anchors through a cancellable preview worker.

The ODF 1.3 package and schema standards (OASIS, 27 April 2021, consulted
2026-12-12) specify the manifest encryption metadata, element namespaces and
repeated spreadsheet cells/rows. Live local acceptance additionally checked
LibreOffice 26.8.3.1 output, including its whole-package encryption entry, on
Linux. The namespace resolver API was checked against the locally installed
0.41.0 crate and compiled. [ODF 1.3 packages](https://docs.oasis-open.org/office/OpenDocument/v1.3/OpenDocument-v1.3-part2-packages.html)
[ODF 1.3 schema](https://docs.oasis-open.org/office/OpenDocument/v1.3/OpenDocument-v1.3-part3-schema.html)

## Test strategy

Synthetic ZIP fixtures cover normal reading, alternate namespace prefixes,
empty units, sparse coordinates, coverage, revision binding, cancellation,
malformed XML, entity refusal and oversized expansion. A chat integration
fixture exercises each ODF family through the existing progressive schedule
and mock inference. Real Linux files saved through LibreOffice Writer, Calc
and Impress supplement the synthetic fixtures. See the status for the
remaining platform and UI acceptance.

## Namespace-prefix limitation in the OOXML readers

The Word, workbook and presentation readers match the element names the producing
applications write — `w:p` and `w:pStyle`, `row` and `c`, `p:sp` and `a:p`, and
`r:id` for the relationship attributes. That is what Word, Excel and PowerPoint
actually emit, and every test fixture uses it. It is *not* the same thing as
matching by local name, so a file that binds the same namespaces to different
prefixes would not be read.

That is a real, stated limitation rather than a hidden one: fixing it means
comparing local names instead of prefixed ones in all three parsers, and the
current fixtures cannot prove the fix (they all use the canonical prefixes).
Whoever takes it should add a fixture with an unusual prefix first, watch it
fail, and then change the readers — the same red-first discipline the rest of
STAB.4 has used.

## What this note does not decide

* Whether OCR is added at all, and through which engine (owner decision; the
  plan keeps it optional).
* Whether a *table* inside a PDF is ever extracted (it is not reliable without
  layout analysis, and the plan says "where reliably available" — for PDF the
  honest answer today is "not").
