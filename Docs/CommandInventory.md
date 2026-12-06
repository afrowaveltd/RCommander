# The command inventory, and what Phase 42.1 changed

Status: **Phase 42.1 slice delivered.** The mechanism is a test, not this document: `crates/rcommander/tests/
command_inventory.rs` reads the real sources and fails when the inventory stops being true. This page records
what the mechanism found, what was fixed, what was deliberately not, and how each operation stands for the
shared toolbox that Phase 42.3 and 42.8 will build on.

## 1. What the inventory is, and what it is not

`command_inventory` reads eight production sources — the dispatcher (`model/commands.rs`), the shell
(`ui/app.rs`), the menu bar (`model/actions.rs`), the default keymap (`rc-core/src/keymap.rs`), the panel
toolbar and row menus (`ui/panel_view.rs`), the command vocabulary (`model/surfaces.rs`), the dialogs, the
viewer and the editor — and holds four invariants:

| Invariant | What it prevents |
| --- | --- |
| No surface offers a command nothing handles | the *illusion*: a menu item or key that looks like a feature and does nothing |
| Every default binding names a command that exists | a key that is silently dead, the least discoverable defect of all |
| Every handled command is reachable, or declared internal with a reason | dead weight nobody can reach, and a growing allow-list that hides it |
| The extraction stays meaningful (sizes, and the Commander keys by meaning) | the invariants passing vacuously after the scanner breaks |

Three facts make the extraction honest rather than a duplicate list: aliases are recognised **because they
share a dispatcher arm** with a reachable command; the numbered and panel-prefixed families are recognised
**by pattern**; and `#[cfg(test)]` modules are cut, so a fixture cannot satisfy an invariant or look like an
offered feature.

**What it does not prove.** Registration is not behaviour. A handled command may still be wrong, and a
handled command with a menu entry may still be unusable. This page's §4 lists the operations that were
*exercised*, with the test that exercises them; everything else is "implemented, unverified" and is not
claimed as more.

## 2. What the first run found, and what was done about it

| Finding | Action |
| --- | --- |
| Four default bindings named commands nothing handles: `F9` → `cm_MenuSource`, `Alt+F11`/`Alt+F12` → `cm_SrcBreadcrumbar`/`cm_TrgBreadcrumbar`, `Shift+F10` → `cm_ContextMenu`, and `Ctrl+Shift+F5` → `cm_CreateShortcut` | Removed, with the reason recorded where they were bound — the same decision the file already recorded for `F10` |
| `Alt+F3` → `cm_ListExternal` named a command that did not exist, while the capability did | Implemented: it opens the focused panel's entry with the system's own program, which `Enter` already does for a plain file |
| Nine layout toggles had **no entry point at all**: function-key row, status bar, command line, folder tabs, button bar, drive bar | Added to the **Show** menu, with translated labels |
| The Providers and Capacity & Billing panes were **one-way doors**: no way back to the file list | Both now carry the same "files" control the Model Library got |
| Seven clipboard and path copies had no door: names, full paths, details, both panels' paths | The row menu offers name/path/details; the panel's own menu offers both panels' paths |
| `cm_SrcNegOrder`, `cm_SaveSelection`, `cm_ButtonAdd`, `cm_ButtonAddDirectory` — handled, no entry point | Recorded as gaps in the allow-list rather than given a half-considered control |
| `cm_StartLocalService`, `cm_ChatPublicContext` | Correctly internal: they are dialog answers, not typed commands |

## 3. Menu and discoverability decisions

The existing groups were kept: the application already organises by intent (File, Mark, Commands, Show,
Agent, Git, …), and the Commander conventions a keyboard user relies on are asserted by the inventory test.
Three rules were applied rather than a reorganisation:

1. **A feature with no door gets one before a feature gets a second one.** The layout toggles and the
   clipboard copies had no entry point at all; they got the first one before anything was duplicated.
2. **Deliberate alternatives stay.** F3 and the row menu's "View" are the same operation by two routes, and
   that is discoverability, not duplication — an inventory of duplicates would be the wrong tool here.
3. **Nothing is exposed that does nothing.** The dead bindings were removed rather than left as decoration,
   and the remaining unimplemented capability (`cm_PrintFile`) reports "printing is not implemented yet"
   instead of failing silently.

## 4. Verified ordinary file-manager operations (no AI configured)

`crates/rcommander/tests/no_ai_file_manager.rs` runs these against temporary directories, with the shipped
defaults and **no provider at all**:

