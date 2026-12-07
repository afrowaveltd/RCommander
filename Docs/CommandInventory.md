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

## 8. Reveal in panel (Phase 42.2, implemented)

The continuation point in §7 is now implemented as one mechanism with two halves, and the search dialog's
accepted result is its first caller.

### The decision (`rc_core::reveal`)

`plan(policy, path, facts)` is pure: it takes where the two panels are and whether either already holds the
entry, and returns the panel, the directory to load (or none), the entry name, and whether to focus and
select. The rules, strongest first:

1. **An explicit panel choice outranks both automatic policies.** An instruction is not a hint.
2. **A panel already showing the directory wins under either policy.** The absence of work is not a
   heuristic, and it is why the classical rule still lands where the owner expects when their panel is
   already there.
3. **Classical keeps the initiating panel.** Predictable on purpose: someone with twenty years of dual-panel
   habits expects results where they started looking.
4. **Intelligent uses the panel the owner is not working in.** Every input is local state; no provider is
   consulted, and none may be.

Revealing, focusing and selecting are separate fields of the plan rather than one implied behaviour. A
directory is revealed as an entry of its parent: "show me this folder" does not mean "enter it". Panel
identity is logical (`Left`/`Right`), so a right-to-left window draws the same two panels in the other order
and the policy is unchanged — a fixture asserts that equality rather than trusting it.

### The action (the application)

The application reads the two panels into `Facts`, applies the plan through the one navigation path it
already has (`open_in`, which records history), and locates the entry **exactly first, then ignoring case** —
the second is what a case-insensitive file system needs, because there the entry's real name may differ from
the one the caller has. Cursor, selection and focus then follow the plan. Nothing is reported as revealed
until the entry is under the cursor.

Three ordinary cases are handled rather than assumed:

| Situation | Behaviour |
| --- | --- |
| A name mask or quick filter hides an existing entry | The filter is cleared, the listing re-read, and the message says a filter had to be cleared — not that the file has gone |
| The target is not in the directory | Reported with both the entry and the directory; **nothing is selected** on the strength of a guess |
| The owner navigates while a reveal is pending | The request carries its panel and its directory; if the panel has moved on, the request is retired and the owner is told, because their newer navigation outranks it |
| A request cannot settle | Retired after two attempts rather than retried forever |

### Integration

The search dialog's accepted result now calls `reveal_in_panel(Classical, path)`. Before this slice it moved
the *other* panel to the parent directory and stopped there — no entry highlighted, no focus, no word if the
file had gone. Accepting a result now puts the result itself in front of the owner, in the panel the search
started in, with a sentence saying why that panel.

### Evidence

| Gate | Result |
| --- | --- |
| `rc_core::reveal` fixtures | 9 — already visible, already in the directory, classical from either panel, intelligent from either panel, explicit outranking both, directory-as-entry, refusal with no parent, logical panel identity, case-insensitive matching |
| `tests/reveal_in_panel.rs` | 13 — no navigation when already visible, navigation with history, intelligent not disturbing the owner's panel, explicit choice when the other is cheaper, a panel already there being preferred, a missing target reported with nothing selected, a mask cleared and said, a pending reveal retired by navigation, a pending reveal settling, retirement after attempts, repeated reveals leaving one target, a directory revealed as an entry, and the whole path working with no provider and without disturbing the other panel |

### What is deliberately *not* claimed

- **Intelligent reveal is a local heuristic, not AI.** It reads panel state only; there is no model call, no
  provider requirement and no cost.
- **Single-result navigation is implemented; the multiple-result list policy is not new work.** Search
  results that stay a list are the existing dialog list, and only an *accepted* result reveals. Streaming
  results never move a panel because nothing in the stream path calls the reveal.
- **Scrolling the entry into view is left to the list widget.** The mechanism sets the cursor, which is what
  the virtualised list already follows; there is no separate scroll command to get wrong.
- **Local and remote.** Revealing works for local paths (the ordinary case, and the only one the search
  dialog produces). A remote or archive location is refused with a stated reason rather than half-handled.
- **Native shaping, bidi rendering, keyboard-opened row menus and real-desktop acceptance** remain the
  recorded open items from §6; this slice changes none of them.

## 9. Intelligent search and the shared discovery foundation (Phase 42.3, implemented)

