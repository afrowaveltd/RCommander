# Manual acceptance — the ordinary workflow, on a real desktop

Headless fixtures prove the model and the operations. They cannot prove a window manager, a keyboard focus
chain or a file dialog. Run this on each platform you care about, with **no AI provider configured**.

Preparation: create a folder `demo` with `report.md`, `report-notes.txt`, an `archive` subfolder containing
`report-2025.md`, a file named `žluťoučký-kůň.md`, and a second folder `dest` that already contains a file
called `report.md`.

| # | Do this | Expect | Note |
| --- | --- | --- | --- |
| 1 | Search from the left panel for `report.md` in `demo` | Results arrive while the window stays usable | |
| 2 | Click the `archive/report-2025.md` result | The **right** panel moves there and that row is selected; the left panel is untouched | If the left panel was already in `archive`, the left panel is used instead — that is correct |
| 3 | Press **F3** | The viewer opens on that file | |
| 4 | Press **Esc** | The viewer closes; the same panel is active and the same row is under the cursor | Focus loss here is a defect, not a preference |
| 5 | Press **F4**, type a line, **Ctrl+S** | The editor saves; no error appears | |
| 6 | Press **F3** again | The new line is visible in the preview | A stale preview is a defect |
| 7 | Move the right panel to `dest`, return to the left panel, mark `report.md`, press **F5** | The transfer review shows `dest` as the destination | |
| 8 | Confirm, choosing **Rename** if asked | Both files exist in `dest`; `demo/report.md` is unchanged | A silent replacement is a defect |
| 9 | Verify the copy with Checksums | The verification reports a match | |
| 10 | Compare directories | The two folders' differences are marked, and the copy is not among them | |
| 11 | Repeat 1–4 with `žluťoučký-kůň.md` | Everything works; the name is not mangled | |
| 12 | While a long copy runs, open Configuration and switch tabs | The window stays responsive | Phase 43.2's correction |
| 13 | Cancel a copy partway (Stop) | The operation reports itself; no half-file is left claiming to be complete | |

Record the platform, the revision and any step that behaved differently. A step that fails is a defect for
`ImplementationStatus.md`, not a note to work around.