| Operation | Verified behaviour |
| --- | --- |
| Two independent panels | each lists its own directory; navigation in one does not move the other |
| Focus switching | the other panel keeps its location and its selection |
| History | `Alt+Left`/`Alt+Right` walk back and forward and return to the directory |
| Copy (`F5`) | opens the reviewed transfer dialog; answering it copies, and the source stays |
| Collision | a copy onto an existing file stops at a question; the file is not replaced before the answer |
| Rename (`Shift+F6`) | asks first; the answer renames, and the old name is gone |
| Missing source | a copy whose source vanished reports rather than succeeding quietly |
| Cancellation | a cancelled transfer stops and leaves the target directory's other entries alone |
| Viewer, editor, search (`F3`, `F4`, `Alt+F7`) | each opens without any provider configured |
| Unimplemented capability | `Ctrl+F9` printing reports that it is not implemented |

Earlier suites already cover the deeper behaviour of these operations (`model/tests.rs` for rename and
collision rules, the transfer fixtures for skip/overwrite, the archive and remote suites for their own
domains); this file is the *no-AI* path through them, which nothing else asserted.

## 5. Readiness for the shared toolbox (Phase 42.3 and 42.8)

A classification, not an implementation. `Docs/` records the contract each class needs; nothing here is
exposed to a model by this slice.

| Class | Examples | Readiness |
| --- | --- | --- |
| **Human-only interface actions** | layout toggles, theme changes, panel/window arrangement, view modes, tab activation | Not for agent exposure: they change how a person looks at the screen |
| **Deterministic operations suitable for both** | listing a directory, reading a file's metadata, search with a mask, checksums, comparing directories, archive listing, creating a directory, renaming, copying/moving inside an authorized scope | The strongest candidates: the typed contracts already exist in `rc-core` (listing, ops, search, checksum, compare) and do not depend on UI state |
| **Operations requiring destination approval** | copy/move into another location, delete, unpack, external view/open, running the terminal | The approval machinery exists (`16.0f–16.0h`, the transfer review); exposure needs a scoped grant, not a new broker |
| **Operations requiring credential references** | any provider call, remote connection (`rc-remote`), git remote operations | Contracts exist; a credential must be passed as a *reference*, never as material |
| **Privileged operations** | system-service management (deliberately not implemented), elevation | Out of scope for agent exposure; there is nothing to expose |
| **Not suitable yet** | raw command dispatch, arbitrary shell, UI automation, plugin execution | Explicitly excluded: a command string is not a capability |

What the inventory adds to that judgement: the *count* of commands that are human-only is large, which is
why the toolbox must be organised by **operation contract**, not by command name. The `cm_…` catalogue is a
keyboard surface; `rc-core`'s typed operations are the toolbox.

## 6. Recorded gaps and limitations

- **History restores the place, not the selection.** `Alt+Left` returns to the directory and the cursor, but a
  selection made there before leaving is not restored. Total Commander keeps it. Recorded here rather than
  changed in this slice; the no-AI fixture asserts the current behaviour so the gap is visible and cannot
  regress into something worse.
- **Four handled commands have no entry point** (`cm_SrcNegOrder`, `cm_SaveSelection`, `cm_ButtonAdd`,
  `cm_ButtonAddDirectory`); each is in the inventory's allow-list with that reason.
- **Arabic shaping and bidirectional layout** remain separate acceptance requirements. The bundled Noto Sans
  Arabic gives glyph coverage; no test in this project measures shaping or bidi.
- **The context menu is pointer-opened.** `Shift+F10` is no longer bound to a command that did nothing; a
  keyboard route to the row menu would need egui-level work and is not part of this slice.
- **No native-platform or real-desktop acceptance was run** for this slice: the evidence is headless
  (workspace tests, `kittest` UI fixtures, the inventory test) plus cross-compilation. That distinction is
  deliberate and is repeated in the handoff.

## 7. Next precise slice

Phase 42.1's consolidation is delivered; the next slice is **42.2's deterministic foundation**, which needs
one native operation and its panel policy:

1. A headless `reveal_in_panel(side, path)` contract in `rc-core`/`rc-runtime`: revalidate the path, resolve
   its containing directory, navigate that panel, select the entry, and report what happened — used by both
   future search modes rather than one each.
2. The policy: classical search reveals in the *initiating* panel, intelligent search in the other suitable
   panel; one accepted result navigates and highlights, several stay a list, and streaming results never
   cause repeated jumps.
3. RTL and Initiating-surface preservation are part of the acceptance for that contract, with fixtures for
   left-to-right and right-to-left panel order.

Also still open from Phase 39, recorded and deferred: 39.5's maintained recommendation catalogue, 39.6's
first-run setup beyond the delivered wizard, 39.8's extended statistics, and the storage selection/migration
follow-ups from 39.4.