The second half of the search contract, and the foundation §5 called the strongest candidate for a shared
toolbox: one deterministic walk in `rc-core`, used by the application and reusable by any future surface.

### What "intelligent" means here, and what it must never mean

It means *sensible behaviour*: a predictable traversal, a predictable order, sensible ranking, and results
that arrive while the owner keeps working. It does **not** mean a language model. Every input is a path and
a name mask; there is no provider call, no index, no background workload and no startup cost when nobody
searches. An ordinary user's search stays local, free and fast — which is the standing rule for ordinary
file-manager operations, not a temporary simplification.

### The engine (`rc_core::discovery`)

A plain walk with three properties that matter more than cleverness:

| Property | How it is held |
| --- | --- |
| **Bounded** | a result ceiling, a batch ceiling (`BATCH = 64`) and an exclusion list; a walk over a huge tree returns promptly, says it was truncated, and cannot be made to allocate without limit |
| **Cancellable** | the same `CancelToken` the copy engine uses, observed between entries, so a slow volume stops quickly rather than after it finishes |
| **Streaming** | results are handed to a callback in batches, so a surface shows them as they arrive without one message per file and without blocking its frame |

Ranking is explicit and total: `NameQuery::tier` gives 0 for the whole name, 1 for a prefix, 2 for a match
anywhere, 3 for no match, and `Found::order_key` sorts by `(tier, depth, lowercased name, path)`. Two rows
with equal keys therefore have equal paths, which makes the order fully deterministic — the same tree always
produces the same list.

**Identity is the path.** A result list that is re-sorted or appended to must not lose track of which row a
person accepted, so `Found::id()` is the path and nothing downstream compares positions.

### The application half

`model::search::SearchJob` gains `spawn_discovery`, chosen when the dialog's mode is `Intelligent` and the
search is not a content search. `discovery_query` translates a name mask into a `rc_core::discovery::Query`:
a mask with no wildcard becomes `NameQuery::Partial` (a person typing three letters means "anywhere"), a
trailing `.ext` becomes an extension filter, and the rest of the mask stays literal. Progress, hit and
finished events are the ones the classical path already published, so the dialog's streaming list, its
cancellation and its "no results" message are unchanged.

**Content search stays classical.** There is no ranked equivalent of "the line that matched is on line 42",
and inventing one would be an unbounded comparison dressed as a feature. The dialog says so by keeping the
classical path for a content query rather than silently degrading it.

### Acceptance reuses the reveal mechanism

Accepting a result goes through one seam, `Model::accept_search_result(mode, path)`, which does two things:
it revalidates the result against the file system, then reveals it through the Phase 42.2 mechanism with the
policy the dialog's mode implies (`SearchMode::reveal_policy`). A result that disappeared between discovery
and acceptance is reported and the dialog stays open, because the list in front of the owner is the thing
that is out of date; nothing is revealed on a guess.

The mode and the policy are deliberately one decision. They were nearly two: the first draft of this slice
left the dialog accepting every result with the classical policy, which put an intelligent search's answer in
the panel the owner was working in — the one thing that policy exists to avoid. A UI fixture now holds it, by
selecting the mode in the rendered dialog and checking which panel ends up with the entry.

While wiring that fixture, egui_kittest's own accessibility check reported that the dialog's three text
fields had no accessible names: their captions were adjacent text, not labels. They are now `labelled_by`
their captions, so a screen reader announces what each box is for.

### What keeps streaming from disturbing the owner

- **Nothing in the stream path navigates.** Only an accepted result reveals, so results arriving cannot move
  a panel, steal focus or scroll anything.
- **The highlighted row is stable** because it is identified by path, not by index; appending a batch cannot
  change which row a person is looking at.
- **Wake-ups are bounded** by the batch ceiling rather than by the file count.

### Evidence

| Gate | Result |
| --- | --- |
| `rc_core::discovery` fixtures | 10 — exact name across spellings, partial name ranked prefix-first, extension filter, root and exclusion containment, hidden entries, batching, truncation, cancellation, identity by path, an unreadable directory counted rather than fatal |
| `src/ui/dialogs/search_mode_tests.rs` | 3 — accepting in the intelligent mode moves the entry to the panel the owner is not in, accepting classically keeps the panel the search was asked from, and a result that has gone leaves the dialog open with the message |
| `tests/intelligent_search.rs` | 12 — the mode deciding which panel accepts the result, discovery and honest no-results, an extension mask, no panel movement or focus theft, acceptance revealing in the panel the owner is not working in, a result that disappeared before acceptance, repeated acceptance with no stale request, an already-visible result, classical and intelligent reading the same tree differently, a content search staying classical, the whole path with no provider configured, and cancellation delivering nothing further |
| `tests/reveal_in_panel.rs` | 17 — the 13 from Phase 42.2 plus four regressions added by the two reviews of this slice |

### What is deliberately *not* claimed

- **Not an index and not ranked by content.** Name matching only; a content search keeps the classical path.
- **No fuzzy or phonetic matching.** A misspelling finds nothing, which is the honest behaviour; guessing at
  what someone meant is exactly the kind of heuristic that makes search feel unreliable.
- **No remote or archive search**; the walk is over local paths, and a remote location is not silently
  treated as a local one.
- **No persistent history of searches** and no cross-session caching.
- **The mode selector is a control in the existing dialog, not a new command**: it adds no menu entry and no
  binding, so the command-inventory invariants of §1–§4 are untouched.
- **Arabic shaping and bidi rendering, the keyboard route to the row menu and real-desktop acceptance**
  remain the recorded open items from §6; this slice changes none of them.

## 10. Shared toolbox readiness (Phase 42.3a, review only)

A source-based review of the deterministic operations the application already performs, against the
classification in §5. Nothing here is exposed to a model by this slice, and no new catalogue was created: this
extends the inventory rather than duplicating it.

| Operation | Implementation | Native callers | Existing agent callers | Contract | Cancellation, limits | Authorization | Smallest missing connection |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Directory listing | `rc_core::listing::Listing::read(Location, ReadOptions, SortSpec)` | both panels, every refresh, quick search | none (MCP tools list through their own servers) | location + read options in, entries + totals out; no UI state | none (bounded by the directory itself) | policy `Request` is consulted before the panel reads when the location is protected | a typed operation wrapper that names the policy decision; the function itself is already UI-free |
| File metadata | `rc_core::entry::Entry`, `content_identity`, `checksum::hash_file` | status bar, comparisons, verification | none | path in, size/kind/identity out | `hash_file` takes a `CancelToken` | reads only; protected paths go through the same policy check | the same wrapper as listing |
| Name discovery | `rc_core::discovery::{Query, walk}` | the search dialog's intelligent mode | none | query in, batches of `Found` out with `Report` totals | shares the copy engine's `CancelToken`; result ceiling, batch ceiling, exclusions | local paths only; remote locations are refused by the caller | a wrapper that takes a root and a mask, so a future toolbox caller cannot substitute an unbounded walk |
| Reveal in panel | `rc_core::reveal::plan` | search acceptance, the row menu | none | policy + facts in, `Plan` out (pure) | n/a | panel state only | the action half is application-owned (`Model::reveal_in_panel`); a toolbox caller does not need it |
| Checksums | `rc_core::checksum::{hash_file, create_checksum_file, verify_checksum_file}` | checksum dialogs, the verification in §3's workflow | none | paths in, digests or a verification report out | `CancelToken` throughout | reads the named files only | already toolbox-shaped: pure, typed, cancellable |
| Directory comparison | `rc_core::compare::compare_directories_by_content` | Compare directories | none | two locations in, per-entry differences out | bounded by the trees compared | reads only | the result is a UI-typed enum in places; a plain data form would be needed before exposure |
| Archive listing | `rc_archive` backends through `rc_core::location::Location` | the panel's archive mode, unpacking | none | location in, entries out | bounded reads | unpacking is a destination-approved operation | listing is ready; extraction must stay behind the existing approval |

**What the review establishes.** Every operation above is already a headless function taking typed input and
returning typed output; the application is a caller of them, not their owner. That is what makes a shared
toolbox possible without a second implementation.

**What is missing, and it is the same thing six times.** There is no single place that a *non-UI* caller can
call to have the policy decision, the cancellation token and the resource bound applied together. Each
operation has the pieces; none has one entry point that does all three. That wrapper — one per operation
class, not a framework — is the smallest missing connection, and it is deliberately not built in this
stabilization slice.

**What must not be exposed, and is not.** Raw command dispatch (`cm_*`), arbitrary shell execution and
unrestricted file-system access stay out of any future toolbox by construction: the `cm_…` catalogue is a
keyboard surface, and the operations above are the capabilities.
