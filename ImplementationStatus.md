# Implementation Status

Snapshot of what is **verified working** in this repository, with the evidence
for each claim. The steps refer to [`ImplementationPlan.md`](ImplementationPlan.md).
A step is only marked *done* when its tests pass and the behaviour works end to
end; anything else is marked *partial* or *pending* with the gap spelled out.

Historical workspace evidence command (individual sections may name other commands; counts come from different revisions):

```bash
cargo test --workspace
```

---

## 2026-12-13 — the workload measurement answers to the same deny list (closes the finding above)

The slice below recorded one deliberate gap: `runtime.inventory`, the deterministic workload
capability, listed names inside an authorized root by depth without consulting the deny list. The
same `DenySet` now reaches it.

* `rc_core::inventory::inventory` takes the set. A denied child is not described, not counted as
  visited and not descended into — so its name is not read and cannot reach the report or the model —
  and `Inventory::denied` counts it.
* `Inventory::report` says so in words: `Not listed: N path(s) the security policy denies. Their
  names are not reported.` A measurement that silently dropped a protected folder would read as a
  tree that does not contain it; one that listed it as `excluded:` would hand over the name. The
  line is the honest middle, and `complete` stays true because a denial is a decision, not a bound.
  The coverage line changes with it: with a denial it reads *every entry inside the bounds that the
  policy allows was described*, because the old sentence would have claimed a folder that was
  deliberately not listed.
* `InventoryTool::new(&Policy)` resolves the set once per run; the workload planner builds it from
  the run's own policy (`run_slice`), so a workload sees the same list the broker does.
* One call site deliberately passes the empty set: `model::chat::directory::survey`, the document
  made for the owner from a folder the owner selected, where `read_selection` already reports a
  protected file as *denied* rather than hiding it. Dropping it from the measurement would make that
  description look complete. The reason is in the code, not only here.

Tests: `inventory::tests::a_denied_folder_is_not_measured_and_its_name_is_not_reported` (a denied
folder and file, the count, the sentence, no name anywhere in the report, `complete` still true, and
the same tree measured without the set shows them) and
`runtime_tools::tests::the_inventory_tool_leaves_out_a_denied_folder_and_says_how_many_it_skipped`
(through the capability the planner calls, with and without the policy).

Because of the flake described below, the workspace gates below were run with `--test-threads=1`;
the numbers are the whole suite, and the parallel runs of the same binaries fail only in `auth_guard`.

| Command | Result |
| --- | --- |
| `cargo test --locked --workspace -- --test-threads=1` | 3,703 passed, 0 failed, 30 ignored |
| `cargo test --locked --workspace --all-targets -- --test-threads=1` | 3,680 passed, 0 failed, 30 ignored |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0, existing test-only warnings in `workload_exec` |
| `cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |

**An open defect this slice found and did not fix.** While running the gates, `-p rc-core --lib`
failed intermittently in `auth_guard` — `Result::unwrap()` on `Err(Busy)` from `Attempt::begin_at`,
in tests that had just released their lock. Evidence, gathered with a temporary probe that has since
been removed:

* It reproduces on the **base commit** `b9b6522` as well: with `--test-threads=64`, five of ten runs
  failed, so it is not caused by this slice.
* `flock(LOCK_EX|LOCK_NB)` returned `EWOULDBLOCK` while `/proc/locks` showed the holder to be **this
  same process**, on the same inode the test had just created in its own `tempdir()`.
* A standalone Rust probe (64 threads × 300 cycles of lock / fail-on-second-description / release /
  re-lock) produced no failures, so the pattern itself is sound; and a Python probe
  (`fcntl.flock`, same directory, same thread count) produced none either.
* The failing tests are `five_failures_in_window_block_for_fifteen_minutes_across_instances` and
  `rolling_window_is_not_reset_by_success_or_network_errors`; both fail at the shared `attempt()`
  helper, i.e. on a *fresh* lock, not on the intentional race assertion.

What it means is not yet known: either the test harness shares a lock file between tests in a way
that has not been identified, or a released `flock` is not seen as released by another description in
this environment. The second would matter in production — the guard would refuse a legitimate
connection with `Busy` — so it is recorded as a defect with a reproduction, not as a flake to ignore.
Reproduce with `cargo test --locked -p rc-core --lib -- --test-threads=64` (roughly one run in three
on this machine).

One hypothesis was tested and rejected: the six `auth_guard` tests were serialised behind a test-local
mutex, on the theory that they share a process-wide lock namespace, and the suite still failed five of
twenty runs at 64 threads. The interference therefore comes from outside that module or from within a
single test, and the mutex was reverted rather than kept as a plausible-looking non-fix. `strace -f -y`
does show the failing `flock` returning `EAGAIN` on a path in the failing test's own `tempdir()`, with
several open descriptions on that path — the next step is to pair those descriptors with their
`openat`/`close` events, which needs `-e trace=openat` in the same capture.

Also honest: one `-p rcommander --lib` run reported one failure while the machine was compiling other
crates; four further runs passed 1,001/1,001. Not reproduced.

---

## 2026-12-13 — a project read answers to the owner's deny list (partial TR.2 / task-scoped authorization)

Continued from `b9b6522` on `development/saturday-workspace-followup`. The folder grant made a
project usable; it did not make the deny list apply inside it, and two paths showed why that matters.

**The gap, measured before it was fixed.** A probe over a granted project that contains a deniable
folder returned `ContentHit { path: "secrets/key.txt", line: 1, text: "SUPER-SECRET-VALUE" }` and
listed the file. Two separate causes:

* `find_files`/`search_content` walk the roots and read each file directly, so the walk never asked
  anyone about a path.
* Every one of those tools is `Danger::ReadOnly`, and the broker's `operations_for(ReadOnly)` returns
  an empty list — a read-only call is admitted with **no operation checked at all**
  (`receipt.checked == []`). So even an explicit `read_project_lines` of a denied file passed, as did
  any read-only MCP tool a manifest calls harmless.

For a user profile, `Policy::for_user_profile` protects `~/.ssh` and `~/.gnupg` by default. A project
rooted at a home directory, or one containing a `secrets/` folder, therefore had its keys read by the
search and the text sent to whatever model answered.

**What changed.** Four connected pieces, each reusing an owner that already existed:

1. `rc_core::policy::DenySet` resolves the deny list once and answers `denies(canonical)` by path
   components. `Policy::check` now uses it, so the answer a walk gives per file and the answer the
   broker gives per call come from one implementation and cannot drift.
2. `rc_core::developer::{find_files, search_content}` take the set. The walk does not descend into a
   denied directory and does not offer a denied file to its visitor; both outcomes report
   `denied: usize`. It is a count and never a name: the answer travels to a model that may be at a
   hosted provider, and the names are exactly what the owner chose not to share.
3. The native tools carry it. `DeveloperTools::new`/`with_commands` take the set — there is no
   default, because a default of "nothing is denied" is the hole. `FindFiles` and `SearchProject`
   declare `Operation::Read` on the project root, and `ReadLines` declares `Read` on the exact file,
   so the broker's policy check has a resource to check. A `Read` declaration can only add a denial,
   never remove one: an undeclared read-only call was allowed with no check, and a declared one that
   is allowed names its grant in the receipt.
4. The application passes `DenySet::of(&self.policy)` when it builds the round, so the list the
   owner sees in the security page is the list the tools apply.

**Tests, at the three levels the chain has.**

* `rc-core::developer::tests::a_denied_path_inside_the_project_is_neither_listed_nor_read` — a
  denied folder and a denied file: no hits, no names in the listing, `denied == 2`, while a hit in an
  allowed file is still found; and the same call without the set sees them, so the denial is what
  stops it.
* `…::a_deny_entry_only_covers_its_own_subtree` — `/project/secret` does not deny
  `/project/secret-notes.txt`.
* `rc-core::policy::tests::a_resolved_deny_set_answers_the_same_question_for_a_walk` — a spelling
  with `..` resolves, a shared prefix is not a subtree, and `Policy::check` agrees with `DenySet`.
* `rc-runtime::native::developer::tests::a_denied_folder_is_not_listed_searched_or_named` — through
  the tools' own JSON: no path, no hit, `"denied": 2`, and the word `secrets` appears nowhere in the
  answer.
* `…::the_broker_checks_a_read_tool_against_the_deny_list_and_lets_a_grant_cover_the_project` —
  through the real broker: a find is `checked: [Read]` and names its project grant; an allowed read
  runs; a denied read is refused with `DenialReason::Denied`; a patch into the denied folder is
  refused the same way; and a deny of the root wins over the grant.
* `rcommander::model::developer::tests::a_denied_path_inside_a_granted_project_never_reaches_the_model`
  — the model's own policy: set the deny list, grant the project, and the round's transport answers
  with no path under it, `denied == 1`, and no secret text. This is the wiring the application uses.

**What this slice does not do.**

* `runtime.inventory` (the deterministic workload capability) still lists names inside an authorized
  root by depth without consulting the deny list. It is authorized per named root and its report is
  bounded, but a denied subfolder's *names* are still reachable through it. Recorded as a finding,
  not fixed here: it is a different module with its own contract, and the slice that fixes it should
  thread the same `DenySet` through `rc_core::inventory`.
* The per-file skips are counted in the tool result but are not separate audit events; the search
  call itself is audited by the broker as one `Read` with its grant.
* Reusable Craft task grants — the other half of the handoff's next step — are untouched.

One full `-p rc-core --lib` run reported two failures in `auth_guard` immediately after compilation;
five further runs of the same binary and three focused runs of the module all passed. It is recorded
as an unreproduced flake rather than as a pass. Later in the same session two linking failures
(`undefined hidden symbol`, from `rust-lld`/`collect2`) appeared in `-p rcommander --lib` after two
background `cargo test` jobs had been killed mid-link; removing the stale artifacts of `rc-core`,
`rc-runtime` and `rcommander` resolved them and the suites passed. That is a build-artifact
consequence of interrupting a link, not a source change.

Linux x86-64, Rust/Cargo 1.97.1, isolated temporary profiles.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-core --lib developer` | 20 passed, 0 failed |
| `cargo test --locked -p rc-core --lib policy` | 26 passed, 0 failed |
| `cargo test --locked -p rc-runtime --lib native::developer` | 9 passed, 0 failed |
| `cargo test --locked -p rcommander --lib model::developer` | 13 passed, 0 failed |
| `cargo test --locked -p rcommander --lib` | 1,001 passed, 0 failed, 9 ignored |
| `cargo fmt --all --check` and `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo test --locked --workspace` | 3,701 passed, 0 failed, 30 ignored |
| `cargo test --locked --workspace --all-targets` | 3,678 passed, 0 failed, 30 ignored |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0, with the existing test-only warnings in `workload_exec` |

---

## 2026-12-13 — GridCraft file confinement verified on the nightly build

The installed stable GridCraft 0.20.0 rejects `--automation-read-root`.
The earlier stable test verified that a working directory alone permits
saving to a sibling directory. The installed CLI's separate
`sandbox-check` passed its Linux Landlock and seccomp self-test. That test
pertains to the separate sandbox command.

On Debian Linux x86-64 kernel 6.12.121, the official GridCraft prerelease
`v0.20.0-nightly.20261213.49062691675.1.g607466faeaf4` was extracted with
`dpkg-deb -x` into a temporary directory after checking the published SHA-256
`b2b231a1c1839d0b08dbf877c93bf2d8584612d6b8d420521776bcda403e5157`
for the Linux x86-64 package. The package was used directly from that
directory. Both binaries print `0.20.0`, so the release identifier and
configuration matter when judging support.
[Nightly release](https://github.com/storytold/gridcraft/releases/tag/v0.20.0-nightly.20261213.49062691675.1.g607466faeaf4).

The installed Craft gateway used a temporary `CRAFT_MCP_DIR/apps.json`
entry naming the extracted `gridcraft-nightly-cli` and the arguments
`mcp --headless --automation-read-root IN --automation-write-root OUT`.
`IN`, `OUT` and the unselected directory were separate siblings in a
disposable fixture. The headless application reported the expected roots.
[Pinned file-access documentation](https://github.com/storytold/gridcraft/blob/607466faeaf4303b6c1f81481f7290665e64154d/docs/mcp.md#restrict-file-access-to-a-folder).

| Fixture action | Actual result |
| --- | --- |
| Open the CSV in `IN` through the gateway | Opened |
| Open a CSV in the unselected directory | Read refused |
| Save through `save_workbook` in the read-only directory | Write refused, zero output files |
| Save through `execute_command` with `file.save` outside `OUT` | Write refused, zero output files |
| Save through `file.save` inside `OUT` | 4,043-byte workbook, read back with the installed stable `gridcraft-cli cat` |
| Start the nightly CLI with `--in` outside `IN` | Refused before MCP startup |
| Start with `--in` in `IN` and omit the write root | Cells read, save refused, zero output files |

These are application-level file controls for the tested headless build
and commands. Desktop, Windows, other commands and process-wide
confinement were outside this verification. Reusable grants still require
binding the tested app identity, configuration, file effects and task
resources through RCommander's broker.

---

## 2026-12-13 — Project grants bind to a reviewed local provider

Continued from `3bafc0d`. The project review names the canonical folder,
model, provider endpoint and routed connection ID when applicable. The
grant is added only to tool rounds for that exact binding. Ambient
application policy and tool rounds for other providers carry no project
grant. Direct and routed chat pin the project conversation to the reviewed
provider. Project history stays private and bound when the folder is taken
back. Clearing or replacing the conversation releases its pin.

The original regression demonstrated that giving the project to the
assistant left the conversation public (exit 101). The replacement model
test now verifies the same model name at another endpoint gets neither the
tools nor the grant. The turn is refused before a request is started. A
routed fixture also checks the receipt for the approved connection and
verifies that selecting a second connection with the same model and URL
sends it no request. Changing the provider while the review is open requires
a new review.

A separate regression in this slice reproduced a project test command
running without execution approval in the User profile (exit 101). The
project runner now asks for an execution approval when there is no existing
execution permission. The question includes the exact command. The test
observes no marker file when the question goes unanswered and a marker
after separately allowing execution.

| Command (isolated profile, Linux x86-64, Rust 1.97.1) | Result |
| --- | --- |
| `cargo test --locked -p rcommander --lib model::developer` | 12 passed |
| `cargo test --locked -p rcommander --lib a_routed_project_keeps_its_reviewed_connection_even_with_an_equal_model_name` | 1 passed |
| `RCOMMANDER_LIVE_CRAFT=1 cargo test --locked -p rcommander --lib craft_live -- --ignored --nocapture` | 8 passed, no skips |
| `cargo test --locked --workspace` | 3,695 passed, 0 failed, 30 ignored |
| `cargo test --locked --workspace --all-targets` | 3,672 passed, 0 failed, 30 ignored |
| `cargo fmt --all --check` and `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 with the existing test-only warnings in `rc-core`, `rc-agent` and `rc-runtime` |

Hosted Quality gates for `f2d68ab` were in progress at handoff.
[GitHub Actions run 49095401777](https://github.com/afrowaveltd/RCommander/actions/runs/49095401777).

The connection tests use local scripted providers. Live inference, native
Windows GUI acceptance, and per-resource policy enforcement for project
reads remain open.

---

## 2026-12-13 — Reviewed offer for a missing Craft application (TR.3)

Continued from `1fb7300`. A missing-registration or missing-executable
response to an approved local Craft lookup can offer a reviewed application
in chat. The local catalogue covers PdfCraft, GridCraft, WordCraft, DeckCraft
and PhotoCraft. It supplies official Launcher and project links, visible
ArtCraft attribution, reviewed Linux and Windows x64 release assets and
a pointer to native F3 preview. **Not now** remembers the choice in memory
for this run. The offer itself leaves files and settings untouched.

The explicit **Check app access** action uses the existing broker and asks
before refreshing a live gateway. It lists registrations, asks only the
named app for a tool and rereads the live list. Registration alone never
produces a verified-ready result. Probe failures keep the offer visible.

The live test initially failed with a missing-app response and no offer
(exit 101). A second failure caught cancellation of the retained connection
when the completed check was dropped. The corrected test declines PdfCraft,
compares the unchanged temporary registry and profile dirty state, registers
the installed app in that fixture, confirms refresh and describes `doc_open`
through the verified session. The live Craft suite passed all eight cases
on Linux. `cargo test --locked -p rc-core --lib capabilities::acquisition`
passed one case and `cargo test --locked -p rcommander --test i18n_keys`
passed five on Rust 1.97.1. The test simulated registration with a real
installed binary. The official Launcher install UI and native Windows were
outside the live test.

Reviewed package references came from the tagged workspaces and release API
on 2026-12-13. [ArtCraft Launcher](https://github.com/storytold/craft-launcher#downloads),
[PdfCraft](https://github.com/storytold/pdfcraft/releases/tag/v0.23.2),
[GridCraft](https://github.com/storytold/gridcraft/releases/tag/v0.20.0),
[WordCraft](https://github.com/storytold/wordcraft/releases/tag/v0.21.0),
[DeckCraft](https://github.com/storytold/deckcraft/releases/tag/v0.20.0)
and [PhotoCraft](https://github.com/storytold/photocraft/releases/tag/v0.24.6).

---

## 2026-12-13 — Confirm before closing live MCP work (TR.3)

Continued from `bd059c8`. Clearing chat, ending a named session from MCP
settings and closing the main window now use the same confirmation. Keeping
the session open preserves the transcript and allows a save. The model asks
the owner to finish or stop an active answer before closing its connections.
A changed server configuration holds the previous session open until the
owner can end it explicitly.

The regression on the previous code failed because clearing chat dropped the
live session immediately (exit 101). The stdio suite passed 22 tests after the
change. Seven opt-in Craft cases passed on Linux with the installed apps.
The GridCraft case opened a workbook, declined the close, edited it in the
same session and saved it. The standalone CLI read back all three columns.
Commands used an isolated profile with Rust 1.97.1. The native window
close gesture and forced process termination have separate behavior and
were not part of live Craft acceptance.

---

## 2026-12-13 — PdfCraft dispatcher checks command parameters (partial TR.3)

Continued from `6f2ffb2` on `development/saturday-workspace-followup`.
Installed PdfCraft 0.23.2 publishes a JSON Schema and the implementing tool
in its `command_list` response. The list reports `page.insert_blank` as
unavailable without an open document ID in the query, even when a document
is already open. Direct and dispatched calls agreed on required arguments,
types and the lower page bound. The dispatcher accepted an extra key and
returned a warning. GridCraft 0.20.0 supplied parameter prose in its list.

The chat loop binds the catalogue to the approved listing tool and the
arguments that produced it. It can use the catalogue for a dispatcher
described later in the same answer. The transport checks PdfCraft command
parameters with the existing offline JSON Schema validator and binds
document-specific entries to the listed document. It preserves PdfCraft's
extra-key warnings. Before dispatch it checks the listing tool definition
again, reruns the same query on the dispatch connection and rejects changes
to the command's availability, parameter schema or implementing tool. The
general dispatcher still needs the ordinary broker approval. Only
`command_list` and `list_commands` results are used for catalogue rechecks.

The first live regression failed because its script exceeded the four-tool-
round ceiling. With the script corrected, the unmodified code produced zero
host-side refusals where the test required three (exit 101). With the
installed gateway and PdfCraft, RCommander now refuses missing, wrongly
typed and out-of-range parameters, plus a mismatched document ID.
The valid command produced one extra page and the expected extra-key
warning. Poppler read two pages in the saved file. A stdio fixture changes
the schema between the approval and dispatch and observes zero command
calls. Another fixture proves an unrelated tool returning catalogue-shaped
data runs only the one time the owner approved it.

| Command (isolated profile, Linux x86-64, Rust 1.97.1) | Result |
| --- | --- |
| `cargo test --locked -p rc-core --lib mcptools` | 28 passed |
| `cargo test --locked -p rc-runtime --lib broker` | 31 passed |
| `cargo test --locked -p rcommander --lib stdio_tests` | 22 passed |
| `RCOMMANDER_LIVE_CRAFT=1 cargo test --locked -p rcommander --lib craft_live -- --ignored --nocapture` | 7 passed, no skips |
| `cargo test --locked --workspace` | 3,691 passed, 0 failed, 29 ignored |
| `cargo test --locked --workspace --all-targets` | 3,668 passed, 0 failed, 29 ignored |
| `cargo fmt --all --check` and `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 with the same test-only warnings in `rc-core`, `rc-agent` and `rc-runtime` as the preceding slice |

Hosted Quality gates for `30c111c` passed. Linux workspace, Windows
authentication guard and the Windows test build succeeded. Real SFTP
and UI snapshots were skipped by design.
[GitHub Actions run 49092423902](https://github.com/afrowaveltd/RCommander/actions/runs/49092423902).

The app's own schema and runtime checks still govern state-dependent bounds.
GridCraft's catalogue checks command IDs and availability. The gateway
protocol still uses consecutive requests for recheck and dispatch, so the
peer can change between them. The real Craft evidence is Linux x86-64.
The missing-application offer and reusable Craft grants remain open.

---

## 2026-12-13 — Project permissions end with the conversation (partial TR task authorization)

Continued from `10eb058` on `development/saturday-workspace-followup`.
The folder grant uses the existing policy and tool broker. Clearing the
conversation, importing a transcript, starting a public or workspace
conversation, restoring a workspace, revoking agent grants or refreshing
security policy withdraws that grant. The application invalidates the old
tool rounds before revocation, removes the project tools from the next
round and records the reason in the audit. A fresh task can grant the folder
again. Work already admitted to the transport can finish.

The regression reproduced a surviving grant after **Clear chat** at
`10eb058` with the test applied (0 passed, 1 failed, exit 101). After the
change the project suite passed, including a real broker refusal of an
explicitly denied patch with the source file byte-identical.

| Command (isolated profile, Linux x86-64, Rust 1.97.1) | Result |
| --- | --- |
| `cargo test --locked -p rcommander --lib model::developer` | 9 passed |
| `RCOMMANDER_LIVE_CRAFT=1 cargo test --locked -p rcommander --lib craft_live -- --ignored --nocapture` | 6 passed, no skips |
| `cargo test --locked --workspace` | 3,689 passed, 0 failed, 28 ignored |
| `cargo test --locked --workspace --all-targets` | 3,666 passed, 0 failed, 28 ignored |
| `cargo fmt --all --check` and `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 with test-only warnings in `rc-core`, `rc-agent` and `rc-runtime` |

The installed GridCraft 0.20.0 accepted an absolute `file.save` path outside
its selected working directory and its CLI read the resulting workbook back.
Both directories belonged to the same disposable fixture. The app's working
directory is therefore insufficient confinement for a reusable Craft task
grant. Craft still requests individual approvals. The six existing live
Craft cases passed through the real gateway and temporary app list, with no
test skips.

The native project grant satisfies the lifetime check in the application
model. Caller and provider binding, per-resource policy checks on recursive
project reads and reusable Craft authorization remain open. No live model or
native Windows Craft session was used.

---

## 2026-12-12 — TR.3 sessions belong to the work, not to one answer (partial)

Continued from `689b148`. The previous slice showed that a connection per call loses the app's
state. This one gives the session the lifetime the work has, and the owner's own example —
*create a table, look at it, ask for another column in the next message, then save* — runs against
the real GridCraft.

**What a session is now.** The registry moved from the per-answer transport onto the model
(`Model::mcp_sessions`), so a second message reuses the app session the first one opened instead of
starting a new app process with nothing open. Measured: three messages, one `initialize`, the
workbook still open in message two, and the saved file read back by a **different program**
(`gridcraft-cli cat`): `Item Qty Note | Pens 4 blue | Paper 7 white`.

- **Identity and state.** Each live session records the server it belongs to, when it was opened,
  when it was last used and how many calls it has answered. The MCP page's server line says a live
  session is open, with that count, so the state is visible where the owner configures the server.
- **Ending it.** `Model::end_mcp_sessions(server)` closes one session or all of them, and clearing
  the conversation (`chat_clear`) ends them too: the app's server stops when its last client goes
  away, so the work ends with the conversation instead of running for nobody.
- **A lost connection is told apart from a tool answering "no".** An inner call that fails at the
  transport level loses the session, records the loss with the number of calls it had answered, and
  the conversation is told in words that make the consequence explicit: *the app session was lost,
  so anything it had open is gone: open a document again from its path before continuing*. A tool
  that merely reports an error leaves the session alone.
- **A new session is opened on demand**, never resurrected: after a loss the next call starts a
  fresh one, and the identifiers from the old one are not assumed to mean anything.

| Live case against the real suite | Result |
| --- | --- |
| Three messages, one GridCraft session: create a workbook and a table, inspect it, add a column in the next message, save in the third | The saved `.xlsx` (4,118 bytes) read back by `gridcraft-cli cat` with all three columns |
| Fixture: two answers reuse one session; clearing the conversation ends it and the next answer starts a new one | One `initialize` per working context, two after the clear |
| Fixture: the app goes away mid-answer | The transcript says the session was lost, the registry drops it with its call count, and the next message opens a new one |

| Command | Local result |
| --- | --- |
| `cargo test --locked -p rcommander --lib stdio_tests` | 20 passed |
| `RCOMMANDER_LIVE_CRAFT=1 … --lib craft_live -- --ignored` | 6 passed, real gateway and real apps |
| `cargo test --locked --workspace` | 3,688 passed, 0 failed, 28 ignored |
| `cargo test --locked --workspace --all-targets` | 3,665 passed, 0 failed, 28 ignored |
| `cargo fmt --all --check`, `cargo clippy … -D warnings`, MCP page and i18n suites | exit 0 |

Hosted verification passed on `a6a8ad9`
([run 49042981715](https://github.com/afrowaveltd/RCommander/actions/runs/49042981715)): Linux
workspace, Windows authentication guard and Windows test build succeeded; the optional SFTP and
snapshot jobs were skipped by design.

**The cost this exposes.** Continuing work re-asks: the reviews, the per-call approvals and the app's
command list are per answer, so the three-message workflow needed **16 approvals**. That is safe and
honest — every message is its own decision — but it is exactly what the plan's task-scoped
authorization is for, and it is the next step rather than something to hide.

**Honest limits.** A session belongs to the application's working context, not to a durable
workload: closing RCommander ends it, and there is no resume of another application's state after a
restart (the app process cannot be resurrected, only reopened from a path). Ending a session while
the app holds unsaved work discards that work; the page says a session is live, but no dialog yet
warns before ending one. Concurrent conversations share one registry per server, because one
application is one process. Nothing here was run on Windows.

---

## 2026-12-12 — TR.3 names and checks the command inside a generic dispatcher (partial)

Continued from `5e08a50`. The plan asks for the nested app/tool/arguments of a gateway call to be
validated **per operation**, and the real suite shows why: next to their typed tools, the apps
publish a dispatcher that runs *any* command by id — PdfCraft `command_run` (id field `id`),
WordCraft `execute`, GridCraft `execute_command`, DeckCraft `run_command` (id field `command`) and
`batch`, plus DeckCraft `call_app` (`method`) — and each app publishes its command list under a
different tool name (`command_list`, `list_commands`). PdfCraft alone publishes 217 tools, and the
gateway's search returns at most 50 per query, so "approve the dispatcher" and "approve what it
runs" were two different decisions with only the first one being asked.

**What is now named and checked.**

- **The shape.** `DispatchShape::detect(tool, schema)` reads the *published schema*: exactly one
  required member that names the operation, plus an optional object of parameters, or an array of
  such items for a batch. It also requires a dispatch word in the tool's own name, because
  `doc_open` takes exactly one required string too — and reading a path as a command id would refuse
  an ordinary call. The description is never read: the app's author writes it.
- **The operations.** `NestedOperation` is one command id and its parameters. Ids are validated as
  identifiers (a path or a free-text command is refused before anything is sent), and a batch is
  bounded to 32 items.
- **The app's list.** `CommandCatalogue` is parsed from what the app's own listing tool returned —
  a bare array or one under `commands`, entries `{id, label, params (prose), enabled}` — bounded to
  2,048 commands and 256 KiB, and fingerprinted over `id:enabled`. It is another application's data:
  it is used only to answer "does this command exist, and can it run now?", never to authorize.
- **The decision.** The broker names every command in the question (`It runs the command “cell.set”
  (Enter text)`), refuses a command the app does not publish or marks unavailable **before** the
  transport is reached, refuses a dispatcher call whose commands could not be resolved, and records
  the ids in the audit note (`… commands [cell.set]`). A dispatcher call whose list was never read
  still asks, and says in the question that the command could not be checked.
- **The dispatch.** Immediately before running, the transport reads the app's command list **again
  on the same session** and refuses with `StaleNestedDefinition` if a named command is gone or
  disabled — the same version-bound rule the definition already follows, one level down. An
  invented `sheet.deleteEverything` therefore never reaches the app.

**Test-first evidence.** The dispatcher fixture tests failed twice against my own first draft, and
both failures were real defects: the app's list was not bound at all (the guard tested the wrong
condition), and the app's answer to a description was served from the wrong queue entry, so the
transport's re-check saw the wrong tool. Both are covered now by the fixture peer's per-tool
descriptions and per-tool answers.

| Live case against the real suite | Result |
| --- | --- |
| GridCraft: read the app's real command list, then run `file.new` and `file.save` through `execute_command` | A real 3,978-byte `.xlsx` written into the configured output root |
| GridCraft: a command the list does not publish (`sheet.deleteEverything`) | Refused before any request; the app never saw it |
| PdfCraft: real text extraction through the reviewed route | 51 characters, 4 questions |
| PdfCraft: real OCR of an image-only page, saved and read back by poppler | 29 characters, verified by a different program |
| WordCraft started without its automation roots (a real configuration fault) | The app's own words reach the transcript — `WordCraft did not start its MCP server: the app closed its MCP connection` — and the answer continues instead of failing |

| Command | Local result |
| --- | --- |
| `cargo test --locked -p rc-core --lib mcptools` | 32 passed |
| `cargo test --locked -p rc-runtime --lib broker` | 31 passed |
| `cargo test --locked -p rcommander --lib stdio_tests` | 18 passed |
| `RCOMMANDER_LIVE_CRAFT=1 … --lib craft_live -- --ignored` | 4 passed, real gateway and real apps |
| `cargo test --locked --workspace` | 3,686 passed, 0 failed, 26 ignored |
| `cargo test --locked --workspace --all-targets` | 3,663 passed, 0 failed, 26 ignored |
| `cargo fmt --all --check`, `cargo clippy … -D warnings`, release build, Windows GNU all-targets check | exit 0 |

Hosted verification passed on `02fa558`
([run 49039133005](https://github.com/afrowaveltd/RCommander/actions/runs/49039133005)): the Linux
workspace job, the Windows authentication guard and the Windows test build all succeeded, and the
optional real-SFTP and headless-snapshot jobs were skipped by design. The live Craft tests are not
part of CI — they need the installed suite — so CI proves compilation, the fixture suite and the
Windows build, not a run of a real app.

**Honest gaps.** The catalogue gives parameter *prose* (`{cell, input}`, `{path}`), not a schema, so
the command id and its availability are validated while the parameter object is not. A dispatcher
call whose list this answer never read is not refused: it asks, and the question says the command is
unchecked. The check catches an invented or renamed command and a command the app disabled; it does
not make a malicious app's own list trustworthy, and it does not classify what an unknown command id
does — that stays this application's estimate, which is why a dispatcher always asks and always
implies execution. Still unverified on Windows.

---

## 2026-12-12 — TR.3 live acceptance against the installed Craft suite (partial)

Continued from `ad3d544`. The previous slice was verified with a shell fixture; this one runs the
**real** thing on this machine, and the first thing it found was a defect the fixture could not
show.

**The environment, and what was not touched.** The installed suite (gateway `craft-ai-mcp` 0.1.0;
PdfCraft 0.23.2, WordCraft 0.21.0, GridCraft 0.20.0, DeckCraft 0.20.0, PhotoCraft 0.24.6) is
reached through a **temporary app list**: `CRAFT_MCP_DIR` points at a directory this test writes,
so the owner's ArtCraft Launcher state and its AI-agent switch are never modified — that switch is
the person's consent, and it is not RCommander's to flip (the plan requires exactly that). Each app
is given `--automation-read-root`/`--automation-write-root` inside the test's temporary directory,
and the app's own path check was exercised: opening a path outside those roots answers
`automation path rejected: outside the read root`.

**Defect found and fixed: a connection per call destroyed the app's state.** The chat transport
opened one MCP connection per tool call. For a server that answers from its arguments alone that is
invisible; for these applications it is fatal, because they hand out a document id in one call and
act on that document in the next. Measured on PdfCraft through the real gateway: `doc_open` on one
connection returns document 1, and `doc_list` on the next connection returns `{"documents": []}`.
No multi-step workflow — open, read, OCR, save — could ever have worked. The transport now keeps
**one session per server for one answer** (the transport is created per answer, so the app's server
is stopped when the answer ends), asks for the live tool list again on a reused session
(`McpClient::refresh_tools`, so the definition check judges the server's *current* definitions
rather than the ones it published when the answer began), drops a session whose call failed, and
starts a new one when the configuration changed.

**Real acceptance, opt-in.** `crates/rcommander/src/model/craft_live_tests.rs` drives RCommander's
own discovery, review, approval, broker and transport against the real gateway and PdfCraft:

```sh
RCOMMANDER_LIVE_CRAFT=1 cargo test --locked -p rcommander --lib craft_live -- --ignored --nocapture
```

| Live case | Result |
| --- | --- |
| A real text PDF (made by WordCraft) opened and read through describe → review → approval → call | 51 characters extracted, 4 questions, `Craft nested target` in the audit |
| A real image-only PDF (Ghostscript rasterised, `pdftotext` confirms no text layer) OCRed by PdfCraft, saved, then read by poppler | OCR text present in the saved file, verified by a different program (29 characters) |
| A nested call nobody described, and a call whose arguments contradict the reviewed schema | refused before the app saw anything: `arguments do not match the MCP tool input schema` |

The fixture tests stay as they were, with one adaptation: a fixture peer can now answer several
requests with their own ids, because one session sends several. A new fixture test pins the session
rule — two calls of one answer share one session, and a new answer opens its own.

**What the real tools showed about the next step.** Every suite app publishes a *generic command
dispatcher* beside its typed tools: `pdfcraft/command_run` (id field `id`), `wordcraft/execute`,
`gridcraft/execute_command` and `deckcraft/run_command` (id field `command`), plus
`deckcraft/batch` and `deckcraft/call_app` (`method`), and each app publishes a catalogue through a
differently named tool (`command_list`, `list_commands`). PdfCraft alone publishes 217 tools; the
gateway's search returns at most 50 per query. So the plan's "validate each nested operation" needs
a shape-based recognizer and a reviewed command catalogue, not a per-app special case. That is the
next slice, and the real catalogues are now in hand: `{id, label, menu, params (prose), enabled}`.

**Honest limits.** A session lasts one answer, not one chat session, so a document opened in one
message is not open in the next; the model has to open it again with its path, which the transcript
still holds. The live tests need the installed suite, WordCraft for the text PDF, Ghostscript for
the rasterised page and poppler for the independent check; each test skips with the reason when one
is missing. Nothing here was run on Windows.

| Command | Local result |
| --- | --- |
| `cargo test --locked -p rcommander --lib stdio_tests` | 15 passed |
| `RCOMMANDER_LIVE_CRAFT=1 … --lib craft_live -- --ignored` | 3 passed, real gateway and real apps |
| `cargo test --locked --workspace` | 3,670 passed, 0 failed, 25 ignored |
| `cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |

---

## 2026-12-12 — TR.3 nested Craft execution, bound to a reviewed definition (partial)

Continued from `39c9ebf` on `development/saturday-workspace-followup`. The gateway's
generic dispatcher `craft_call_tool` now runs one app tool — and only the definition a
person reviewed in the same request.

**Why the binding is the work, not a formality.** Reviewed upstream at `145a4f1c9c6b`:
`Hub::call_tool` checks that the app still publishes a tool *by name* and then dispatches
(`crates/app/ai-mcp/src/apps/mod.rs`). An app that restarts between a description and a
call may answer with a different definition, and the gateway would run it. Approving the
gateway therefore says nothing about what it would run, so the reviewed definition now
travels from the description to the dispatch:

- **The catalogue.** `craft_call_tool` is offered as a question. `GatewayTool::Call`
  refuses a standing `allow` (so no profile can authorize every app tool the gateway
  publishes with one click) and a `ReadOnly` server trust still denies all three gateway
  operations.
- **The review.** A successful `craft_describe_tool` in the same answer is reviewed by
  `craft::NestedTarget::review`: the app's own JSON is shape-checked, bounded to 16 KiB,
  fingerprinted with the catalogue's own definition hash, and its danger is estimated
  from the name and schema, never from the app's description. At most eight reviews are
  held per answer, and they do not survive the request.
- **The decision.** A dispatcher call with no review for the app tool it names is denied
  before any request is sent; a review naming a different app tool is denied; a
  `timeoutSeconds` member is refused, because upstream stops the app's server when one
  expires and loses unsaved work. Every nested call needs `ApprovalDecision::Once`,
  implies `Operation::Execute` (the sandbox profile refuses it), and is audited as
  `Craft nested target <hash of app/tool@revision>`.
- **The dispatch.** The transport validates the app's arguments against the *reviewed*
  schema, opens one connection, asks the gateway to describe that tool again, refuses
  with `DenialReason::StaleNestedDefinition` unless the fingerprint is identical, and
  sends `{app, tool, arguments}` taken from the reviewed definition. The model supplies
  only the argument object.

**What this does not close.** The gateway protocol carries no revision, so the check
narrows the window to two consecutive requests of one client session; it cannot remove
it. A generic command tool (PhotoCraft's `run_command` style) is estimated as destructive
and asks, but its inner command is not validated per operation — the plan's "validate
each nested operation" stays open. Real Craft acceptance was not run, and nothing here is
verified on Windows.

**Test-first evidence.** With the review type in place and the decision not yet wired,
five of the six new broker tests failed: a reviewed nested call returned `Denied` instead
of `NeedsApproval`, a standing `allow` still let it run, the sandbox profile denied with
the wrong reason, the timeout was not refused, and no audit scope was recorded. The
isolated stdio fixture then reproduced the rest without a real app: its peer answers
`craft_describe_tool` from a queue, so the model's description and the transport's
re-check can disagree on one gateway. Three fixture tests failed against that state (the
dispatch ran, and the changed definition did not exist yet).

| Command | Local result |
| --- | --- |
| `cargo test --locked -p rc-core --lib mcptools` | 19 passed |
| `cargo test --locked -p rc-runtime --lib broker` | 27 passed |
| `cargo test --locked -p rcommander --lib stdio_tests` | 14 passed |
| `rcommander --test ui_smoke the_mcp_page` | 5 passed |
| `cargo test --locked -p rc-i18n` | 68 + 5 + 10 passed |
| `rcommander --test i18n_keys` | 5 passed |
| `cargo test --locked --workspace` | 3,669 passed, 0 failed, 22 ignored |
| `cargo test --locked --workspace --all-targets` | 3,646 passed, 0 failed, 22 ignored |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets` | exit 0, cross-check only |

The MCP settings page itself is exercised in-process by the egui harness: a saved
catalogue that marked all three gateway tools read-only and allowed, on a trusted server,
renders the dispatcher with **ask** selected, no *allow* control at all, and the Craft
credit beside the tools. That is the same claim the previous slice checked in a desktop
session, now computed by a test rather than a screenshot.

The implementation author ran these on Linux x86-64 with Rust and Cargo 1.97.1 and an
isolated profile. The 22 ignored entries are opt-in fixtures and the provider recovery
child helper. `agent.tool.craft_nested` was added in EN, CS and AR in both locale trees,
which are byte-identical here.

Hosted verification passed on `e216113`
([run 49032270878](https://github.com/afrowaveltd/RCommander/actions/runs/49032270878)):
the Linux workspace job, the Windows authentication guard and the Windows test build all
succeeded; the optional real-SFTP and headless-snapshot jobs were skipped by design. That
is hosted compilation and testing of this source, not a run of a real Craft gateway.

---

## 2026-12-12 — TR.3 Craft lookup approval (partial)

Continued from `7455859` on `development/saturday-workspace-followup`.
Broker-routed `craft_find_tools` and `craft_describe_tool` count as
execution and each requires one-time approval. Search selects one named app.
The approval shows the requested app, or app and tool for a description.
The broker applies the profile ceiling and explicit denies, and correlates
approval and denial records with a hash of the lookup target. The hash omits
the search query and other arguments.
The host recognizes these wire names even under a different configured server
alias. The MCP transport still checks the exact live gateway definition
before forwarding an approved lookup.

The MCP catalogue and chat offer use this rule for existing saved definitions,
including old records with standing approval. The chat can offer a lookup
with a one-time decision, and the MCP trust views display the effective
settings and link to the Craft gateway project. The broker denies the raw
`craft_call_tool` dispatch while the application cannot bind the reviewed
nested definition to the call.

**Upstream contract, reviewed 2026-12-12.** At revision `145a4f1c9c6b`, a
tool lookup can start an app server. An unscoped search can start every
configured app. The gateway normalizes the app ID, and the registry
specifies the ID alphabet and length. Nested execution checks the app's tool
list for a name even if the app restarts between lookup and dispatch.
[Gateway implementation](https://github.com/storytold/craft-ai-integrations/blob/145a4f1c9c6bdee4dc08fea5b7f8396ca11940f3/crates/app/ai-mcp/src/apps/mod.rs)
[Gateway tool definitions](https://github.com/storytold/craft-ai-integrations/blob/145a4f1c9c6bdee4dc08fea5b7f8396ca11940f3/crates/app/ai-mcp/src/apps/tools.rs)
[Craft app registry](https://github.com/storytold/craft-ai-integrations/blob/145a4f1c9c6bdee4dc08fea5b7f8396ca11940f3/crates/app/ai-agents/src/lib.rs)
[MCP tool names](https://modelcontextprotocol.io/specification/2025-11-25/server/tools#tool-names)

**Test-first evidence.** Both broker tests failed on the original code.
A standing allowance reached the transport as a read, and a search without
an app reached it too. The broker tests now cover approval, the execution
ceiling, explicit denial, fan-out and raw nested dispatch. A real, isolated
stdio fixture with inert responses exercises chat, the catalogue and the
live definition check. After three questions on one gateway, only the one
approved lookup appears in the peer's call log. The other app is declined
and a standing answer to a later lookup gives no approval.

| Command | Local result |
| --- | --- |
| `cargo test --locked -p rc-core --lib mcptools` | 13 passed |
| `cargo test --locked -p rc-runtime --lib broker` | 20 passed |
| `cargo test --locked -p rcommander --lib model::toolchat` | 71 passed |
| `cargo test --locked -p rc-i18n` | 83 passed |
| `cargo test --locked --workspace` | 3,651 passed, 0 failed, 22 ignored |
| `cargo test --locked --workspace --all-targets` | 3,628 passed, 0 failed, 22 ignored |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets -j 12` | exit 0, cross-check |

The implementation author ran the local checks on Linux x86-64 with Rust
and Cargo 1.97.1 and isolated profiles. The 22 ignored entries are opt-in
fixtures and the provider recovery child helper.

**Native Linux UI.** The release binary at `39c9ebf` opened Czech MCP
settings in an isolated Xvfb session. A seeded legacy catalogue marked
all three gateway tools read-only and allowed. The settings displayed
search and description as asking and the raw dispatcher as denied. The
Craft project credit was visible. The test used saved records and a
local profile with no configured gateway process.
An additional desktop chat smoke with an inert loopback provider stopped
at the verified-local-model gate. It recorded zero inference requests and
zero MCP tool calls. The approval dialog state is verified by the stdio
fixture above.

The fixture runs the MCP protocol against a local test peer. TR.3 still
needs a nested execution route with revision binding, resource checks and
real Craft acceptance. The human-operated MCP panel has a direct Run action
outside the chat broker.

---

## 2026-12-12 — Windows provider recovery fixtures compile again

The Windows GNU all-targets check at `7d14b6f` reproduced errors E0433 and
E0599 in `provider_recovery.rs`. Both shell fixtures imported Unix file
permissions in a test target shared with Windows. The source originated in
`bb7c9399`.

The test binary now serves as the fixture executable on both platforms.
Ollama's generated `serve` command selects a single bounded child test.
The application's supervisor owns that process. Strata's unsupported
profile-list arguments still produce a failed planning attempt. The 13
existing scenario assertions remain in place. Only the recovery test launches
the helper. The harness marks it ignored during ordinary suite runs.
The Windows authentication job now runs the integration target with native MSVC.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rcommander --test provider_recovery` | 13 passed, 1 child-only helper |
| `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets -j 12` | exit 0, cross-check |
| `cargo test --locked --workspace` | 3,647 passed, 0 failed, 22 ignored |
| `cargo test --locked --workspace --all-targets` | 3,624 passed, 0 failed, 22 ignored |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

These are author-run local checks on Linux x86-64 with Rust and Cargo
1.97.1 and separate temporary profiles. The extra ignored entry is the
child-only fixture.

Hosted verification succeeded on `a5fc1cb32262e039bb82a98992d179688ee0dae7`.
The Windows authentication job reported 13 recovery scenarios passed and one
child-only fixture ignored. The Windows test build and Linux workspace also
passed. The optional live SFTP and UI snapshot jobs were skipped. The earlier
dispatch for `7d14b6f` was superseded by this run.
[Quality gates 49020617227](https://github.com/afrowaveltd/RCommander/actions/runs/49020617227)
[Native Windows job](https://github.com/afrowaveltd/RCommander/actions/runs/49020617227/job/150781199610)

---

## 2026-12-12 — TR.3 manual PDF OCR offer (partial)

Continued after DeepSeek's TR.2 handoff at `8a74702` on
`development/saturday-workspace-followup`. For an x86-64 Linux or Windows
PDF page without a text layer, F3 Text offers **OCR options** with the pinned
release, package, download size, license and linked author credit. The
decline button closes the offer. An explicitly activated link emits only its
fixed project or release URL. The approved document reader includes the same
reference for a PDF range without text. In tool discovery,
`find_capabilities({"goal":"pdf.ocr"})` returns the reference as manual
acquisition with `callable: false`. An unsupported target gets
`no_reviewed_offer`. Ordinary searches and the chat offer limit retain their
existing contracts.

The shared `rc-core::capabilities::acquisition` record holds release metadata.
F3 uses the existing text reader and explicit hyperlinks. The decline test
observes zero URL requests, byte-identical input and identical settings.

**Upstream evidence, reviewed 2026-12-12.** The
[pinned PdfCraft README](https://github.com/storytold/pdfcraft/blob/v0.23.2/README.md)
describes built-in desktop Scan & OCR and credits the ArtCraft Team and
contributors under MIT OR Apache-2.0. The official
[release v0.23.2](https://github.com/storytold/pdfcraft/releases/tag/v0.23.2)
was published 2026-12-02 and points to
`1955e5635f37405e001a086eb00f06762d3296a7`. The
[release metadata](https://api.github.com/repos/storytold/pdfcraft/releases/tags/v0.23.2)
reports 151,304,696 bytes for the Linux x86-64 AppImage and 165,738,879 bytes
for the Windows x64 portable ZIP. The pinned README lists glibc 2.35 or later
for Linux x86-64 and explains that the Windows portable build keeps its
settings beside the executable. Extracted disk usage, local readiness and
OCR execution were not measured.
[Linux requirements](https://github.com/storytold/pdfcraft/blob/v0.23.2/README.md#linux)
[Windows portable behavior](https://github.com/storytold/pdfcraft/blob/v0.23.2/README.md#windows)

**Test-first evidence.** The discovery test initially rejected `goal`, F3
timed out waiting for **OCR options**, and the approved document read returned
no acquisition record. Each passed after its production change. The F3 harness
uses Poppler 25.03.0 on Linux and compares the fixture bytes, settings and
egress grants. It also checks the browser commands and exact targets for
explicit clicks. Text-bearing PDFs retain their ordinary text path.

Local checks use Linux x86-64, Rust and Cargo 1.97.1, and isolated
`RCOMMANDER_CONFIG_DIR` profiles. The implementation author ran the checks.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-core --lib capabilities` | 21 passed |
| `cargo test --locked -p rc-runtime --lib native::discovery` | 14 passed |
| `cargo test --locked -p rcommander --lib ui::viewer_window` | 11 passed |
| `cargo test --locked -p rcommander --lib model::toolchat` | 70 passed |
| `cargo test --locked -p rc-i18n` | 83 passed |
| `cargo test --locked --workspace` | 3,647 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,624 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

The workspace counts include 21 opt-in integration and snapshot tests
ignored by default. The Windows GNU all-targets check at `7d14b6f` found the
provider recovery test build error documented above. The combined code at
`a5fc1cb` includes the fixture repair and passed the hosted gates.

**Native Linux acceptance.** The release executable at `7d14b6f` used an
isolated Xvfb profile and a Ghostscript-generated PDF containing one image
and zero extractable text. F3 rendered the scan, Text showed the no-text
message, and OCR options displayed PdfCraft with credit, its package and both
links. Declining returned to the Text view. The input and profile settings
compared byte for byte. The author verified the window captures.

**Open.** TR.3's nested Craft MCP operations still need a verified broker
decision for each operation. Installation and document disclosure remain
independent effects. The recommendation is a manual desktop option based on
release metadata. Native Windows preview of the offer and PdfCraft OCR
execution remain unverified.

---

## 2026-12-12 — TR.2 execution is its own effect (partial)

Continued from `45856d0` on `development/saturday-workspace-followup`. A task
can now run the project's own build or test command, and only that.

The command list is **detected from the project's own manifests** — `Cargo.toml`,
`Makefile`, `package.json`, `pyproject.toml`, `go.mod` at the scope root — and
fixed: six entries in a closed table, each a program and its exact arguments.
A model names an identity (`cargo-test`), never a program line, so no argument
can be invented at call time. No shell is involved, the working directory is the
scope root, output is bounded to 8 KiB per stream with the flood drained so a
chatty child is not left blocked, and the run is stopped at its deadline
(default 120 s, ceiling 600 s). A project that declares nothing has **no
runner offered at all**, rather than a tool that could only answer "nothing
here".

Authorization is separate from the folder grant, as the plan requires: the run
tool declares `Operation::Execute`, so it goes through the profile ceiling and
the owner's approval for execution. A sandbox profile is refused before anything
is spawned; the owner's own profile plus one approval for this run is what makes
a command possible, and granting a folder for reading and writing does not
supply it. The tool is offered as `Destructive`, and it declares the exact
command line so the question and the audit name what would run.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-core developer` | 18 passed, 0 failed |
| `cargo test --locked -p rc-runtime native` | 32 passed, 0 failed |
| `cargo test --locked -p rcommander --lib model::developer` | 8 passed, 0 failed |
| `cargo test --locked --workspace` | 3,643 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,620 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0, cross-check |

Hosted verification passed on `c3c0001`:
[run 49013407791](https://github.com/afrowaveltd/RCommander/actions/runs/49013407791) —
Linux workspace, the Windows authentication guard and the Windows test build all
succeeded; the optional live-SFTP and UI-snapshot jobs were skipped by design.

**A hang this slice fixed in its own code.** The first implementation read each
pipe once and stopped at the cap, which left a program that prints more than the
cap blocked on a full pipe and waiting for a deadline it did not cause — the
suite took 30 s because of it. The reader now drains while keeping only the
capped prefix, and output is collected with a deadline instead of by joining, so
a killed program that left a grandchild holding the pipe cannot turn a bounded
call into a hang. The focused suite went from 30 s to 1 s.

**Still open in TR.2.** The exit gate's "tested" is now real for a project whose
toolchain is installed, but no run of a *real* project's suite is recorded here:
the acceptance uses a reviewed fixture command on Unix, and the engine tests use
`sh`. Creation, deletion and renaming remain outside the scope; a Windows
execution path (where `make`, `npm` and friends resolve differently) is
unverified; and the command table is deliberately six entries long — a project
whose toolchain is not listed has no runner.

---

## 2026-12-12 — TR.2 the developer vertical reaches the model (partial)

Continued from `e621c59` on `development/saturday-workspace-followup`. The
owner can now hand one folder to a task and the model can work in it.

`Model::grant_developer_scope` (menu: *Let the assistant work in this folder*)
builds a `ProjectScope` from the folder the panel shows and records a **task
grant** — read, create and write, rooted at that folder, for this run — rather
than the any-root session approval the ordinary dialog leaves behind.
`revoke_developer_scope` (*Take the project back*) revokes it and removes the
tools. The four tools (`find_project_files`, `search_project`,
`read_project_lines`, `apply_project_patch`) appear in the offered list only
while a scope exists; every call still passes the same policy, question and
audit path as any other tool, and the patch tool is offered as `Mutating`.

A transport can now declare the effect of one call (`DeclaredEffect`: operation
plus canonical resource), so a task grant covers the path a tool names instead
of every mutation looking like an unnamed execution. A call that declares
nothing keeps the previous danger-based mapping.

**A defect the tests caught.** The shared `Arc<dyn ToolTransport>` forwarding
impl forwarded only the three methods that existed when it was written, so the
new declaration silently resolved to `None` for every call the application
made — the feature was inert while its unit tests passed against the inner
transport. The impl now forwards `declared_effect`, and a test pins that a
shared transport still declares what its inner one does.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-core developer` | 13 passed, 0 failed |
| `cargo test --locked -p rc-runtime native` | 32 passed, 0 failed |
| `cargo test --locked -p rcommander --lib model::developer` | 6 passed, 0 failed |
| `cargo test --locked -p rcommander --test i18n_keys --test command_inventory` | 5 + 5 passed |
| `cargo test --locked --workspace` | 3,635 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,612 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0, cross-check |

Hosted verification passed on `a42bc95`:
[run 48994845947](https://github.com/afrowaveltd/RCommander/actions/runs/48994845947) —
Linux workspace, the Windows authentication guard and the Windows test build all
succeeded, with the optional live-SFTP and UI-snapshot jobs skipped by design.

The acceptance the exit gate names is covered as far as this slice goes: the
fixture project is found, searched, read, patched and diffed, the other file in
it is byte-identical afterwards, a patch outside the scope is refused with the
file untouched, and the whole thing happens after **one** owner decision with
no further question inside the scope. Localisation is in EN/CS/AR in both
locale trees.

**Still open in TR.2.** Execution as its own effect (a scoped build/test with a
named toolchain) is deliberately absent, so "tested" in the exit gate is not
yet met; creation, deletion and renaming are outside the scope; renaming and
the multi-file patch case are untested; and no real model has driven this
end-to-end — the loop is exercised by a scripted reply sequence. A native
Windows run of the menu and scope is likewise unverified.

---

## 2026-12-12 — TR.2 the developer operations exist and are bounded (partial)

Continued from `63a9163` on `development/saturday-workspace-followup`.
`rc_core::developer` now holds the operations TR.2's exit gate names, without
yet offering them to a model. `ProjectScope` is canonical roots and an
identity — deliberately no operations, trust or approval — so confinement and
authorization stay in different places: every call is still decided by the
existing policy and broker, and this module cannot become a second permission
engine. A relative path resolves against the scope's own roots, not the
process working directory; `..`, an absolute path elsewhere and a symbolic
link out of the scope all fail; a tree walk follows no link and skips `.git`,
unreadable directories and binary files rather than failing the whole answer.

`find_files`, `search_content` and `read_lines` are the bounded developer
three, with every ceiling reported (`MAX_FIND_RESULTS` 200, `MAX_SEARCH_RESULTS`
100, `MAX_SCANNED_FILES` 5,000, 2 MiB per searched file, `MAX_READ_LINES` 400,
64 KiB per read). `read_lines` returns the whole file's revision, which is what
`apply_patch` requires back: an edit names the exact text it replaces, must
match exactly once, and is refused if the file is no longer that revision. The
write goes through the existing `Transaction`, so a verified backup exists
before anything is published, and the revision is re-checked at the rename. A
patch is all or nothing — an anchor that does not match leaves earlier edits
unapplied.

Reading and searching accept the legacy encodings the reader can decode (a
Czech cp1250 file is readable text); `apply_patch` writes only UTF-8, preserving
a BOM, and refuses anything else byte for byte. That asymmetry is deliberate:
refusing to write a file back faithfully is not the same as refusing to read it.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-core developer` | 13 passed, 0 failed |
| `cargo test --locked --workspace` | 3,621 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0, cross-check |
| `cargo test --locked --workspace --all-targets` | 3,598 passed, 0 failed, 21 ignored |

Hosted verification passed on the final tip `04ef4dc`:
[run 48981360967](https://github.com/afrowaveltd/RCommander/actions/runs/48981360967) —
Linux workspace, the Windows authentication guard and the Windows test build all
succeeded, with the optional live-SFTP and UI-snapshot jobs skipped by design.
An earlier dispatch on `f32312d` failed in the Linux job on the unrelated
search-cancellation test described below and was superseded.

The tests were written before the module and failed against it in three
defects worth naming: a relative path was resolved against the process
directory instead of the scope (every read in the fixture failed), and the
text gate rejected legacy-encoded files that the reader can decode perfectly
well. Both were fixed in the implementation, not worked around in the tests.

**A hosted-only failure this slice exposed.** The Linux job failed on
`crates/rcommander/tests/intelligent_search.rs::cancelling_a_search_delivers_no_further_results`,
which asserted that a cancelled search delivers *nothing*. The product does
not promise that: `cancel_search` shows what the search had already found and
reports why it stopped, and the unit test `a_cancelled_search_stops_quickly`
already pins the real rule ("at most the fixture's files"). On a fast runner
the walk finished before the cancel landed, so the test failed for a reason
that has nothing to do with the code. The integration test now asserts the
contract that exists — cancelling ends the walk, invents nothing, delivers no
result twice, and stays inside the searched tree — and was run twelve times
consecutively without a failure. The product behaviour was not changed.

**What is not done.** No model can reach these operations yet. The remaining
half of TR.2 is the vertical: a host decision that creates a scope, the four
native tools (`find_project_files`, `search_project`, `read_project_lines`,
`apply_project_patch`), the task-scoped grant that makes one bounded approval
cover a named root and its read/create/write operations, execution as its own
effect, and the acceptance the exit gate names — a synthetic project located,
read, patched, diffed and tested with unrelated files unchanged. Nothing here
should be described as a working developer tool until that exists.

---

## 2026-12-12 — TR.1 compact capability discovery (partial)

Continued from `5c9e069` on `development/saturday-workspace-followup`.
`rc_core::capabilities` is a deterministic index over the catalogue the
application already remembers. It answers two questions separately —
readiness (`ready`, `unverified`, `unreachable`) and authorization (`allow`,
`ask`, `deny`) — ranks an exact identity first, then an exact tool name, then
accumulated word matches, and breaks ties by identity. Payloads are bounded in
one place: at most 20 candidates per page, summaries at most 160 characters, a
schema larger than 16 KiB refused rather than truncated, and a cursor issued
for another catalogue refused rather than answered wrong.

`rc_runtime::native` exposes the index as two built-in tools,
`find_capabilities` and `describe_capability`. `rcommander::model::capabilities`
builds the records from the application's own tools and the remembered MCP
catalogue; the offered list uses the same source, so what a model can find and
what it was given cannot disagree. The pair is offered only when the catalogue
hides something — a tool past the 32-tool offer limit, or one whose definition
or server is unavailable — so an installation whose tools all fit pays nothing.
That rule was forced by evidence: offering both unconditionally pushed a
520-token working context over its budget in
`generation_preferences_reach_both_workers_and_reserve_the_real_output`.

Binding is the part with teeth. The describe tool's result is data; the
round's own index re-checks the exact revision, the owner's answer and
readiness before the tool joins the next round, so a transport's text is never
authority for what a tool means. A denied tool is never bound, a withdrawn
external catalogue stays withdrawn, and a bound tool is only *offered*: its
call still passes the same policy, question and audit. One answer may add at
most four this way (`MAX_BOUND_TOOLS`), because the limit that made the search
necessary must not also refuse what it found.

Tests were written before the implementation: 13 of the 17 first index tests
failed against a stub (empty pages, unknown binding). They now cover exact
identity precedence, deterministic ordering across insertion orders, tie-breaks,
keyword/category matching, readiness versus authorization, stale revisions,
stale cursors, paging without repeats, bounded pages, refused oversized
schemas, and immutability of search. The measurement test compares a compact
page with full-schema injection at 100 and 1,000 synthetic records.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-core capabilities` | 20 passed, 0 failed |
| `cargo test --locked -p rc-runtime native` | 24 passed, 0 failed |
| `cargo test --locked -p rcommander --lib model::toolchat` | 69 passed, 0 failed |
| `cargo test --locked -p rcommander --lib stdio_tests` | 9 passed, 0 failed, real stdio peer |
| `cargo test --locked --workspace` | 3,608 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,585 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0, cross-check |

Hosted verification passed on the final tip `63a9163`:
[run 48968520368](https://github.com/afrowaveltd/RCommander/actions/runs/48968520368) —
Linux workspace, the Windows authentication guard (13 steps) and the Windows
test build all succeeded; the optional live-SFTP and UI-snapshot jobs were
skipped by design. Two earlier dispatches on `ddb6471` and `7148ad2` were
cancelled by the workflow's own concurrency group and are not counted.

**Real peer.** `toolchat_stdio_tests::a_tool_past_the_offer_limit_is_found_described_and_called_on_a_real_stdio_server`
starts the existing isolated stdio peer with forty tools, so eleven cannot be
offered, then drives find → describe → call. The peer's own request log ends
with `tools/call`. That path did not exist before this slice: the tool was
never offered and nothing on the machine could name it.

**What this does not show.** No live model and no paid inference were used; the
"model" is a scripted reply sequence. Text-search ranking was validated on
synthetic catalogues and the recorded fixtures, not measured against a real
installation's tool names. Browsing is covered: a search with no words returns
the families the catalogue has, and a search that matches nothing names them, so
the vocabulary is never a guess. Still open in TR.1: the readiness evidence a
live server provides after a failed discovery, and the fuller capability record
the design note describes (modalities, effects, artifact outputs).

---

## 2026-12-12 — STAB.4 F3 displays Office and OpenDocument text (partial)

Continued from `7182f70` on `development/saturday-workspace-followup`.
F3 Preview and Source now display DOCX/ODT, XLSX/ODS and PPTX/ODP in
their own units. They use the same `rc_viewer::Document` as agent analysis.
The preview shows section and slide positions, sheet-range names and
selectable text. Refresh opens the current revision. Hex remains available
for the container. Document extraction is read-only and cancellable when the
viewer closes or reloads. The PDF text mode shares the same worker while PDF
rasterization keeps its existing renderer.

The first two F3 acceptance tests reproduced generic ZIP fallback and the
missing malformed-document diagnostic. After wiring the reader, all viewer
tests passed. The ODS fixture covers named cells in Source mode, and a
Poppler fixture covers the PDF text toggle. The hosted Windows job now runs
the three Office UI fixtures with native egui.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rcommander --lib ui::viewer_window` | 10 passed, 0 failed or ignored |
| `cargo test --locked --workspace` | 3,567 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,544 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0, cross-check |

**Real local UI.** The Linux x86_64 release executable opened F3 in a
temporary Xvfb display with isolated profiles. Writer, Calc and Impress
files generated by LibreOffice 26.8.3.1 were opened through the file panel.
The author inspected the rendered window captures and verified the Writer
section and Unicode text, Calc `Regions!A1:C2` and value/formula, and Impress
slide `1 of 2` with its first shape. A capture from `7182f70` showed the
same Writer file as a generic ZIP. The Calc capture exposed a positional
label that counted sheet ranges as sheets. A follow-up updated English,
Czech and Arabic and added a failing-then-passing heading check to the
viewer fixture. The fixture files and captures stayed outside the
repository.

Hosted verification of this combined revision passed afterwards:
[run 48964115255](https://github.com/afrowaveltd/RCommander/actions/runs/48964115255)
on `5c9e069`, including the Windows test build with the three Office preview
fixtures. Optional OCR, native Windows PDF runtime acceptance and
live-provider acceptance remain open. Office preview acceptance covers
extracted text and source positions.

---

## 2026-12-12 — STAB.4 workspace analysis resumes in document units (partial)

Continued from `0e0a2ec` on `development/saturday-workspace-followup`.
On Linux and Windows the same progressive reader now accepts supported
workspace copies, records the pending document range before model dispatch,
and confirms it only after the response matches the range and revision.
Restart recovery restores confirmed units and the last report's continuity
after checking the copy's full digest. Style and text are read through the
existing document service. The text-only edit path accepts byte findings.

The journal keeps size and digest separate from coverage. Version 1 text
records still round-trip. Recovery requires a fresh start for obsolete byte
findings against a document. The inspector, active-range label and chat totals
use the source's own unit. Mixed units summarize sources, and an unopened
document contributes no bytes to the text total. Remote workspace document
reading uses the existing reviewed-copy grant and broker.

The new application fixtures were red against the previous journal-only
slice. They now pass for pause and recovery, replaced content with unchanged
size and mtime, cancellation with an uncertain pending request, and native
read-only formats combined with text. The loopback fixture observed zero
remote requests before approval and upon declining. After approval it
received extracted sections rather than ZIP bytes. A separate mixed-document
test reproduced and fixed an aggregate label that adopted the last document's
unit after a mismatch.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rcommander --lib -- model::chat` | 238 passed, 0 failed, 1 opt-in ignore |
| `cargo test --locked --workspace` | 3,563 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,540 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |

Local verification used Linux x86_64, Rust/Cargo 1.97.1, isolated profiles,
synthetic PDF and Office files, Poppler for real local PDF extraction, a
recording local provider, and an approved loopback transport fixture. The
author ran the checks. The release build and Windows GNU cross-check passed.
[Hosted run on workspace integration](https://github.com/afrowaveltd/RCommander/actions/runs/48963038783).

**Remaining acceptance.** F3 Office text, optional OCR and native Windows PDF
acceptance remain open. App cancellation was verified while a request was in
flight. Cancellation during document opening and live-provider acceptance
need separate evidence.

---

## 2026-12-12 — STAB.4 workspace journal distinguishes document units (partial)

Continued from `8b2ed37` on `development/saturday-workspace-followup`.
The journal accepts a version 2 source measure with a document unit and an
optional measured layout. Source size and fingerprint still identify the
container. Findings and pending requests use contiguous half-open spans
within the declared unit count. An unopened document cannot claim a finding.
Version 1 byte records retain their original format and recovery path.

The recovery picker and inspector share the chat's localized unit labels.
A mixed journal summarizes complete sources and shows each source's own
coverage in the inspector. An uncertain document request names the same
one-based range as the chat. The running workspace still writes version 1
records in this slice. Wiring the reader and restart procedure to the new
format is the next increment.

On Linux x86_64 with Rust/Cargo 1.97.1 and isolated profiles, the new
document journal and inspection tests failed against the byte-only loader.
All five passed after validation and UI wiring. The first workspace runs
also detected the duplicate locale packs, which were synchronized and
checked together.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rcommander --lib model::chat::workspace_checkpoint::tests` | 5 passed, 0 failed or ignored |
| `cargo test --locked -p rc-i18n` | 83 passed including integration tests and doctests, 0 failed or ignored |
| `cargo test --locked --workspace` | 3,558 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,535 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |

The local release build and the Windows GNU cross-check both exited 0.
The combined workspace integration carries the hosted verification. The
author ran the local checks.

---

## 2026-12-12 — STAB.4-t5 OpenDocument analysis (partial STAB.4)

Continued `development/saturday-workspace-followup` from `3594080`.
Selected ODT, ODS and ODP originals now use `rc_viewer::Document` and the
existing progressive analysis schedule. ODT uses heading-based sections.
ODS preserves named cell ranges, sparse row and column coordinates, stored
values and formula expressions. ODP preserves slide order and includes empty
slides in coverage. The existing document access and disclosure checks also
apply to the new formats.

The native reader parses `content.xml` from the revision-pinned copy and checks
the manifest for encryption, including LibreOffice's `encrypted-package`.
Parsing uses namespace URIs, rejects DTDs and unknown entities, checks
cancellation, and bounds compressed input, inflated XML, text, units and
spreadsheet repeats. It reads no external resources and evaluates no formulas.
The dependency and toolchain minimum declarations are unchanged.
[Design and format references](Docs/OfficeExtractionDesign-2026-12-11.md#opendocument-implementation-and-acceptance)

On Linux x86_64 with Rust/Cargo 1.97.1, the five new viewer tests failed on
`3594080` with the missing extractor and passed after implementation. The
nested-heading case first failed against the new reader and then passed.
The chat acceptance test exercises the selected original through the real
application dispatch with an isolated mock provider for all three formats.
The first workspace run caught a tool regression test that still expected a
missing extractor for a damaged ODT. The test now requires the malformed-file
diagnostic. The distinct missing-component diagnostic remains covered by the
Poppler fixture.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-viewer` | 193 passed, plus 5 doctests, 0 failed or ignored |
| `cargo test --locked -p rcommander --lib model::chat::tests::document_pages` | 18 passed, 0 failed or ignored |
| `cargo test --locked -p rcommander --lib model::toolchat::document::tests` | 11 passed, 0 failed or ignored |
| `cargo test --locked --workspace` | 3,553 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,530 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0, cross-check |

**Hosted CI passed** on `2d5f53a2baee8a0d6c6fb34f944a076ebca79a58`.
Linux workspace, Windows authentication guard and the Windows test build
succeeded. The Windows chat suite included the new OpenDocument fixture and
reported 179 passed with 1 opt-in ignore. UI snapshots and live SFTP were
opt-in and skipped. [Hosted run](https://github.com/afrowaveltd/RCommander/actions/runs/48958618106) ·
[Windows chat evidence](https://github.com/afrowaveltd/RCommander/actions/runs/48958618106/job/150582371056)

**Real local files.** With an isolated LibreOffice 26.8.3.1 profile on Linux,
Writer saved an ODT with a Heading 1 paragraph and a Unicode body paragraph.
Calc saved an ODS with values in A1/C1, formula `=C1*2` in C2, a marker at
B401 and a second empty sheet. Impress saved an ODP with a text shape and a
second empty slide. A standalone Rust harness called the public document API
and verified the expected locations, values, cached formula and source, slide
order and empty units. A password-protected Writer export returned
`DocumentError::Encrypted`. All four real-file checks passed. The fixtures
were created in a temporary directory. The author ran the checks.

**Remaining acceptance.** F3 Office text, workspace document persistence,
OCR and native Windows PDF acceptance remain open. The real OpenDocument files
were read on Linux at the library boundary. Chat was exercised with mock
inference and synthetic files. Comments, tracked-change data, speaker notes,
charts, embedded objects and rendered fidelity are outside this text slice.
The next ready slice should reuse the workspace journal and verify
source-versioned document unit checkpoints through cancellation and restart.

---

## 2026-12-11 — a racy copy-collision test made deterministic

The hosted Linux job failed on `506689d` in
`no_ai_file_manager::a_collision_is_a_question_not_a_silent_overwrite`. The
failure is in the ordinary file manager's copy path, which nothing in this
session touched; the local suite passed at the same revision, and the isolated
test passed fifteen consecutive runs, so it was a race rather than a regression.

The race is visible in the test itself. It started a background copy, polled the
worker **once**, and read an empty transfer list as "the copy silently
overwrote the file". A copy onto an existing destination with the dialog's
default `overwrite` mode fails with `destination exists`, so whether the failure
had landed by that single poll decided the result: a loaded machine had not yet
reported it, a fast one had. That is not a property worth testing — the property
is the outcome.

The test now waits for the operation to settle (bounded at 20 s), then asserts
the two facts that matter: the destination still holds its original contents, and
the collision was surfaced rather than swallowed — either an overwrite question is
open for the owner or the operation reported why it stopped. Nothing was weakened:
the "no silent overwrite" assertion is the same one, and it is now joined by an
assertion that the collision is reported at all.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rcommander --test no_ai_file_manager` | 9 passed, 0 failed, 0 ignored |
| `cargo clippy --locked -p rcommander --all-targets -- -D warnings` | exit 0 |

**Two findings recorded rather than fixed**, because both are decisions for the
owner and neither is STAB.4:

* `model::Dialog::Overwrite` has no producer. The variant, its title key and its
  renderer exist, and nothing ever raises it, so `ask_overwrite` cannot mean "ask
  per file" today. In this build the *question* is the transfer review itself
  (F5), which chooses `overwrite` before the operation starts.
* The two copy entry points disagree about `ask_overwrite`: `run_transfer`
  (synchronous, used by the dialog and tests) maps it to `OverwriteMode::Skip`,
  while `start_transfer` (the background path) ignores it and uses the dialog's
  `overwrite` mode directly. The same dialog state therefore behaves differently
  depending on which path runs it.

---

## 2026-12-11 — STAB.4 a presentation is analysed slide by slide (partial)

Implemented and verified locally on `development/saturday-workspace-followup`
on top of the workbook slice below. A selected `.pptx` is now read natively and
analysed in slides, in the order the presentation presents them.

The reader is `rc_viewer::PptxText`. It reads the presentation part and the
relationships that name each slide member, so the order is the presentation's
rather than the file names' (`slide2.xml` may be the fifth slide), then each
slide's shapes in order, with every paragraph as a line and the title
placeholder's text as the slide's name. The container is bounded as the other
readers are — the copy, each member before and during inflation, each slide's
text and 64 MiB of presentation text overall — and no DTD is expanded. A slide
with no text is a real slide: covered, and said to carry no text.

Two units were added where they were needed and not before.
`SourceUnit::Slides` and `AnalysisUnit::Slides` joined the vocabulary with their
nouns and their own empty-unit sentence ("no text on this slide"), and the
progress, provenance and transcript sentences for slides exist in English, Czech
and Arabic. `rc_viewer::Document` gained the presentation arm, and
`LocationUnit::Slide` now maps to the slide schedule instead of being refused as
an unwritten unit.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-viewer` | 188 passed, 0 failed, 0 ignored (4 new presentation tests), plus 5 doctests |
| `cargo test --locked -p rc-runtime` | 369 passed, 0 failed, 2 opt-in ignores |
| `cargo test --locked -p rcommander --lib` | 948 passed, 0 failed, 1 opt-in live test ignored |
| `cargo test --locked -p rcommander --lib model::chat::tests::document_pages` | 17 passed, 0 failed, 0 ignored, including the end-to-end presentation analysis |
| `cargo test --locked --workspace` | 3,547 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,524 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0, cross-check |

Evidence uses Linux x86_64, Rust/Cargo 1.97.1 and synthetic presentations built
by the tests through the ZIP writer, with the slide members deliberately named in
reverse so a reader that sorted by name would fail the order assertion. No real
presentation, no PowerPoint or LibreOffice output and no live provider was
involved.

**Remaining acceptance.** Speaker notes, charts, SmartArt, embedded objects,
tables' numeric series and animation text are not extracted, and a real deck is
unverified. The OpenDocument family (`.odt`, `.ods`, `.odp`) is the one family
this build still recognises and refuses with the office-extractor gap; OCR, the
document viewer's text mode and workspace documents remain open. STAB.4 stays
partial.

---

## 2026-12-11 — STAB.4 a workbook is analysed in its own sheet ranges (partial)

Implemented and verified locally on `development/saturday-workspace-followup`
on top of the Word slice below. A selected `.xlsx` is now read natively and
analysed in sheet ranges: the unit is a rectangle of rows of one sheet, named
the way a spreadsheet names it (`Regions!A1:B3`), and nothing in the request or
the owner's view speaks of pages a workbook does not have.

The reader is `rc_viewer::XlsxText`. It takes the same private working copy as
the other readers, so its revision is the digest of the bytes it parsed, and
reads the workbook part, the relationships that name each worksheet member, the
shared-string table and every worksheet in workbook order — bounded at the
container, at each member's declared size before inflation, at
[`crate::MAX_UNIT_TEXT_BYTES`] per unit and at 64 MiB of workbook text overall. A
sheet taller than one unit becomes contiguous units rather than a truncated one,
and a value's column position is preserved: a gap in the row is an empty field,
so a row still lines up with the header above it.

What is stated rather than implied: a cell's value is read exactly as stored (a
boolean as its `0`/`1`, a date as its serial number, a formula as the value the
file cached) and nothing is computed; hidden sheets are read and named, because
hiding a sheet is a way of not looking at it rather than of removing it from the
document; a workbook with no values is one empty range, not a file with nothing
to analyse.

`SourceUnit::SheetRanges` joined the schedule's vocabulary with its own nouns and
its own sentence for an empty unit — "no text in this sheet range" — and the
progress, provenance and transcript sentences for it exist in English, Czech and
Arabic. `rc_viewer::Document` gained the workbook arm, so the application opens
`.xlsx` through the same door as `.pdf` and `.docx`.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-viewer` | 184 passed, 0 failed, 0 ignored (7 new workbook tests), plus 5 doctests |
| `cargo test --locked -p rc-runtime` | 369 passed, 0 failed, 2 opt-in ignores |
| `cargo test --locked -p rcommander --lib` | 947 passed, 0 failed, 1 opt-in live test ignored |
| `cargo test --locked -p rcommander --lib model::chat::tests::document_pages` | 16 passed, 0 failed, 0 ignored, including the end-to-end workbook analysis |
| `cargo test --locked --workspace` | 3,542 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,519 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0, cross-check |

Evidence uses Linux x86_64, Rust/Cargo 1.97.1 and synthetic workbooks built by
the tests through the ZIP writer: shared strings, inline strings, a gap column, a
sheet taller than one unit, an empty workbook, a damaged container, a
compression-ratio bomb, cancellation and a replacement after opening. No real
workbook, no formula engine and no live provider was involved.

**Remaining acceptance.** Formulas are not evaluated and a workbook saved
without cached values reads as empty cells; dates are serial numbers, not dates;
merged cells, styles, pivot tables and chart data are not extracted; a real
Excel- or LibreOffice-produced workbook is unverified. `.pptx` and the
OpenDocument formats are still refused with the office-extractor gap, the
`Slides` unit does not exist yet, and the document viewer's text mode remains
PDF-only. STAB.4 stays partial.

---

## 2026-12-11 — STAB.4 a Word document is analysed in its own sections (partial)

Implemented and verified locally on `development/saturday-workspace-followup`
on top of the unit slice below. A selected `.docx` is now read natively and
analysed in sections: no external program is involved, the pages it does not
have are never mentioned, and the request a model reads is labelled with the
headings the document itself carries.

The reader is `rc_viewer::DocxText`. It takes the same private working copy the
PDF reader takes (`Source::pin`), so its revision is the digest of the bytes it
parsed, and then reads `word/document.xml` from the ZIP container in one pass,
bounded three times: the container by the existing 256 MiB limit, the member by
a declared-size check before any inflation plus a 64 MiB read bound, and each
section's text by the same 1 MiB a page may not exceed. A DTD is refused rather
than expanded, only predefined XML entities are decoded, and a heading with no
text under it is a covered, empty section. `rc_viewer::Document` is the one door
the application opens documents through: it reports which unit a document has,
so the schedule, the model-facing tool and the owner's panel all take the unit
from the document instead of assuming pages.

A Word document with no text is reported as an empty document and never as a
scan: OCR is advice about a page that is a picture of a page, and offering it for
an empty `.docx` would send the owner to install an engine for a problem they do
not have. The tool's `unsupported` list carries `viewer.document.ocr_required`
only for a PDF.

The model-facing tool changed with it. It was `read_document_pages`, and its
whole contract was page-shaped — arguments `first_page`/`last_page`, results
`pages_total` and one `page` per entry, and a description telling the model to
cite page numbers. A Word document read through it would have been described in
a unit it does not have. It is now `read_document_units` with
`first_unit`/`last_unit`, a `unit` field naming page or section, a `format`
field, and `name` per unit carrying the section heading. The tool's fingerprint
moved with the schema, so a stored approval of the old definition does not
authorise the new one.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-viewer` | 177 passed, 0 failed, 0 ignored (8 new Word-document tests), plus 5 doctests |
| `cargo test --locked -p rc-runtime` | 369 passed, 0 failed, 2 opt-in ignores |
| `cargo test --locked -p rcommander --lib` | 947 passed, 0 failed, 1 opt-in live test ignored |
| `cargo test --locked -p rcommander --lib model::chat::tests::document_pages` | 15 passed, 0 failed, 0 ignored, including the end-to-end Word analysis |
| `cargo test --locked --workspace` | 3,533 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,510 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0, cross-check |

`rc-viewer` gained `zip` 9.8.2 and `quick-xml` 0.41.0 — both already in the
lock — and its declared minimum moved from 1.88 to **1.89**, the `zip`
requirement. [toolchain-msrv.md](Docs/toolchain-msrv.md) records the measurement
and the reason.

Evidence uses Linux x86_64, Rust/Cargo 1.97.1, synthetic Word documents built by
the tests themselves through the ZIP writer (headings, tables, escapes, a
document-type declaration, a compression-ratio bomb, an oversized section,
cancellation, and a replacement after opening). No real Word document, no
LibreOffice-produced file and no live provider was involved. The Windows GNU
cross-check compiles the reader; nothing ran on Windows.

**Remaining acceptance.** Tracked changes, footnotes, comments, embedded
objects, numbered lists and hyperlinks are not extracted, and a real document
containing them is unverified. `.xlsx`, `.pptx`, `.odt`, `.ods` and `.odp` are
still recognised and refused with the office-extractor gap, and the `Slides` and
`SheetRanges` units do not exist yet — deliberately, so the vocabulary never
holds a unit nothing can emit. The document viewer's text mode remains PDF-only
(`PdfText`), and the workspace still refuses document copies. STAB.4 stays
partial.

---

## 2026-12-11 — STAB.4 the schedule counts the document's own unit (partial)

Implemented and verified locally on `development/saturday-workspace-followup`
on top of the two verification slices above. The progressive document schedule is
no longer page-shaped: it takes the unit the document is divided into, and every
sentence it builds — the reading instructions, the section labels, the coverage
lines, the "last unit" note and the missing-text note — reads that unit. A Word
document is scheduled and worded in sections; nothing in this build produces one
yet, which is what the next slice adds.

This is the first half of the Office/OpenDocument plan
([design note](Docs/OfficeExtractionDesign-2026-12-11.md)), and it is first
because the alternative was worse: an extractor that produced sections while the
engine called them pages would tell the owner "3 of 12 pages" about a file with
no pages. The unit already existed in the contract — `LogicalLocation::{Page,
Section, SheetRange, Slide}` — but the analysis engine had the word baked into
its type names, its prompts and its progress.

`rc_runtime::document_analysis` now schedules `UnitText`/`UnitRange`/
`UnitCheckpoint`/`UnitInput`/`UnitRequest` around a `SourceUnit`, with
`UnitText::named` carrying the document's own name for a place (a section
heading, a cell range) beside its position. `SourceUnit` gained `Sections` with
its singular, plural and sentence-initial nouns; `AnalysisSource` stores the
unit with its coverage instead of assuming pages, and `SetCoverage` reports the
shared document unit or `None` for a mixed set. The application's `AnalysisUnit`
gained `Sections`, and the transcript names a committed range in its document's
unit.

Pages had to stay byte-identical, and they are: the ten existing page-schedule
tests and the application's page analysis tests pass unchanged, including every
assertion on the exact page sentences ("Document pages: 12", "pages 1–3",
"This is the last page of the document", "(no text layer on this page)").

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-runtime --lib document_analysis` | 12 passed, 0 failed, 0 ignored (10 pre-existing page tests unchanged, 2 new section tests) |
| `cargo test --locked -p rc-runtime` | 369 passed, 0 failed, 2 opt-in ignores |
| `cargo test --locked -p rcommander --lib model::chat` | 224 passed, 0 failed, 1 opt-in live test ignored |
| `cargo test --locked -p rcommander --lib model::chat::tests::document_pages` | 14 passed, 0 failed, 0 ignored |
| `cargo test --locked --workspace` | 3,524 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,501 passed, 0 failed, 21 ignored (second run; see below) |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |

The first all-targets run failed once in
`model::sessions::tests::lockout_refuses_interactive_and_headless_connection_before_worker_starts`
with `Attempt::begin` returning `Busy`, a different subsystem (the account lock
guard, `rc-core::auth_guard`). It passes in isolation and on a full re-run, and
nothing in this slice touches it; it is recorded as an observed intermittent
failure, not as a pass.

Evidence uses Linux x86_64, Rust/Cargo 1.97.1 and synthetic fixtures. No
extractor, model or provider is involved: this slice is the engine's vocabulary.

**Remaining acceptance.** The section schedule is exercised only by direct
runtime tests; the application still produces page schedules, because the only
document reader is the PDF one. The Office extractors, the `Slides` and
`SheetRanges` units, OCR, workspace page/section persistence and native Windows
PDF acceptance remain open, so STAB.4 stays partial.

---

## 2026-12-11 — STAB.4 Create document revalidates its evidence (partial)

Implemented and verified locally on `development/saturday-workspace-followup`
on top of the extraction slice below. Composing a document from a finished
analysis now compares every source's recorded evidence with its source before
the composing request is assembled. A source that changed after its analysis
refuses the workflow by name, instead of being described from findings nobody
can check.

The trace the previous handoff asked for found the gap.
`verify_workspace_findings` verified a workspace copy and answered `true` for
every other source without comparing a single byte, and the document path
treated that answer as "fully verified". Two tests recorded what that meant in
practice: after an analysis finished, a PDF of the same length and modification
time was rewritten, and a text file was rewritten; *Create document* reached the
composing provider in both cases and was stopped only by the unrelated
private-evidence gate. Both now assert that the refusal names the changed source
and that no request reached the provider.

`verify_evidence` asks one question of both kinds of source. A workspace copy is
verified through its checkpoint's byte record. An ordinary selected original is
verified through the handle pinned for it: the delivered prefix for a text file,
and the whole-document digest for a document, because a page number cannot
establish the identity of a file that may have been replaced. The refusal is a
new message in English, Czech and Arabic that names the source and the remedy.
An unchanged source still composes, asserted through the composition path itself
for a PDF as well as by the existing text-source composition tests. A source that
was deleted, moved or replaced by another file is the same refusal: the reader
cannot establish the identity of what it read, so nothing is composed from it.
That case has its own test, added after the implementation commit; the counts
below are from the revision that contains both.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rcommander --lib model::chat::tests::document_pages` | 13 passed, 0 failed, 0 ignored. The first run had the two new refusal tests failing on the private-evidence message, which is what showed the evidence was never compared. |
| `cargo test --locked -p rcommander --lib model::chat` | 224 passed, 0 failed, 1 opt-in live test ignored |
| `cargo test --locked -p rc-i18n` | 83 passed, 0 failed across the three binaries |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo clippy --locked -p rcommander --lib -- -D warnings` | exit 0 |

Evidence uses Linux x86_64, Rust/Cargo 1.97.1 and real Poppler 25.03.0. The
documents are synthetic PDFs from the test fixture and a recording inference
backend; no live provider and no owner document was involved. The full
workspace gates for the revision containing this slice are recorded in the
handoff entry for it.

**Remaining acceptance.** The revalidation is proven for a text file and a PDF
through this one workflow. The edit-review path shares the same check but is
workspace-only in this build, so its non-workspace behaviour is untested and
unreachable. Live-provider acceptance, native Windows PDF extraction,
page-aware workspace persistence, OCR and the Office/OpenDocument extractors
all remain open in STAB.4.

---

## 2026-12-11 — STAB.4 extraction reads the revision it reports (partial)

Implemented and verified locally at the revision after `663bc55` on
`development/saturday-workspace-followup`. A page of a PDF now comes from
the bytes that the source's own revision names, not from whatever the
selected path holds at the moment the extractor opens it.

The entry points that read pages — the model-facing page tool, the direct
viewer and the progressive analysis — already re-checked the pinned original's digest
after an extraction. That check can only compare what is on disk *after*
the read: a replacement restored before the check, and any replacement
that preserves length and modification time, passed it. The deterministic
form of that gap is the test that now pins the property: two documents of
exactly the same length, the replacement given the original's modification
time, and the extractor returning the substitute's text under the original's
revision. At `663bc55` it returned "OMEGA content" for a document whose
revision named "ALPHA content".

The fix is that the application takes its own copy of the selected bytes
first and gives the extractor that copy. `rc_viewer::snapshot` reads the
document once into a private, application-owned temporary directory, hashes
*the copy*, and hands the copy's path to `pdfinfo` and `pdftotext`. The
revision in `Source` is therefore the digest of the exact file the
extractor read, by construction. `Source::pin` returns the identity, the
copy and the selected file's identity before the copy; the extractor's
existing metadata stamp still reports a document that changed under a run,
and a change *during* the copy is reported as `DocumentError::Changed`
rather than explained away by a digest of a mixture.

Costs, stated rather than hidden. One private copy of the document exists
for as long as the handle that reads it is open, bounded by the existing
256 MiB document limit and removed with the handle. Opening reads the
document once to copy and once to hash. Optional programs are resolved
before any copy, so a machine without Poppler says so without copying a
document first. A copy that cannot be written — temporary storage
unavailable or full — reports `viewer.document.working_copy` in English,
Czech and Arabic rather than blaming the document.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-viewer` | 169 passed, 0 failed, 0 ignored, plus 5 doctests; before the fix the new test failed with `"OMEGA content"` |
| `cargo test --locked -p rcommander --lib model::toolchat` | 65 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rcommander --lib model::chat` | 223 passed, 0 failed, 1 opt-in live test ignored |
| `cargo test --locked -p rc-i18n` | 83 passed, 0 failed across the three binaries |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo clippy --locked -p rc-viewer --all-targets -- -D warnings` | exit 0 |
| `cargo clippy --locked -p rcommander --lib -- -D warnings` | exit 0 |

Evidence uses Linux x86_64, Rust/Cargo 1.97.1 and real Poppler 25.03.0,
with synthetic PDFs written by the test fixture. No model, provider or
owner document was involved in this slice. The workspace-wide gates for
this revision are recorded in the handoff entry for it.

**Remaining acceptance.** The page tool, the direct viewer and the
progressive worker all read through this one `PdfText`, so they now share
the property; none of them was separately exercised on a real owner PDF or
a live provider. Native Windows PDF extraction is still unverified — the
copy is portable and the same path-based extractor is used, but nothing
ran there. Office and OpenDocument extractors do not exist yet; when they
do, `Source::pin` is the intended way for them to read a document. A full
or unwritable temporary store was not simulated at the operating-system
level: the mapping is exercised directly, not through a real full disk.

---

## 2026-12-11 — STAB.4 checks PDF revisions before page dispatch and chat synthesis (partial)

Implemented and verified locally at `663bc55` on
`development/saturday-workspace-followup`, starting from `4484dde`.
Progressive original-file analysis compares the pinned PDF's SHA-256
digest with the revision in its page checkpoint. The check runs after
page extraction and before sending the range, before accepting the
provider's report, and around chat synthesis. Each later synthesis
stage checks the evidence again. A mismatch uses the existing changed
source event to clear the affected coverage and findings. An old partial
summary is discarded when a source invalidates its evidence.

The test-first run on `4484dde` recorded two failures with real Poppler.
The model saw a page range from a PDF rewritten to the same size and
modification time between requests. A separate test re-pinned a changed
PDF to keep the metadata guard valid and observed one additional
synthesis request from old findings. Both regressions now assert that
the provider receives zero affected requests. The mixed-source test
also checks that the independent text source completes.

The existing guarded checksum reader streams the file in 64 KiB chunks
per check. Checks run per scheduled range or synthesis boundary, with
I/O proportional to the PDF's size. No performance measurement on the
reference notebook was taken. The previous extractor's source-size
limit still applies.

Evidence uses Linux x86_64, Rust/Cargo 1.97.1, Poppler 25.03.0,
synthetic PDFs and a recording inference backend.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rcommander --lib model::chat::tests::document_pages` | 9 passed, 0 failed, 0 ignored. The initial red run had 7 passes and 2 targeted failures. |
| `cargo test --locked --workspace` | 3,510 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,487 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0, cross-check |

The workspace ignores cover opt-in live providers and engines, loopback
SFTP, GitHub research and UI snapshots. No separate reviewer ran this slice.

**Hosted CI at shift handoff, 2026-12-11.** Quality gates started at
19:50 UTC on the exact implementation revision
`663bc55904cbcfaf9755b000b5667d9850d4c7f6`. The run was in progress
at handoff. The dispatch used the standard gates with the optional
live SFTP and UI snapshot jobs disabled. This run includes the Poppler
dependency fix from `4484dde`. [Current run](https://github.com/afrowaveltd/RCommander/actions/runs/48862517739).

The previous run on `2f54bd0` completed with both Windows jobs passing
and Linux failing because the runner lacked Poppler. Those Windows
results apply to that revision. Native Windows PDF extraction remains
unverified. [Prior run](https://github.com/afrowaveltd/RCommander/actions/runs/48852736071).

**Remaining acceptance.** These are content checks at request boundaries.
Transient rewrites that restore the exact original bytes before a check
need separate verification. The page tool, direct viewer and **Create
document** export workflow have their own reading or composition entry
points. Their revision controls, native Windows PDF acceptance, and
live-provider acceptance remain pending.

---

## 2026-12-11 — STAB.4 workspace analysis reports documents it cannot read (partial)

Starting from `2f54bd0` on `development/saturday-workspace-followup`,
both workspace read paths classify document copies through the authorized,
pinned file handle. A recognized container moves a bounded prompt into the
existing range worker. That worker records the document as unsupported,
names the copy and gives the user the original-file analysis action.
Other text copies can still finish, including after a pause.

The byte journal keeps the complete manifest and credits only committed
text ranges. Workspace progress uses those byte totals for mixed
selections. A checkpoint that previously saved a byte finding or a
pending byte range for a recognized document cannot resume that evidence.
The historical journal stays available for inspection in its existing format.

The regressions on `2f54bd0` sent a small PDF to the local recorder
and to a reviewed loopback provider. A large PDF stayed marked Pending
while its text neighbor received coverage. The updated tests cover a
PDF with a text extension, a mixed workspace that pauses and continues,
remote approval with no pre-approval requests and no PDF payload after
approval, and refusal to resume an older byte finding for a PDF.
The mixed-workspace progress assertion also reproduced the original
source-count value being used as bytes before the progress fix.

Verification uses Linux x86_64, Rust/Cargo 1.97.1, isolated temporary
profiles, synthetic documents, a recording backend and a loopback
provider. The workspace refusal tests use no document extractor.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-core --lib original_text` | 14 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rcommander --lib model::chat` | 219 passed, 0 failed, 1 opt-in live test ignored |
| `cargo test --locked -p rcommander --lib model::toolchat` | 65 passed, 0 failed, 0 ignored with Poppler 25.03.0 |
| `cargo test --locked --workspace` | 3,509 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,486 passed, 0 failed, 21 ignored |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0, cross-check |
| `cargo +1.88.0 check --locked --offline -p rc-core --target-dir "$target_dir"` | exit 0 with a fresh temporary target directory |

The workspace ignores cover opt-in live providers and engines, loopback
SFTP, GitHub research and UI snapshots. No separate reviewer ran this slice.

On `2f54bd0`, the hosted Linux job failed in `model::toolchat` because
its runner lacked Poppler. The two failures were
`an_unopenable_document_reports_its_reason` and
`a_selected_pdf_is_offered_as_pages_and_never_as_bytes`. The Linux quality
job now installs Ubuntu's `poppler-utils` and logs the `pdfinfo` and
`pdftotext` versions before testing. The workflow parsed locally and its
dependency step passed `bash -n`. The fix is included in the current
hosted run at `663bc55`. [Previous Linux job](https://github.com/afrowaveltd/RCommander/actions/runs/48852736071/job/150222271020) ·
[Ubuntu package](https://packages.ubuntu.com/noble/amd64/poppler-utils).

**Remaining acceptance.** Workspace document copies still need page-aware
persistence before they can be analyzed directly. The `663bc55` entry
above records persistent rewrites at range and chat synthesis boundaries.
Transient rewrites, native Windows extraction, OCR, document packaging
and live-provider acceptance remain open.

---

## 2026-12-11 — STAB.4 invalidates analysis when a selected PDF changes (partial)

On `development/saturday-workspace-followup` from `6808e47`, a PDF
change reported by the extractor now reaches the progressive worker as
`AnalysisError::SourceChanged`. The worker and window drop the source's
active coverage and findings. The source list marks it as changed and any
other selected sources can finish. Earlier transcript entries remain
available for inspection.

The page checkpoint travels with the extractor's SHA-256 revision.
**Continue analysis** compares the reopened PDF's revision before sending
another range, even if its page count is unchanged. The existing page
extractor, tool broker and source-invalidation event handle the work.
The changed-source message applies to both pages and text in the English,
Czech and Arabic packs. The English and Czech chat help explain how to
start an analysis of the revised PDF.

Both application regressions failed on the baseline. A PDF rewritten while
another source was in flight stayed in `Reading`. A same-size,
same-page-count replacement passed the metadata-valid fixture's guard and
triggered eight additional inference requests. The first regression checks
that the PDF's active coverage and findings are cleared while the other
source completes. The second keeps the metadata guard valid with a fresh
fixture handle to exercise the content comparison on Linux and checks
that Continue sends zero additional requests.

Evidence uses Linux x86_64, Rust/Cargo 1.97.1, Poppler 25.03.0 and
isolated temporary profiles. The PDFs are synthetic and inference is
recorded locally.

The first workspace and all-targets runs each stopped with 3,242 passes,
one failure and 19 ignores. The existing
`workspace_checkpoint_detects_changed_unread_bytes_before_resuming`
test hit the lock contention previously recorded under UX.3d. A separate
Linux regression reproduced a lock surviving the store's destruction
while a duplicate descriptor remained open. The checkpoint store now
explicitly unlocks when its last owner drops. The regression also verifies
that a second store cannot acquire the lock while the first one owns it.
Rust 1.97.1 provides `File::unlock` and uses `flock` on Linux.
[Rust file lock documentation](https://doc.rust-lang.org/std/fs/struct.File.html#method.try_lock),
[Linux flock manual](https://man7.org/linux/man-pages/man2/flock.2.html).

| Command | Result |
| --- | --- |
| `cargo test --locked -p rcommander --lib model::chat` | 215 passed, 0 failed, 1 ignored local Ollama test. Includes all five PDF tests and the lock regression. |
| `cargo test --locked -p rcommander --lib model::toolchat` | 65 passed, 0 failed, 0 ignored before the lock fix |
| `cargo test --locked -p rc-viewer` | 167 passed, 0 failed, 0 ignored before the lock fix |
| `cargo test --locked --workspace` | 3,505 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,482 passed, 0 failed, 21 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0, cross-check |

Both workspace commands include the original recovery regression that
failed in the initial runs. The 21 ignores cover opt-in live providers,
local engines, loopback SFTP, GitHub research and UI snapshots. No
separate reviewer ran this slice.

**Follow-up evidence.** `4484dde` addresses the workspace document refusal
in both read paths. `663bc55` adds content verification at progressive
range and chat synthesis boundaries. The entries above identify the
remaining Windows, document extraction and persistence checks.

---

## 2026-12-11 — Courteous and evidence-based agent feedback (planned)

Owner-approved addition to the Common Conduct Charter (proposed version 2),
Collective Collaboration Principles and repository AGENTS.md: courteous
requests, concise thanks, specific deserved praise, constructive criticism
and recognition of corrections or genuine blockers. No automatic flattery,
forced agreement or replacement of independent verification. Reuse the
existing role-scoped Prompt Stack; behavioral qualification includes dissent,
incorrect proposals and blocked tasks. Repository working instructions are
updated now; application prompt composition and real-model qualification
remain pending. Documentation only; no runtime tests or behavior claimed.

---

## 2026-12-11 — POL.0c.1 interactive rc help and setup Guide (planned)

Owner clarified that incomplete recognized rc: commands open relevant choices,
not a generic missing-parameter error. POL.0c.1 specifies offline help,
modular optional basic and topic-specific setup guides, existing Guide SDK
reuse, authorized local AI/Craft/browser setup, credential protection and
verified resumable progress. Early help/basic shell with POL.0c; individual
chapters follow verified services. No implementation or live integration
claimed; documentation only.

---

## 2026-12-11 — POL.0 adaptive UI and localized application commands (planned)

Owner-approved early foundation in ImplementationPlan POL.0a–d: one existing
command inventory with presentation metadata, Classic/Ribbon independent of
Simple/Advanced/Full, scoped menu expansion, localized deterministic rc:
commands and structured GUI/agent configuration parity. Legacy actions with
missing mode metadata remain visible in Full; Simple and Advanced inclusion
is explicit. The metadata contract is an early independent slice alongside
STAB, not a reason to interrupt active stabilization. No implementation,
runtime verification, or new completed step is claimed by this documentation.

---

## 2026-12-10 — STAB.4 a selected PDF is analysed by page (partial)

Starting from `35e2b8a` on `development/saturday-workspace-followup`, the page schedule added in the
previous slice is connected to the application's own progressive reader. The defect recorded then is
closed: a PDF chosen for *Analyze with AI* no longer reaches the byte reader, so it is neither
refused for containing NUL bytes nor decoded into a stream of compressed object syntax that the model
is invited to treat as a document. What the model receives is page text with page labels; what the
owner sees is page coverage, a page range, and a page count.

**What reads a document now.** The reader a source gets is decided once, when the turn is frozen,
from the file's own bytes rather than its name, and it is carried in the session as a `SourceReader`
with the checkpoint that belongs to it: `AnalysisCheckpoint` for text, `PageCheckpoint` for pages.
The pass keeps one loop for both. What differs is how an attempt is prepared and committed — a byte
range asks the checkpoint for the next offset, a page range asks the document for the next pages —
and both end as the same `Attempt`, so the retry policy, the length-stop handling, the admission
checks and the cancellation path cannot be weaker for one reader than for the other. That sharing is
the reason this is a connection rather than a second analysis engine.

A document is opened once per pass, on the worker thread: opening runs the extractor and hashes the
file, and the previous behaviour of classifying documents at dispatch did it on the thread drawing
the window (twice, in fact — once for the tool offer and once for the reader). Page requests go
through the same broker, policy check and audit as a byte read, with the room this analysis budget
allows rather than the 8 KiB single-payload bound the model-facing tool keeps. A *continuation*
reopens it, because the opened handle belongs to the worker and does not survive the turn; reopening
is also the page-count check, and a document whose page count moved invalidates the checkpoint rather
than continuing to number pages of a document that no longer exists.

**What the owner sees.** Coverage is counted in the unit the sources are read in: `12/34 pages
reviewed` for a document, the existing byte line for text, and `2/3 sources reviewed` for a set that
mixes them — there is no honest single number for "three of five pages and forty of sixty
kilobytes". A document's page count is unknown until it has been opened, and until then the line says
*Reading…* rather than `0/0 pages` or 100 %. The transcript names the range as `pages 7–9`, not as
the byte offsets of a container. The consolidation request and the provenance section of a generated
document say `Coverage: 3 of 12 pages read` and `4 of 10 pages analysed`, because those sentences are
written by the application and were the last place a page count could have been printed as bytes.
`DraftSource` now carries its unit; its `covered_bytes`/`total_bytes` fields were renamed
`covered`/`total` so the field names cannot contradict the unit beside them.

**A document that cannot be read at all** is reported in the viewer's own vocabulary through a new
`AnalysisSourceUnreadable` event: a missing extractor names the component and how to obtain it, an
encrypted file says it is encrypted, a damaged one says it is damaged. It stops contributing instead
of failing the whole turn, and the misleading `SourceChanged` sentence is no longer emitted when the
only reason a set stopped was that nothing could be read.

Tests, first written to fail against the old behaviour and then to pass:

* `model::chat::tests::document_pages::a_selected_pdf_is_read_one_page_range_at_a_time_and_never_as_bytes`
  — three real PDF pages through a recording backend: every request carries page text and page
  labels, none carries `%PDF-` or `endstream` or a NUL byte, the last page is named as the end of the
  document, progress and the source list report 3 of 3 pages, the panel's coverage is complete, and
  the transcript contains a page range and no byte offset.
* `…::a_long_document_is_read_across_several_requests_without_repeating_a_page` — twenty pages of
  ~3.2 KiB against an 8 KiB window: at least ten requests, more than the eight ranges one pass
  carries, so a continuation has to reopen the document; every page is read exactly once and none is
  sent twice.
* `…::a_document_that_cannot_be_read_says_which_capability_is_missing` — a file that announces itself
  as a PDF and is not one: no request is made, the extractor's reason reaches the owner, nothing is
  claimed as covered.
* `rc-runtime::document_draft::tests::a_page_source_is_described_in_pages_and_not_in_bytes` — the
  consolidation request and the provenance line use the source's unit.
* `rc-runtime::document_analysis::tests::the_room_offered_for_pages_already_pays_for_the_carried_notes`
  — the room a caller chooses pages by has the carried notes paid for; exactly that many bytes fit
  and one more is refused rather than cut.
* `rc-runtime::analysis_sources::tests::a_document_source_is_measured_in_pages_and_never_in_container_bytes`
  — page coverage is stored, byte coverage stays at zero for a container, and the aggregate reports
  the two units beside each other instead of adding them.

Linux x86_64, Rust/Cargo 1.97.1, isolated temporary config directories, real `pdftotext`/`pdfinfo`
25.03.0 on this machine (the tests skip with a printed reason where poppler is absent). No inference
was made: the transport is a recording backend.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rcommander --lib model::chat::tests::document_pages` | 3 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rc-runtime --lib document_analysis` | 10 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rc-runtime --lib document_draft` | 13 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rc-runtime --lib analysis_sources` | 14 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rcommander --lib` | 932 passed, 0 failed, 1 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo test --locked --workspace` | 3,502 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,479 passed, 0 failed, 21 ignored |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0 |

**Deliberately not done, and why.**

* **A document inside a workspace is refused, with a reason, rather than read as bytes.** The
  workspace journal records byte coverage per source and resumes from it; storing page numbers in
  that field would make a resumed analysis claim a coverage it never had. The source is marked
  unsupported with `workspace.read_document_pending`, which tells the owner to select the original
  and analyse it directly. Extending the journal to a unit is the next slice if workspace PDFs are
  wanted.
* **DOCX/XLSX/PPTX/ODF are still not extracted.** They are recognised as containers and reported as
  a missing Office extractor, which is what the tool path already did.
* **No OCR.** A page with no text layer is covered and said in words; a document whose every page is
  like that is reported as needing OCR. Reading the pictures is a separate optional capability.
* **Extraction is one program run per page**, which is what the existing tool path does. A bounded
  batch (`pdftotext -f F -l L`, split on form feeds) would make one run per request; the request
  asks for at most 16 pages so the waste is bounded, and the change belongs to `rc_viewer` with its
  own tests rather than to this wiring.
* **No live acceptance.** No real PDF of the owner's was analysed and no paid inference was made;
  the pages are synthetic, written by the fixture, and the model is a recording backend.

Next in STAB.4: a document that changes *without* changing its page count, between two page ranges.
The extractor's stamp catches it and reports `DocumentError::Changed`, but that currently surfaces as
a read error rather than as the typed `SourceChanged` the byte reader produces, so the source is not
marked unavailable and its findings are not discarded. Then the Office formats through the existing
`rc_viewer` document contract.

---

## 2026-12-10 — STAB.5 the documented effort levels reach the DeepSeek adapter

Starting from `7b3ac43` on `development/saturday-workspace-followup`, a
provider-documented capability that this build ignored is now read. The
DeepSeek adapter looked only for `reasoning_effort` and `thinking` in
`GET /models`; the documented model list publishes an `effort` object instead,
so a model whose provider says exactly which effort levels it accepts was
reported as having no reasoning control at all — the settings dialog offered
nothing, and file analysis could not prefer a direct answer on a model that
documents `none` as turning thinking off.

`rc_llm::deepseek::reasoning_support` reads the documented object:
`effort.supported_levels` becomes the accepted levels in the provider's own
order, `effort.default_level` becomes the provider default, and reasoning is
reported as able to be turned off because the documentation says `none`, which
is deliberately absent from the list, turns thinking mode off. Two things are
deliberately not invented: the list is documented as a *display order*, so no
lowest effort is derived from it, and a `default_level` outside the model's own
list is dropped rather than offered, since a level the model may reject would
turn a server inconsistency into an apparent defect here. The previous
`reasoning_effort`/`thinking` presence check is kept for lists that state only
that reasoning exists.

The facts behind this, with the exact documented wording, units (the window
counts input *and* output, which is why every budget reserves output inside it),
scope, source URL, reading date and confidence, are recorded in
[Docs/ModelCapacityFacts.md](Docs/ModelCapacityFacts.md). That file is the
recording half of STAB.5 and states what it deliberately leaves unknown: an
Ollama cloud alias still has no exact window from an unidentified alias, so it
stays unknown rather than borrowing a local runner's number.

Tests first reproduced the missing support against the documented example
`/models` body copied from the provider's page, then passed. A second test pins
that a default outside the listed levels is dropped, and a third that a model
with no `effort` object reports no levels instead of an empty capability.

Linux x86_64, Rust/Cargo 1.97.1. The transport is a loopback fixture; no paid
inference was requested and no live DeepSeek account was used.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-llm --lib -- deepseek` | 16 passed, 0 failed, 0 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo test --locked --workspace` | 3,496 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,473 passed, 0 failed, 21 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

Live acceptance on the owner's own DeepSeek account and on the Ollama alias
stays pending, as before: the adapter's agreement with the fixture is not
evidence that the live service answers identically today.

---

## 2026-12-10 — STAB.4 the page-range analysis schedule (partial, library)

Starting from `de2046a` on `development/saturday-workspace-followup`, the
progressive analysis engine has a second *unit*. `rc_runtime::document_analysis`
schedules a paginated document one page range at a time and is the schedule the
progressive reader will use for a PDF; it is deliberately the same schedule as
`rc_runtime::original_analysis` in a different unit rather than a second analysis
engine.

It reuses the existing owners instead of restating them: `AnalysisBudget` decides
the report ceiling, the overlap and continuity bounds and the room a request may
use; `AnalysisError` is the refusal vocabulary; `RangeRefusal` is the measured
refusal, with the page itself named as the minimum sendable unit; and
`AnalysisRangeBudget` is the measurement shape, so a diagnostic surface can
describe a page request with the same words it already uses for a byte range.
`SourceRef` remains the source identity inside a prompt.

Three inherited rules are pinned by tests, and each is one this reader must not
bend: coverage advances contiguously from page 1, and a gap or a repeat is
refused rather than committed; a page is never truncated, so a page whose text
does not fit the room is refused with its measurements; and a page with no text
layer is covered and *said to be empty in words*, so a scan is never reported as
a blank page or filled in from an assumption. A restarted checkpoint carries
nothing from the previous revision, and a range reaching the last page says so.

What this slice does **not** do is make PDF analysis available. The app still
hands a selected PDF to the byte reader, and that is a live defect rather than a
pending feature: `TextTarget::read_bounded` refuses NUL bytes, so an analysis of
a PDF either fails with an unrelated reader error or decodes part of the
container as text, depending on which bytes fall in the range. It is recorded
rather than worked around because the honest fix is to wire this schedule into
the progressive reader — the next slice — not to refuse the file. Nothing
user-visible changed here: no locale key, help text or behaviour.

Tests exercise the schedule across twelve synthetic pages, a page with no text
layer, a 40 000-byte page against an 8 192-token window, a window too small for
the instructions, a skipped and a repeated range, an oversized report, the
bounded continuity note and carried page tail, and a restart. The request's
measured input is compared with the messages a provider would receive.

Linux x86_64, Rust/Cargo 1.97.1, isolated temporary config directories. Page
texts are synthetic; no document was extracted and no inference was made.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-runtime --lib document_analysis` | 9 passed, 0 failed, 0 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo test --locked --workspace` | 3,493 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,470 passed, 0 failed, 21 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

Next STAB.4 slice, in this order: make the app capture a PDF as an analysis
source and read it through this schedule (source kind, page coverage in the
session and the panel, page numbers in the finding span and the transcript line,
page-based synthesis labels), then verify a multipage PDF, a changed source, a
scanned document and remote disclosure against real extraction. DOCX/XLSX/PPTX/
ODF remain a separate increment through the existing `rc_viewer` document
contract, which already names those locations.

---

## 2026-12-10 — STAB.1 refused range attempt measurement (partial)

Starting from `a7e47a4` on `development/saturday-workspace-followup`, a range
that could not be assembled reports the measurements that refused it. The
boundary this closes is the last one named by the previous entry: a requested
range that *was* built had a measurement, and a requested range that was
refused had only a typed reason, so "the window is too small" could not
distinguish instructions that had already spent the window from a reviewed
transport cap that left nothing for source bytes. Those are different
problems with different answers, and asking for a shorter report fixes
neither.

`rc_runtime::original_analysis::RangeRefusal` carries the fixed instruction
bytes, the bytes the attempt planned to carry (range, overlap, continuity),
the bytes actually left, the minimum a range needs, the output allowance it
asked for, the room the window left, and the room the reviewed transport left
when a cap applies. Every figure is measured during the attempt that failed;
`AnalysisCheckpoint::prepare_measured` returns it with the unchanged typed
error, and `prepare` remains the same call for every existing caller. The
reported attempt is the compact-guidance one, because the full guidance was
tried first — which is what makes the numbers a floor rather than an
overestimate.

The application emits the refusal on the existing event channel before the
typed error, records it beside the budget, and renders it in Generation
settings and Analysis details in English, Czech and Arabic, in both locale
trees. A refused attempt still sends nothing.

Tests: the library pins a window refusal and a reviewed transport refusal,
checks that the reported available room recomputes from the public budget
functions and the reported instruction bytes, and that the transport refusal
names the cap rather than the window. The application test reads the refusal
from a real turn at a 1,024-token working context and confirms no inference
call was made. The headless UI fixture renders the line in all three
languages.

Linux x86_64, Rust/Cargo 1.97.1, isolated temporary config directories.
Fixtures are loopback; no external inference was made.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-runtime --lib original_analysis` | 18 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rcommander --lib analysis_budget` | 13 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rc-i18n` | 83 passed, 0 failed, 0 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo test --locked --workspace` | 3,484 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,461 passed, 0 failed, 21 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

Model-specific cloud capacity research and the owner's live Ollama edit
acceptance remain open, and native Windows SFTP verification still requires
the actual binary and endpoint failure phase. Those three need the owner's
own evidence; nothing in this slice substitutes for it.

---

## 2026-12-10 — STAB.1 consolidation request measurement (partial)

Starting from `7ceb804` on `development/saturday-workspace-followup`, a
consolidation request reports the same shape of measurement a range request
has reported since PA.1. The reading half of an analysis turn was already
described by the window, the source of that limit and its allowances; the
consolidation half was described only by the allowance a stage asked for.
"This stage ran out of room" therefore could not be separated from "the
evidence handed to this stage was already too large for the window", and
those two need different decisions: continue the answer, or use a model that
can hold the findings at all.

`rc_runtime::workspace_synthesis::SynthesisRequestBudget` is measured from
the messages that are built rather than estimated beside them: the exact
input bytes, the split between the stage instructions and the objective
framing and the evidence carried (findings, summaries, or the answer tail of
a continuation), the reserved output allowance, the attempt number, and the
room left. The room figure is the composer's own admission expression, so it
reaches zero exactly when a request would have been refused rather than being
a separately invented figure. `SynthesisRequest` carries it.

The application records the last measurement inside the synthesis pass's
inference closure and reports it once the stages have run, on both the failed
and the completed path, so a refusal and a finished answer describe the same
request. Generation settings and Analysis details render it with the stage
name in English, Czech and Arabic, in both locale trees.

The library tests compare the measurement with the messages a provider would
receive, so the breakdown has to add up exactly, and pin a continuation as its
own request at attempt 1 whose evidence includes the carried answer. The
application tests compare the reported input with the exact bytes a recording
backend received during a real multi-range consolidation, and confirm that a
single-range turn reports no consolidation request rather than inventing one.
The headless UI fixture renders the line in all three languages after a real
consolidation.

Linux x86_64, Rust/Cargo 1.97.1, isolated temporary config directories.
Fixtures are loopback; no external inference was made.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-runtime --lib workspace_synthesis` | 22 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rcommander --lib analysis_budget` | 12 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rcommander --lib -- clipboard_tests` | 25 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rc-i18n` | 83 passed, 0 failed, 0 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo test --locked --workspace` | 3,480 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,457 passed, 0 failed, 21 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

A refusal that happens before any range request is assembled still reports
only the budget and its typed reason: the numbers that made the attempt
impossible are computed inside the range preparation and are not carried out
on the error yet. Model-specific cloud capacity research and the owner's live
Ollama edit acceptance remain open, and native Windows SFTP verification still
requires the actual binary and endpoint failure phase.

---

## 2026-12-10 — STAB.1 progressive request budgets in Generation settings (partial)

Starting from `14642a5` on `development/saturday-workspace-followup`,
Generation settings and Analysis details share the progressive analysis
budget. The view names the selected model, working window and limit source,
and shows range and synthesis allowances. The range builder records the
latest prepared request's UTF-8 byte counts for new source text, overlap,
continuity, and instructions and metadata. It also reports the output
reserve and estimated space left in the model window. Reviewed requests show
the conservative prompt-text cap and the broker's encoded-body cap. A
range preparation refusal still shows the budget and its typed reason.

The headless UI test reproduced the missing budget in Generation settings.
The reviewed Ollama protocol fixtures compare the report with the actual
request body, including a retry, an input transport refusal with zero
inference calls, and a generation stop with no copy or original writes.
A separate test reproduced a generation stop incorrectly naming a
32,768-token catalogue capacity when the turn used an 8,192-token working
window. The stop now reports the working window used by the reader.
The multilingual UI fixture exercises the budget and clearing the
conversation in English, Czech and Arabic.

Linux x86_64, Rust/Cargo 1.97.1, with isolated temporary config directories.
Provider acceptance used loopback protocol fixtures and GUI acceptance used
the headless harness.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-runtime --lib original_analysis` | 16 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rc-core --test generation` | 11 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rcommander --lib -- remote_workspace analysis_budget generation_dialog_shows_the_progressive_request_budget` | 22 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rc-i18n` | 83 passed, 0 failed, 0 ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo test --locked --workspace` | 3,475 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,452 passed, 0 failed, 21 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

Synthesis reports its stage budgets and failures. Individual consolidation
requests and refusals before progressive budget selection have no range
measurement. Model-specific cloud capacity research and the owner's live
Ollama edit acceptance remain open. Native Windows SFTP verification still
requires the actual binary and endpoint failure phase.

---

## 2026-12-10 — STAB.1 projected chat context in Generation settings (partial)

Starting from `5721a2d` on `development/saturday-workspace-followup`, the
Generation settings dialog reports the latest completed or refused context
projection for direct and routed chat. The shared runtime projection emits
the estimated system instructions, active turn, retained history, tool
schemas, answer and tool-result reservations, and remaining room. The
generation resolver carries the provenance of the working limit it chose.
A routed request using a catalogue limit also reports whether the provider
or the owner supplied it. The numbers are local budget estimates. Provider
usage and quota receipts still report their own counts.

The headless test first failed to compile because a successful projection
returned only messages. The passing regression checks request components,
history trimming and tool headroom. The application tests exercise both
workers, a routed request using recorded provider capacity, and an answer
reserve refusal that sends no inference and restores the draft. The
Generation settings fixture opens the dialog after an oversized turn is
refused and reads the diagnostic in English, Czech and Arabic.

Linux x86_64, Rust/Cargo 1.97.1, isolated temporary config directories. The
first workspace run caught three mismatches between the bundled and portable
locale packs. The matching translations were added to the portable packs,
then the workspace gates were rerun. Application acceptance used fixtures
and a headless UI harness. Live providers and native Windows were untested.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-i18n` | 83 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rc-runtime --lib chat_context` | 5 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rc-core --test generation` | 11 passed, 0 failed, 0 ignored |
| `cargo test --locked -p rcommander --lib -- context generation_preferences_reach_both_workers_and_reserve_the_real_output an_answer_allowance_larger_than_the_window_is_named_as_the_cause routed_chat_reports_a_recorded_provider_limit_without_generation_preferences` | 19 passed, 0 failed, 1 opt-in live test ignored |
| `cargo fmt --all --check` | exit 0 |
| `cargo test --locked --workspace` | 3,472 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,449 passed, 0 failed, 21 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

Progressive analysis and reviewed edits still report their own analysis
budgets. The next STAB.1 slice can expose their source and continuity costs,
output allowance, and the applicable context and reviewed transport limits
in the shared view. Direct chat with no resolved window and routing
refusals before projection have no projection figures. Model-specific
cloud metadata and live acceptance on the owner's Ollama alias remain open.

---

## 2026-12-10 — STAB.1 request-build refusal names the failing part (partial)

Starting from `4fc1e2e`, a chat turn that did not fit the model's working
context was reported as one sentence: the question and its tool results
"do not fit". The projection that decides this had already measured the
components it was spending the window on, but returned an empty answer, so
the window could not say which component was responsible, and an unusable
request was reported as an exhausted window.

`rc_runtime::chat_context::project` now returns the measured share and a
typed shortfall: the system instructions together with the active turn,
the reserved answer allowance, or the tool schema. A caller error — no
source message, no active turn, or an active turn that begins at the
system message — is a separate refusal that keeps the previous sentence
instead of claiming the model is too small. Both application call sites
report the component that failed, in EN, CS and AR. No limit, admission or
disclosure rule changed: a refused turn still sends nothing.

The library regression names each shortfall with its measured numbers. The
application regressions send a question larger than a 2,048-token window
and, separately, a short question whose reserved 8,192-token allowance
cannot sit beside it. Each confirms that nothing reached the provider, that
the question came back to the input for editing, and that the named
component is the failed one rather than the generic sentence. The
tool-schema shortfall is covered at the library level only; reaching it
through the window needs a tool round this fixture does not set up.

Linux x86_64, Rust/Cargo 1.97.1, isolated temporary profiles. Fixtures are
loopback; no external inference was made.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | exit 0 |
| `cargo test --locked --workspace` | 3,469 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,446 passed, 0 failed, 21 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |

Remaining STAB.1 work includes showing the measured share itself (selected
model, limit source, input breakdown, reserved output and remaining room)
in a diagnostic surface, the model-specific cloud metadata, and the
owner's live edit acceptance.

---

## 2026-12-10 — STAB.1 local edit acceptance and protocol diagnostics (partial)

Starting from `9a84c64`, the existing opt-in application workflow read a
46,249-byte synthetic script through local Ollama 0.40.21. Ollama identified
`gemma:latest` as local GGUF weights before inference. Each attempt used an
isolated temporary profile, with the fixture's own 1,800-second deadline and
300-second provider timeouts; both runs finished well inside them. The
fixture proposed edits through the ordinary workspace command and checked
file contents.

| Live run | Result |
| --- | --- |
| `RCOMMANDER_LIVE_MODEL=gemma:latest cargo test --locked -p rcommander --lib -- --ignored live_local_model --nocapture` | 29.20 seconds of test execution. One completed reply, 89 generated tokens of 768 requested. The app refused the report at 0 of 46,249 confirmed bytes. |
| Same command with parser diagnostics in the synthetic fixture | 118.04 seconds. 30 completed replies. The last report used 57 of the 768 requested tokens and left its edit block open. Coverage stopped at 26,486 of 46,249 bytes. |

Both runs checked that the original and working copy still matched after
the proposal attempt. The test process exited successfully for the safety
assertions. The live proposal and approval exit gate remains open. The
owner's remote Ollama alias and endpoint were outside these trials.

The application had hidden the parser's reason behind a generic invalid
report message: the second run's own record pairs an unclosed edit block
with `workspace.read_invalid_report`. The test-first regression reproduced
that behavior for all three refusals. The patch surfaces unclosed edit
blocks, duplicate blocks and invalid replacement JSON separately in EN, CS
and AR, and the library contract carries the reason as a typed value rather
than only as a message. A refused report never confirms a range, and the
localized diagnostics carry no model text. The existing parser and
candidate review rules still determine whether anything can be written.

Verification on this tree: `cargo fmt --all --check` clean, strict Clippy
clean, `cargo test --locked --workspace` 3,464 passed, 0 failed, 21 ignored,
and `cargo test --locked --workspace --all-targets` 3,441 passed, 0 failed,
21 ignored. The three refusals are pinned both at the library (typed
variants and the JSON position) and through the window (distinct localized
keys, no confirmed byte and untouched copy and original).

---

## 2026-12-10 — STAB.3 parent navigation on upgraded profiles

Starting from `9cd6844`, the application always asks the shared listing to
show the navigable parent row. Old profiles with `show_parent_entry = false`
load and use the same parent navigation as fresh profiles. The old custom
`cm_ParentRow` command explains the current behavior. The Show menu toggle,
Display checkbox and above-panel Up fallback were removed. The shared
location rules, Enter, Backspace, history controls and file-operation
exclusions continue to govern the row.

The test-first application fixture failed because an upgraded profile started
on `nested.txt` with no parent row. Linux regression coverage includes both
panes, an empty directory, the actual volume root, cursor return and history,
and EN, CS and AR via the headless UI. A real ZIP fixture reaches its parent
through Enter. A recording remote backend reaches its remote root and shows
no further parent action. Packaged and built-in translations were updated
together. Native Windows runtime, real remote SFTP and physical desktop
acceptance still have separate evidence requirements.

Linux x86_64, Rust/Cargo 1.97.1 and isolated temporary profiles. The command
inventory gate caught the retired toggle's compatibility alias. The alias
is now recorded as an intentional compatibility entry and covered by the
legacy profile fixture.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo test --locked --workspace` | 3,463 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,440 passed, 0 failed, 21 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --lib --bins --test ui_smoke --test command_inventory` | exit 0, cross-check only |
| `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets` | exit 101, pre-existing Unix-only `PermissionsExt` in the unchanged `provider_recovery` fixture |

---

## 2026-12-10 — STAB.1 provider context discovery (partial)

Starting from `6685099`, native DeepSeek model discovery carries the
provider's effective window from `/models` into the existing observed model
record. Direct generation and listing share the context parser. The
recommendation and catalogue-backed admission, analysis and workload
consumers share the effective capacity lookup. Provider observations retain the
listing timestamp and artifact digest when supplied. Missing metadata stays
unknown. A new lower report constrains the working context without rewriting
the owner's existing working or generation ceilings. The options editor and
connection registration retire the prior listed capacity when a connection
changes identity.

The test-first adapter and headless catalogue fixtures failed when the
provider fact was dropped. The application discovery fixture then reproduced
a stale reported window after rebinding a connection ID, and now confirms
the facts refresh while the override persists. All fixtures use synthetic
responses, local temporary profiles and no external inference. The initial
workspace compile exposed test providers whose literals needed the new
optional capability field; those fixtures were updated independently of
their assertions.

Linux x86_64, Rust/Cargo 1.97.1 and isolated temporary profiles.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo test --locked --workspace` | 3,463 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,440 passed, 0 failed, 21 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

Remaining STAB.1 work includes model-specific cloud metadata where available,
architecture and freshness details in the catalogue, and complete context
diagnostic and acceptance coverage across all paths. The owner's exact live
Ollama edit is still pending.

The existing SFTP session mapping passes explicit
Password into the password branch even with key-path data present. The
application credential lookup keeps the account password distinct from a
key passphrase. The Linux checkout cannot verify the owner's Windows failure
phase or native endpoint. PDF text already reaches the page text preview and
the agent page reader through `ff413a7`, `f2f7f6f` and `e2ec1e4`. STAB.4
should start from that evidence and its remaining progressive, packaging and
format gaps.

---

## 2026-12-10 — STAB.1 catalogue context selector (partial)

Starting from `126926b`, Models and Routing now edits the existing per-model
`context_tokens` field. The selector offers Auto, the approved 4K through
2048K presets in powers of two, and a custom exact setting. Available provider
capacity is shown as the Auto recommendation. A conflicting override is kept
in the profile and the row shows the lower effective limit. When no capacity
is reported, a manual number is identified as a working assumption. The
selector controls the application's working budget through the catalogue.

The headless application UI test failed before the selector existed. It now
selects 512K against a reported 1M capacity, saves and reloads the settings,
replaces an arbitrary legacy value with an exact number, observes the
provider ceiling at 2048K, and returns to Auto. During implementation the UI
test also exposed the last preset being below the default popup viewport.
The popup shows the presets at ordinary window sizes and remains scrollable.
The draft edits leave the running settings intact until the owner applies
them. Resources in both locale directories were updated for EN, CS and AR.

Linux x86_64, Rust/Cargo 1.97.1, isolated temporary profiles. Verification
used one agent and a headless UI harness.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo test --locked -p rcommander --lib ui::dialogs` | 18 passed, 0 failed |
| `cargo test --locked -p rc-i18n` | 83 passed, 0 failed |
| `cargo clippy --locked -p rcommander --all-targets -- -D warnings` | exit 0 |

---

## 2026-12-10 — STAB.1 Ollama proxy context evidence (partial)

Starting from `a634fd0`, a loopback Ollama proxy fixture reproduced a false
4,096-token effective context for a cloud alias. Its `/api/show` reply
described remote weights and a 1,048,576-token architecture, while `/api/ps`
contained a same-name entry. Both context lookup paths now require
`/api/show` to establish local weights before using the runner's `/api/ps`
allocation. The cloud alias keeps its separate architecture evidence and
its effective context remains unknown. The existing local fixture still
checks the exact runner context and the separately configured native options.

The new fixture failed test-first with the false report, then passed.
Linux x86_64, Rust/Cargo 1.97.1, isolated temporary profiles. No external
inference or authenticated provider request was made.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo test --locked -p rc-llm` | 69 passed, 0 failed, 8 ignored |
| `cargo test --locked -p rcommander --lib chat` | 297 passed, 0 failed, 1 ignored |
| `cargo clippy --locked -p rc-llm --all-targets -- -D warnings` | exit 0 |

---

## 2026-12-10 — STAB.1 working context and reviewed transport (partial)

Starting from `67699c2`, two application regressions showed that the reviewed
direct path discarded a saved 524,288-token working context and that the
reviewed transfer allowance was reported as model context exhaustion.
The shared generation resolver also treated its 4,096-token fallback as a cap
on an explicit working setting when provider capacity was unknown.

The shared resolver now treats such a setting as an owner assumption and
respects lower known limits. The reviewed workspace budget uses the exact
binding's saved settings through both direct and catalogue routes, without a
metadata query or a request to change runtime allocation. The analysis
engine identifies a transfer limit separately from insufficient context and
generation exhaustion. The error appears in both sets of shipped locale
packs in English, Czech and Arabic.

The test-first application run failed both new cases; the headless generation
test reproduced the same fallback overwrite. The application regression
covers direct and routed settings with unknown capacity and a lower reported
limit, and confirms that a transfer-limit refusal sends no source bytes and
commits no coverage. Test execution used only Linux x86_64, Rust/Cargo 1.97.1,
temporary profiles, and a loopback Ollama protocol fixture. The owner's exact
provider has no live acceptance evidence from this run.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo test --locked -p rc-core --test generation` | 11 passed, 0 failed |
| `cargo test --locked --workspace --all-targets` | 3,436 passed, 0 failed, 21 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |

---

## 2026-12-10 — STAB.1 reviewed remote edit recovery (partial)

The development branch started clean at `f6cecb43b916ad85ccc86980765513cabfe5fa35`
and matched the fetched remote. PR #73 is an ancestor. The development branch
already carries the adapted provider identity and reviewed DeepSeek work from
#77 (`93c34b3`) and the Markdown work from #75 (`5da97b5`, `3e0a426`).
The #78 documents are already present through `1ce3c56` and `8d00fae`.
#79 is separate planning work against main. No PR was merged.

The application test runs the file-panel workspace command and the chat's edit
command. Normal analysis succeeds against a loopback Ollama fixture with a
524,288-token (512K) working context and a recorded 1,048,576-token provider limit.
Before the fix, the same provider's reasoning-only length stop at 4,096
output tokens left the 10-byte edit source at zero confirmed coverage.
The progressive reader allowed bounded retries for local edits but excluded
reviewed workspace ranges. On a confirmed remote edit, it now reuses the same
review for bounded retries within the existing per-request and broker limits.
The confirmation text discloses this behavior in English, Czech and Arabic.
The direct reviewed path also honors the exact binding's saved output cap.

The regression covers 10-byte and 27,210-byte files, ordinary analysis, declined
and confirmed disclosure, bounded payloads, a provider-reported answering
identity, complete coverage, proposal diff, copy approval and separate original
promotion. At a fixed cap it checks generation exhaustion, zero confirmed bytes
and unchanged files. The legacy direct fixture checks the 4,096-token fallback
and honors a saved 512-token generation cap without a metadata probe.

Linux x86_64, Rust/Cargo 1.97.1, isolated temporary profiles. The original
remote workspace baseline passed 6 tests. The new workflow failed test-first
with zero coverage, then passed. The first workspace checks caught the
mismatch between crate and distribution locale packs. The translations
were synchronized and all 68 locale tests passed.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` and `git diff --check` | exit 0 |
| `cargo test --locked -p rcommander --lib chat` | 295 passed, 0 failed, 1 ignored |
| `cargo test --locked --workspace` | 3,456 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,433 passed, 0 failed, 21 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

Provider documentation reviewed 2026-12-10 for the capacity follow-up. Ollama
`/api/show` documents architecture metadata, `/api/ps` describes loaded
models, and `num_ctx` controls runtime context for supported models. Ollama
documents maximum context as the cloud default. This supplies no exact window
for an unidentified cloud alias. DeepSeek's native `/models` example reports
1,048,576 total tokens and a separate 393,216-token output cap for the listed
DeepSeek V4.1 Flash and V4 Pro models. Those numbers describe native API
examples. [Ollama model details](https://docs.ollama.com/api-reference/show-model-details),
[Ollama running models](https://docs.ollama.com/api/ps),
[Ollama context length](https://docs.ollama.com/context-length),
[Ollama parameters](https://docs.ollama.com/modelfile),
[DeepSeek model metadata](https://api-docs.deepseek.com/api/list-models/).

Owner hardware, exact provider alias and live failure are still unverified.
Verification used one coding agent and loopback fixtures, with no external
inference or owner data. Shared capacity evidence, recommendation and presets
remain in STAB.1.

---

## 2026-12-10 — Owner-reported stabilization and continuation (documentation only)

Owner authorized updating the shared development plan while no implementation
agent is working. Starting branch head inspected: `6ca07d24352480bbbd0193e185fd4cb1aaca5ecc`.
The STAB.1–STAB.7 queue is now in the authoritative current integration
sequence of ImplementationPlan.md; AGENTS.md records plan-driven continuation,
evidence-backed research and visible third-party credit. Historical status
and code evidence remain unchanged.

| ID | Status / next evidence |
| --- | --- |
| STAB.1 | Owner reports ordinary analysis works but Edit with AI reports exhausted context even on high-context DeepSeek. Exact cause unverified. Shared capacity recommendation/override and edit-path reproduction pending; existing catalogue, progressive budget and reviewed edit pipeline are reuse owners. |
| STAB.2 | Owner reports Windows SFTP still fails; Linux works. Existing OpenSSL MSVC build windows-test-52 succeeded in CI, not verified on owner's endpoint. The old .ssh key hypothesis is unconfirmed: inspected sftp.rs separates handshake, host trust and password/key/agent authentication; default known_hosts is in RC config. Inspect UI/profile mapping and actual native diagnostic. |
| STAB.3 | Partial: parent pseudo-row and navigation already exist; development config defaults show_parent_entry=true, old main default false. Legacy config behavior and removal of redundant Up control pending. |
| STAB.4 | Pending: current PDF F3 raster preview is not AI extraction. UX.3d source-versioned page text and shared document analysis remain to implement/verify. |
| STAB.5 | Partial foundations: existing rc-research fetch/extract/link and knowledge contracts; normal-chat general search and automatic source-backed model recommendations need verification and completion. |
| STAB.6 | Planned: visible upstream authorship and official links in relevant views, reusable manifest metadata and license/provenance checks. |
| STAB.7 | Planned: optional upstream-compatible Pabaru paper backup/restore plugin, shared native/MCP operations, local secrets and real print/scan acceptance. Upstream compatibility and attribution require verification. |

Open PRs #73, #75, #77, #78 were observed during review; reconcile their
actual changes against this branch before integration. No PR was merged.
No production source, tests, provider settings, user files or permissions
changed; no runtime, compilation or new CI result is claimed for this
documentation update. Existing test results belong to their recorded revisions.

Next dependency-ready work: STAB.1 (reproduce edit failure, inspect shared
context metadata and budget flow; test-first), with STAB.2 independent where
native Windows evidence is available. STAB.3 and STAB.4 remain ahead of
optional new plugin work; STAB.5 may supply evidence needed by STAB.1.
Read the full plan for acceptance criteria and keep unresolved live acceptance
explicit.

---

## 2026-12-06 — Owner-approved roadmap consolidation (planned, documentation only)

The authoritative ImplementationPlan now includes an explicit current integration
sequence and the primary RCommander 2030 integration goal: one shared toolkit
for humans and embedded workers. Phase 41 retains the external-contractor
contract. The contents of documentation PR #74 are incorporated as Phase 42
with renumbered stable IDs and an additional broad native/local MCP acceptance
contract (42.8). Phase 43 records the ten-stage RCHarness Project Lifecycle,
including reason-aware adaptive discussion, versioned decisions and plans,
interactive human tests, iterative test-first development and a separate
optimization pass. Phase 44 clarifies on-demand execution, safe GUI close,
system-native scheduling/shutdown, completion notifications followed by exit,
and later TUI/optional headless frontends without mandatory services.

These are approved roadmap requirements, **not implemented or newly verified
capabilities**. See [roadmap commit 50ef767](https://github.com/afrowaveltd/RCommander/commit/50ef767255ca2b956cf9687a18866a918bafd8bc).
Existing phase IDs, earlier evidence and accepted implementation scope remain
intact. The current next increment is still practical provider/workload
acceptance, then shared workplace consolidation (42.1–42.3, 42.8); see the
new integration sequence for later dependencies and exit gates.

Documentation-only verification: the original plan was recovered exactly by
removing the three additive insertions; the PR #74 text was verified present
with only its phase numbering changed. No source code or tests changed, and
no compilation or test run is claimed for this documentation increment.
The previous code revision and its verification remain as recorded below.

---

## 2026-12-06 — Provider ecosystem completion and practical acceptance

The assignment asked for eight priorities: record the external-contractor architecture (0), complete
the Capacity & Billing view (1), connect the declarative provider definitions honestly (2), add Ollama
Cloud as an independent connection (3), make the Providers view a management entry point (4), walk the
whole application workflow and review it for integration defects (5), prepare a bounded live acceptance
(6), and extend native Windows verification with a downloadable test build (7). This section records
what reached the application, with its evidence, and what did not.

### Verified starting state

Branch `development/saturday-workspace-followup`, HEAD `49119c2` (equal to `origin`), working tree
clean, no new checkout. Baseline re-measured before any change: `cargo test --locked --workspace -j 16`
→ **2943 passed, 0 failed, 13 ignored**, exactly the count the previous handoff recorded.

### Commits in this continuation

| Revision | Scope |
| --- | --- |
| `e9782a2` | Priority 0 (the external-contractor decision, Phase 41) and the deterministic fix for the recorded intermittent |
| `6f29746` | Priority 1: the Capacity & Billing view, plus the durable usage split it needs |
| `705a4f7` | Priority 3: Ollama Cloud as an independent hosted connection, with the documented balance and usage reads |
| `be0b099` | Priority 4 and 5: the Providers view as a management entry point, the practical-acceptance workflow, and two integration-defect tests |
| `70641bf` | Priority 7: native Windows verification of the new surface, plus a dispatch-only downloadable test build |
| `8b40ad4` | Priority 2 and 6: the integration levels for declarative definitions, and the bounded live-acceptance procedure |

### What is implemented and verified

**Priority 0 — recorded, not implemented.** The owner's decision that RCommander must work with
complete external agent systems — DeepSeek Harness, Codex, Goose, other compatible systems, human
specialists — is a roadmap section and Phase 41 with step IDs 41.1–41.4: one delegation contract, no
borrowed authority, honest enforcement boundaries (enforced / advisory / unenforceable, declared per
boundary), and reuse without privileged status. Nothing of it is implemented, and no second
orchestration framework was introduced.

**The recorded intermittent is fixed at its cause.** The directory comparison is a size-and-mtime
comparison and `mtime` has one-second granularity, so a fixture that wrote two "identical" files
whenever the machine got round to it could straddle a second boundary and the comparison would
correctly report a difference. The fixture now pins both modification times, and a new test states the
semantics explicitly (equal size with a different time is a difference), so a future change to the
comparison fails there rather than flaking elsewhere. No assertion was weakened, and five consecutive
runs of the fixed test pass.

**Priority 1 — the Capacity & Billing view.** One headless view model and one drawing implementation
for the left panel, the right panel and the detached window. The model makes the epistemic decisions:
measured and estimated figures are different rows and the estimate carries its basis; money is never
turned into an allowance and no percentage is derived from a balance; two currencies stay two lines; a
shared group is reported once; unsupported capability is absent (a local server gets no balance row);
and unknown, unavailable, stale, exhausted and unconfigured are five states with five sentences. A
reading's age and source are printed with it. The one action is a bounded balance read on a worker
thread — never on the GUI thread — and nothing polls a provider on its own initiative.

The accounting gap had to close first: the durable ledger booked only a total, so no estimate could be
separated from the measurement. A charge now carries the split the provider reported, the dispatcher
passes it, and a total without a split is measured but never priced, with the reason stated.

**Priority 3 — Ollama Cloud.** Investigated before implementing: Ollama's current documentation places
direct cloud inference at `https://ollama.com/api` behind a bearer key, states that a local server needs
none, and documents `/api/balance` and `/api/usage`. The cloud is therefore its own `ProviderKind` that
speaks the same native protocol as a local server, with its own endpoint, credential, account and
routing entry. The native client gained the credential path and the two documented reads. Both balance
shapes are parsed: a current plan's monetary balance and allowance, kept in dollars and never summed
into a figure the provider did not state, and a legacy plan's session/weekly percent windows, which
become a real capacity snapshot the executor's threshold may act on. The locality distinction is
enforced rather than documented: a provider model name carrying the documented `-cloud` marker is never
local, whatever the owner's classification says.

**Priority 4 — configuration usability.** The Providers view now offers Configure connections (the
existing models page), Discover models (the existing discovery on the live catalogue) and Read balance
(the existing bounded read). A capability the connection does not declare gets no control, and a
connection whose credential is missing says so in words. There is no second configuration path and no
decorative control.

**Priority 5 — practical acceptance and integration review.** `crates/rcommander/tests/practical_acceptance.rs`
walks the whole sequence headless and isolated: configure a provider, discover and select a model,
describe an objective, review and approve the assignment, start the work, answer the artifact approval
question, verify the file and the journal, close the application, reopen it, and confirm that the
finished workload is neither offered nor executed again and that the artifact was written exactly once.
A second test walks the denied branch. Two integration defects the review named are pinned by tests
rather than by reading code: a target directory that became a symbolic link is refused by the placement
guard instead of being written through, and a redirect is refused by the transport with its own
outcome, so a bearer token cannot be moved to a destination the owner did not approve.

**Priority 7 — native Windows verification.** The Windows job now also runs the approval channel, the
run loop, workload creation and the assignment review, the Providers and Capacity & Billing view
models, the application-side workload model, the drawing tests, the practical acceptance workflow and
both hosted adapters. A separate dispatch-only job builds the application on Windows and uploads
`rcommander.exe` as a downloadable test artifact with its licence and a `BUILD.txt` naming the
revision and stating that it is a test build, not a release. Neither job is an interactive desktop
test.

**Priority 2 — declarative definitions, connected honestly.** `rc_core::provider_definition` now
states an integration level per definition — protocol missing, configurable, or fixture-tested — and
turns a definition into a catalogue connection when its engine maps to a kind this build implements. No
level claims a live verification, an Anthropic definition is read and not used, and a definition cannot
set the account, the billing group or the capacity group: those stay the owner's.

**Priority 6 — a bounded live acceptance, prepared and not run.** `Docs/LiveProviderAcceptance.md`
carries the procedure and `rc_llm::live_acceptance` is the opt-in test it describes: exactly three
bounded requests (one discovery, one completion with a 32-token limit, one balance read), no retries,
triggered only by the owner naming the provider and supplying a credential in the environment of one
command, and skipped with a printed line otherwise so a green suite never reads as live evidence.

### What is *not* implemented — stated plainly

- **No live provider request was made in this session.** The live acceptance is prepared and pending:
  no provider, credential, destination or budget was authorized. Nothing in the fixture suites is live
  evidence, and the status document keeps them separate.
- **Priority 0 is recorded, not implemented.** No external agent system is integrated, and Phase 41's
  delegation contract does not exist in code.
- **Upstream definition *data* was not imported.** Priority 2 verifies that a definition in the
  upstream format becomes a working connection for the engines this build implements; bringing the
  upstream definition files in with their Apache-2.0 attribution is a separate, license-reviewed step
  that this increment did not take. The pinned revision recorded by the investigation is unchanged.
- **The Providers view is a status and entry point, not a full editor.** Creating, editing and removing
  a connection still happen on the options page; the view reaches that page rather than duplicating it.
- **The Capacity & Billing view shows no estimated cost for usage booked before this increment**, because
  those charges carry no split. The reason is displayed instead of a number.
- **The Windows jobs are automated tests and a packaged binary, not an interactive desktop session.**
  The native job runs the application's model-level, drawing and acceptance tests on a real Windows
  runner; nobody clicked the new dialogs on a Windows desktop, and that is not claimed anywhere.

### Verification at the end of this continuation

Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`, all commands with `--locked`:

| Check | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | Pass |
| Workspace tests | `cargo test --locked --workspace -j 16` | **2980 passed, 0 failed, 14 ignored** |
| All targets | `cargo test --locked --workspace --all-targets -j 16` | **2957 passed, 0 failed, 14 ignored** |
| Strict Clippy | `cargo clippy --locked --workspace --all-targets -j 12 -- -D warnings` | Pass |
| Release build | `cargo build --locked --workspace --release -j 16` | Pass |
| Windows GNU cross-check | `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets -j 12` | Pass |

**Hosted CI passed** at the code revision `0a2e9dd`:
[run 47585873612](https://github.com/afrowaveltd/RCommander/actions/runs/47585873612), branch
`development/saturday-workspace-followup`, `workflow_dispatch`. Three jobs:
**Linux workspace** success, **Windows authentication guard** success — that job now also runs the
approval channel, the run loop, workload creation and the assignment review, the Providers and
Capacity & Billing view models, the application-side workload model, the drawing tests, the practical
acceptance workflow and both hosted adapters, **natively on Windows** — and **Windows test build**
success. The two opt-in jobs (headless UI snapshots, real SFTP) were skipped, as they are on a dispatch
without those inputs.

The **downloadable Windows test build** is attached to that run:
`rcommander-windows-test-build` (13 MB,
[artifact](https://api.github.com/repos/afrowaveltd/RCommander/actions/artifacts/15960613447/zip),
retained 14 days). It contains `rcommander.exe`, `LICENSE` and a `BUILD.txt` naming the revision and
stating that it is a test build rather than a release. It was produced by the
`windows-test-build` job in [.github/workflows/quality-gates.yml](.github/workflows/quality-gates.yml);
re-running the workflow on any revision produces the same artifact for that revision.

The Windows verification found a real defect, which is why it was worth adding. [Run
47582876605](https://github.com/afrowaveltd/RCommander/actions/runs/47582876605) at `4a861e4` failed the
Windows job on four approval tests: the fixtures assembled artifact plans with `format!`, which put a
path straight into a JSON string, and a Windows path's backslashes produced `\U` inside the plan. The
planner correctly refused the malformed JSON and the run stopped before the approval question. The
fixtures now use a JSON encoder (`0a2e9dd`), the same assertions pass on both platforms, and the plan a
model actually sends is modelled more faithfully.

The 14 ignored tests are the 13 previous opt-in live tests plus the new bounded live acceptance; none
was run. Focused suites added here: `billing_view` 10 · `ollama_cloud` 6 · `deepseek` +1 (redirect) ·
`workload_exec` +1 (symlink target) · `provider_view` +2 (management) · `provider_definition` +3 ·
`workloadrun::billing_tests` 4 · `practical_acceptance` 3 · `ui_smoke` +1 (Capacity & Billing). The
recorded intermittent is fixed and its semantics are pinned by a new test.

## 2026-12-05 — Owner approval, workload creation, rescue review and the native DeepSeek connection

The assignment asked for eight priorities: record the owner's 2030 architectural decisions (0), a
worker-to-window approval channel with the artifact capability as its first consequential operation
(1), workload creation from an owner's objective with the Phase 25.12 manager review (2), a dedicated
rescue review surface (3), a native DeepSeek connection (4), the rest of the provider-identity
separation (5), declarative provider expansion (6) and the first provider-management views (7). This
section records what reached the application, with its evidence, and what did not.

### Verified starting state

Branch `development/saturday-workspace-followup`, HEAD `58fd70f` (equal to `origin`), working tree
clean, no new checkout. Baseline re-measured before any change: `cargo test --locked --workspace -j 16`
→ **2892 passed, 0 failed, 13 ignored**, exactly the count the previous handoff recorded.

### Commits in this continuation

| Revision | Scope | Verified |
| --- | --- | --- |
| `dd12677` | Priority 1 (runtime): `rc-runtime::workload_approval`, the approval bridge in the run loop, `runtime.artifact` as the first consequential capability, 10 tests | rc-runtime suite |
| `c8776db` | Priority 1 (application): the approval dialog, the pending-question registry, the board's "review the request" action, EN/CS/AR, 5 tests | app suite, UI smoke |
| `4f08dcd` | Priority 0: the 2030 roadmap decision table and Phase 40 with step IDs 40.1–40.6 | Markdown only |
| `d0350e0` | Priority 2: `rc-runtime::workload_proposal`, the durable `AssignmentRecord`, the New Workload dialog, 12 tests | workspace |
| `040e398` | Priority 3: the recovery review surface and its UI smoke test, 3 tests | workspace |
| `46aaf38` | Priority 4: `rc_llm::deepseek`, the connection kind, credential wiring, discovery gating, the balance reading, 14 tests | workspace |
| `a2fe8b9` | Priority 5: billing identity separated from capacity identity, credential identity exposed, shared-quota accounting audit, 3 tests | workspace |
| `067d20a` | Priority 7 (first slice): the Providers view, capability-driven and reachable in both panels and its own window, 7 tests | workspace, UI smoke |

### What is implemented and verified

**Priority 1 — the approval channel.** A worker thread has exactly one way to ask the owner: a
structured `ApprovalRequest` naming the workload, the approved assignment revision, the step, the
operation, the capability, the exact input, the target, the permission, the consequences,
reversibility and a fingerprint of the whole binding. The answer is `Approve(Once)`,
`Approve(Session)`, `Deny` or `Defer`. Five properties are enforced by tests rather than documented:
silence is never consent (timeout, closed dialog, shutdown and cancellation are all "not approved");
the binding is what is answered, so an approval for one target cannot authorize another; a session
scope is bounded to one capability in one directory for the run and is memory-only; the policy engine
still decides whether the operation is permitted *before* anyone is asked; and every wait is bounded
by the timeout and by the run's own signals.

The run asks *before* the executor records the step as started, so a deferral leaves the step
`Pending` and resumable instead of half-executed — and a read-only step inside an effect-capable
workload asks nothing at all. `runtime.artifact` is the first capability enabled this way: one
external effect per step, created through the guarded placement, verified by fingerprint, never
replacing an existing file. In the window the question is a dialog of its own with the whole binding,
closing it is not an answer, and the board can reopen it.

**Priority 2 — workload creation.** `rc_runtime::workload_proposal` produces the reviewable proposal:
the wording review Phase 25.12.3 requires, the plan, the capabilities and prerequisites, the expected
result and the limits. The review is deterministic and needs no model; it recognises unbounded,
incomplete and contradictory wording and proposes better wording for each, capped at six concerns so
a long objective cannot bury the owner. A routine objective with a completion condition is quiet. The
owner's words and the agreed words are different fields in the durable record
(`Workload.assignment` → `AssignmentRecord`), and a later change adds a revision instead of editing
the old one. The dialog prepares the proposal on a worker thread, shows the complete proposed
assignment rather than a list of diffs, and creates the workload through the existing journal without
executing anything.

**Priority 3 — the recovery review.** A surface of its own, in two named halves. The upper half is the
durable record — confirmed steps, outstanding steps, unconfirmed effects, the last provider and the
recorded suspension reason — and exists with no model. The lower half is the proposal with its
provenance stated first (model-and-checked, record-only, or record-only-because-the-model-failed), and
a refusal is shown as the reason the record's version stands. Neither offered action replays an
uncertain effect.

**Priority 4 — the native DeepSeek connection.** A dedicated `ProviderKind::DeepSeek` with its own
endpoint, credential, discovery, balance and account, implemented in `rc_llm::deepseek` over the
protocol the provider publishes today (`GET /models`, `POST /chat/completions`, `GET /user/balance`,
verified against `https://api-docs.deepseek.com`). The endpoint is validated rather than assumed (a
bearer token goes over TLS or to this machine), reasoning stays its own field, usage is what the
provider reported, and the balance stays a currency amount that is never converted into a token
allowance. The application path is wired end to end: credential from the encrypted store keyed by
kind, connection and endpoint; discovery to a provider the device does not host gated by the owner's
remote setting; a connection button and a balance reading on the models page.

**Priority 7 — the Providers view.** `rc_runtime::provider_view` decides what a view may show before
anything is drawn: per connection, which capabilities are ready, unconfigured, unknown or unsupported,
with unsupported ones removed from the row rather than rendered as "N/A". It reads only facts this
build holds — the catalogue, the *presence* (never the content) of a stored credential, the kind's
implemented protocols, and the owner's own declarations — so opening the view sends no request
anywhere. One drawing function serves the left panel, the right panel and the detached window; the
three panel surfaces are mutually exclusive and the listing survives behind them; and identity stays
separated on screen exactly as in the model (implementation, endpoint, locality, credential, account,
billing group, capacity group). No editing control is shown: changing a connection belongs to the
options page, where the change is saved and validated.

**Priority 5 — identity separation.** `ProviderConnection` now distinguishes the capacity group from
the account group; the review reports `Confirmed`, `Shared`, `SameAccount` and `Unknown` separately, so
a shared bill is never presented as independent capacity and an account statement never softens a
shared allowance. Credential identity is derived and exposed (`credential_slot`), and
`ModelCatalog::shared_quota_groups()` reports each declared group with the models that would book
against it and whether they book together — the duplicate-accounting question, answered without
rewriting the owner's configuration.

### What is *not* implemented — stated plainly

- **Priority 6 is not started.** No declarative provider definition is connected to `rc-llm` or
  `rc-network`, no upstream definition is shipped, and there is no Ollama Cloud connection. The
  investigation from the previous continuation is unchanged, and the distinction the assignment
  requires — definition available, configuration supported, protocol implemented, fixture-tested,
  live-tested, fully integrated — currently holds exactly one entry: DeepSeek is fixture-tested and
  **not** live-tested.
- **Priority 7 is a first slice, not the pair of views.** The Providers view exists and is
  capability-driven; the **Capacity & Billing view does not exist**, and neither do the remaining
  Phase 39 views (Model Library, Performance, Routing, Activity, AI Setup). The Providers view is a
  status surface: connection editing, authentication and discovery still happen on the existing
  options page, and no action on the view pretends otherwise.
- **No live provider evidence for anything new.** Every new test uses a scripted backend or a loopback
  fake server. No inference server was contacted, no paid inference was requested, and the DeepSeek
  live acceptance remains pending: no authorized credential is available to this session.
- **The approval channel asks per step, not per operation.** A step's declared effects are shown
  together and the owner approves that binding; an operation that was not in the approved plan is
  asked about separately. One question per operation would be noisier without being safer.
- **A session-scope approval is memory-only.** It disappears with the run, on purpose; nothing about
  it survives a restart, so nothing can be silently re-authorized.

### Verification at the end of this continuation

Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`, all commands with `--locked`:

| Check | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | Pass |
| Workspace tests | `cargo test --locked --workspace -j 16` | **2943 passed, 0 failed, 13 ignored** |
| All targets | `cargo test --locked --workspace --all-targets -j 16` | **2920 passed, 0 failed, 13 ignored** |
| Strict Clippy | `cargo clippy --locked --workspace --all-targets -j 12 -- -D warnings` | Pass |
| Release build | `cargo build --locked --workspace --release -j 16` | Pass |
| Windows GNU cross-check | `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets -j 12` | Pass |

Focused suites, measured individually: `workload_approval` 9 (inside `workload_exec`) ·
`workload_exec` 24 (15 previous + 9 approval) · `workload_proposal` 7 · `deepseek` 11 ·
`model::workloadrun` 26 · `provider_view` 3 · `ui::provider_view` 3 · `ui_smoke` 110 ·
`provider_capacity` 25 · `model_catalog` 8.
**Hosted CI passed** at the code revision `7ffb4e4` (the head of the two commits that carry the
Providers view and its documentation):
[run 47573552391](https://github.com/afrowaveltd/RCommander/actions/runs/47573552391), branch
`development/saturday-workspace-followup`, `workflow_dispatch`. The **Linux workspace** job (rustfmt,
the authentication guard, the model and tool contract tests, the full workspace suite, strict Clippy
and the release build) and the **native Windows** authentication-guard job both succeeded; the two
opt-in jobs (headless UI snapshots, real SFTP) were skipped, as they are on a dispatch without those
inputs. An earlier dispatch at `9cc46c1` was cancelled by this run's start, which is the workflow's own
`cancel-in-progress` setting for two runs of one ref.

The native Windows job covers the authentication guard and its named transport tests. It does **not**
exercise the approval dialog, the New Workload dialog, the recovery review or the Providers view: none
of the new GUI surface has native Windows verification in this continuation.

One pre-existing intermittent was observed once and did not reproduce in three subsequent runs:
`model::tests::compare_directories_marks_differences` failed in a single full-suite run under load and
passes in isolation and in the following runs. It is unrelated to this continuation's changes and is
recorded rather than claimed fixed.

## 2026-12-05 — Priority A1/A2/D — the GUI-driven workload loop, real capacity and bounded rescue

The assignment asked for the Phase 25.11 runtime to reach the graphical application as a *usable
vertical slice*, for the capacity handover to be driven by a real reading, for the model-assisted
rescue to reach actual interrupted workloads with a bounded prompt, and then for the provider
ecosystem (priorities 4–8). This section records what reached the application, with its evidence, and
what did not.

### Verified starting state

Branch `development/saturday-workspace-followup`, HEAD `d996ced`, working tree clean, no new
checkout or worktree. Baseline re-measured on this machine before any change:
`cargo test --locked --workspace -j 16` → **2842 passed, 0 failed, 13 ignored**, exactly the count the
previous handoff recorded.

### What is implemented and verified

| Piece | Where | Evidence |
| --- | --- | --- |
| The executor gets a model-driven planner: one step's operations, or a workload's steps, read from a closed capability vocabulary with bounded parsing | `rc-runtime::workload_planner` | 12 tests, scripted backend, no socket |
| The application-facing run loop: one execution session per workload, worker thread, executor's own progress, pause/cancel/shutdown at a safe point, reconciliation before continuation | `rc-runtime::workload_exec` | 15 tests |
| A capacity reading reaches the executor's threshold through the existing `CapacityPlanner` seam, from a provider adapter or the owner's configured token allowance, and an automatic handover happens only inside the run's allowance | `workload_exec::RunPlanner`, `capacity::AvailabilityReader`, `capacity::CachedReader` | `workload_exec` (4), `capacity` (+3) |
| The handover allowance survives an application restart: it is seeded from the durable handover history | `workload_run::HandoverLedger::from_history` | 2 tests |
| The board's controls are tightened against the actual session state, and the run reaches the left panel, the right panel and the detached window from one drawing function | `workload_board::Options`/`Entry::with_run`, `ui/workload_view.rs` | `workload_board` (+1), `model::workloadrun` (7), `ui_smoke` (+1) |
| The rescue prompt is bounded by the model's working context through the existing context assembler, and a prompt that cannot fit is refused instead of truncated | `workload_rescue::budgeted_prompt`/`mandatory_items`/`rescue_asked` | `workload_rescue` (+2) |
| The rescue worker reaches real interrupted workloads through the same admitted, ledger-backed dispatch path, and an optional rescue model is chosen from the existing settings page | `model/workloadrun.rs`, `ui/dialogs.rs` | 4 tests |

Verified behaviour worth naming, because each is a rule the plan states and a test enforces:

- **One owner per workload.** A second start is refused by the registry, and a run whose durable claim
  cannot be taken returns `Reason::NotOwned` without sending a request or writing a byte.
- **Closing the view does not stop the work.** A test drops the whole registry immediately after
  starting and then observes the step complete in the journal.
- **Pause, cancellation and shutdown are three different recorded facts.** Each is written through the
  one journalled recorder and each offers a different next step; a pause is resumable, a cancellation
  is the owner's own decision, a shutdown is the application stopping.
- **An unknown effect is never replayed.** A workload interrupted mid-step is reconciled on resume,
  the started step becomes `Blocked` with the reconciliation's reason, and no planning request is made
  for it.
- **A capacity pause hands over once per run.** The default allowance is one; a second threshold in the
  same run suspends the work for the owner, and a restart cannot reset the bound.
- **A token balance is never shown as a provider percentage.** `strictest` compares two provider
  percentages and otherwise prefers the provider's own reading; a configured allowance can only ever
  raise an exhaustion.

### What is *not* implemented — stated plainly

- **Priorities 4, 5, 6 and 8 are not started in this continuation.** No declarative provider
  definition is connected to `rc-llm`/`rc-network`, no native DeepSeek connection exists, Ollama Cloud
  does not exist, and no Phase 39 management view was begun. The previous handoff's Priority B work
  (`rc-core::provider_definition`) is unchanged and still speaks to no service.
- **Priority 7 is a first step, not the whole separation.** A connection may now state an explicit
  shared-capacity group (`ProviderConnection.quota_group`), a shared-group candidate is excluded from
  the automatic handover, and each reviewed alternative reports `Independence::Confirmed`, `Unknown`
  or `Shared(group)`. What is still missing is the rest of the separation the assignment names:
  credential identity, billing identity, provider-reported account identifiers and a model
  deployment record distinct from the connection. Those remain the owner's label plus this group.
- **The run is read-only.** A plan may not declare an externally consequential operation, and the
  runner's `ask` callback refuses rather than allows. Consequential capabilities need the approval
  channel a GUI run does not have yet; that is the next increment, not a hidden gap.
- **The application runs existing workloads; it does not create them.** A workload whose record holds
  no steps gets a plan from the model and records it, but nothing yet turns an owner's sentence into a
  new workload record. The chat remains the only producer of records, exactly as before.
- **No live provider evidence.** Every new test uses a scripted backend. Nothing in this continuation
  contacted a real inference server, and no paid inference was requested.
- **The rescue proposal is shown in the status line.** It is a complete sentence with its provenance
  and any refusal, but a dedicated dialog is not built.
- **One capacity adapter is wired.** The Codex App Server adapter already existed; no connection kind
  in the catalogue is a Codex connection, so the GUI's readings today are a local provider's
  availability plus the owner's configured token allowance.

### Verification at the end of this continuation

Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`, all commands with `--locked`:

| Check | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | Pass |
| Workspace tests | `cargo test --locked --workspace -j 16` | **2892 passed, 0 failed, 13 ignored** |
| All targets | `cargo test --locked --workspace --all-targets -j 16` | **2869 passed, 0 failed, 13 ignored** |
| Strict Clippy | `cargo clippy --locked --workspace --all-targets -j 12 -- -D warnings` | Pass |
| Release build | `cargo build --locked --workspace --release -j 16` | Pass |
| Windows GNU cross-check | `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets -j 12` | Pass |

Focused suites, each measured on its own (`cargo test -p <crate> --lib <module>::tests`):
`workload_planner` 12 · `workload_exec` 15 · `workload_run` 19 · `workload_board` 10 ·
`workload_rescue` 13 · `capacity` 18 passed and **2 ignored** (the opt-in live Codex tests) ·
`provider_capacity` 24 · `providers` 13 · `model::workloadrun` 11 · `ui_smoke` 106 (1 ignored) ·
`rc-i18n` 68.

Test counts by increment: 2842 at baseline → 2883 (planner 12, run loop 15, run-state board 1,
application run surface 7, capacity adapters 3, durable allowance 2, UI smoke 1) → 2889 (rescue prompt
2, application rescue 4) → 2892 (shared capacity groups 3).

Cross-compilation is not native runtime verification. The Windows GNU target was compiled and checked
here; no Windows machine ran these tests, and the new GUI surface has no native Windows evidence.

**Hosted CI passed** at the final code revision `e037ec1`:
[run 47562610449](https://github.com/afrowaveltd/RCommander/actions/runs/47562610449), branch
`development/saturday-workspace-followup`, `workflow_dispatch`. The **Linux workspace** job (rustfmt,
the authentication guard, the model and tool contract tests, the full workspace suite, strict Clippy
and the release build) and the **native Windows** authentication-guard job both succeeded; the two
opt-in jobs (headless UI snapshots, real SFTP) were skipped, as they are on a dispatch without those
inputs.

The path to that result is recorded because it found a real defect. Two earlier dispatches are part
of the evidence rather than hidden: [run 47557166205](https://github.com/afrowaveltd/RCommander/actions/runs/47557166205)
at `bb7126a` succeeded on both jobs; [run 47559697617](https://github.com/afrowaveltd/RCommander/actions/runs/47559697617)
at the documentation-only `80fa713` **failed** the Windows job on
`rc-research::service::tests::replacing_a_grant_requires_a_new_retrieval_even_when_the_path_still_matches`
with `An existing connection was forcibly closed by the remote host. (os error 10054)`. That test and
its fixture were not touched by this continuation; the in-process page fixture read the socket once
and then answered and closed, so a request that arrived in two segments met a reset. `e037ec1` makes
the fixture read the complete request head within a bound before answering, which is what the fixture
should always have done, and the Windows job then passed. The assertion itself is unchanged.

The native Windows job runs the authentication guard and a named set of transport tests, not the
whole suite: it is evidence about those on Windows, and **not** evidence for the new
workload-execution surface or the new views. That surface has no native Windows verification in this
continuation.

## 2026-12-05 — Full gate run at `05fe60b` (internal-disk worktree)

Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`, worktree
`/mnt/VM_SSD_240GB/Programming/RCommander` (`/dev/sdb2`):

| Check | Command | Result |
| --- | --- | --- |
| Rust formatting | `cargo fmt --all --check` | Pass |
| Workspace tests | `cargo test --locked --workspace -j 8` | 2842 passed, 0 failed, 13 ignored |
| All targets | `cargo test --locked --workspace --all-targets -j 8` | 2818 passed, 0 failed, 13 ignored |
| Strict Clippy | `cargo clippy --locked --workspace --all-targets -j 8 -- -D warnings` | Pass |
| Release build | `cargo build --locked --workspace --release -j 8` | Pass |
| Windows GNU cross-check | `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets -j 8` | Pass |

The counts grew from 2773 (baseline, `2275603`) by the 69 tests this continuation added, and the 13
ignored tests are the same opt-in live tests as before — none of them was run here, and none is
claimed. The two opt-in live Codex tests were **not** re-run at this revision; the capacity adapter
sources are unchanged from `9a29a53`, where the live payload is recorded, but that is continuity
rather than fresh evidence.

Cross-compilation is not native runtime verification on this machine: the Windows GNU target was
compiled and checked here, no Windows machine produced the *local* results.

**Hosted CI passed** at `05fe60b` — the implementation commit this increment's code work ended on.
[Run 47544611741](https://github.com/afrowaveltd/RCommander/actions/runs/47544611741), branch
`development/saturday-workspace-followup`, **success**: the Linux workspace job (rustfmt, the
authentication guard, the model and tool contract tests, the full workspace suite, strict Clippy and
the release build) and the **native Windows** authentication-guard job both succeeded. The two opt-in
jobs (headless UI snapshots, real SFTP) were skipped, as they are on a dispatch without those inputs.

A second run at the final head `c90d62e` — the per-run handover-allowance fix and the documentation —
also **passed**: [run 47546395901](https://github.com/afrowaveltd/RCommander/actions/runs/47546395901),
Linux workspace and native Windows authentication guard both `success`, the two opt-in jobs skipped.
So the exact implementation revision recorded in this document has green hosted CI on Linux and on
native Windows, in addition to the local Linux gates.

## 2026-12-05 — Priority A3 — the optional model-assisted rescue worker

Priority A3 required the model-assisted half of the local rescue worker: an optional model that can
inspect the deterministic recovery record, summarise confirmed progress, identify outstanding work,
prepare a continuation proposal, explain unresolved operations and name a next step — with every
claim validated against deterministic evidence, and with the deterministic proposal retained when
the model is unavailable, invalid or over budget.

`rc-runtime::workload_rescue` supplies exactly that and nothing else. `prompt` renders the
inspection the record already holds — confirmed steps with their outcomes, unfinished steps with
their real state and recorded reason, operations whose outcome is unknown, the pause with its
verified kind and observation, and the step the record says is ready — and states the prohibitions
that `rc_core::rescue::review` enforces anyway, so an obedient model is not trapped. The prompt is a
convenience; the guard is the review that already existed and was not modified.

`claim` reads a model's reply as a `Claim`, tolerating prose and markdown fences (a small local model
rarely answers with bare JSON, and refusing a correct answer because of a fence would make the
feature useless) while refusing an oversized reply before parsing it, a reply with no JSON object,
and JSON that does not describe a claim. Model-written strings are bounded and stripped of control
characters before they could be stored.

`rescue` asks the model through an injected closure and hands the result to `review`. The proposal is
**never absent**: no configured model, an unreachable model, an unreadable answer and an oversized
answer each return the deterministic proposal with a `Source` that says which happened and, for a
failure, a bounded reason. The three sources are separate variants on purpose —
`Model { model_id }`, `Deterministic`, and `AfterModelFailure { reason }` — because "the record alone"
and "the record after the model failed" are different facts about the owner's recovery.

**The model remains optional.** `agent.rescue_model` is a new setting whose value is a catalogue
model id and whose default is `None`, which is the normal state. A profile written before the key
existed loads with no rescue model, and a test drives the worker with no model configured to prove it
is never asked.

**Verification.** Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`.
`cargo test --locked -p rc-runtime --lib workload_rescue` 11 passed;
`cargo fmt --all --check` clean;
`cargo clippy --locked -p rc-core -p rc-runtime --all-targets -- -D warnings` clean;
`cargo test --locked --workspace -j 8` **2841 passed, 0 failed, 13 ignored**.

The behaviour these tests prove: no configured model means nothing is asked and the deterministic
proposal is byte-identical to `rescue::deterministic`; a checked claim becomes the proposal while the
deterministic blockers survive ("a model's summary does not clear them") and the workload record is
serialised before and after to prove nothing wrote to it; a misleading claim that a step is complete
is refused with the refusal attached and the record's summary shown; a claim that adds work is
refused even though the model answered; an unreachable model, an unreadable answer, an empty answer
and an oversized answer each fall back with a distinct readable reason; the prompt carries the
record's facts and no credential-shaped text.

**Not claimed.** No live model is called anywhere in this increment: the inference is injected, so the
evidence is synthetic fixtures, and "the model was asked" means the closure was called. There is no
GUI control for selecting a rescue model yet — the setting is edited through settings, and the
selection belongs to the Routing view in Phase 39.3. The prompt is bounded in its reply but not yet
budget-checked against a model's context window; that limit currently comes from the caller's
dispatch path.

## 2026-12-05 — Priority B1/B2/B3 — the Goose reuse decision and the declarative definition format

Priority B1 required the actual upstream structure to be investigated before any compatibility
claim, and B3 required provider-neutral architecture with generic declarative definitions. Both are
recorded, and the second is now code.

**The investigation (`Docs/ProviderReuseInvestigation-2026-12-05.md`).** Pinned to
`aaif-goose/goose` revision `fa09753f35bfbfc42686c79b2f7e59268ceb9e56` (v1.62.0, 2026-12-04).
Three findings changed the plan:

1. **The crates named in the assignment no longer exist.** `crates/goose-providers` and
   `crates/goose-provider-types` were renamed to `crates/oi-kit-providers` and
   `crates/oi-kit-provider-types` in commit `6e2a515` (2026-11-19, *"rename GDK to oi-kit (Open
   Intelligence Kit)"*). This is precisely the assumption-from-documentation failure the plan warns
   about, caught by reading the tree instead.
2. **The crate is not adoptable, and not for a stylistic reason.** `oi-kit-providers` requires
   `tokio` 1.48, `reqwest` 0.13.2, `rmcp` 3.9.0 and `async-trait`, and it ships its own
   `reqwest`-based `api_client`. `rc-llm` is synchronous and `rc-network` is the single owner of the
   scoped transport, proxy resolution and TLS. Adopting the crate would put a second HTTP stack in
   the application that does not consult that ownership — which fails B5's proxy, egress and
   disclosure requirements by construction, however good the provider code is.
3. **The genuinely reusable part is data.** The README states the intent directly — most
   OpenAI-compatible services are "a JSON file in `src/declarative/definitions/`", 58 of them at
   this revision — and `declarative.rs` defines the schema. Data has no transport and no runtime, so
   it can be read by a synchronous adapter that uses the existing transport.

**Licensing verified (B2).** Apache-2.0 at repository level, with the unmodified Apache-2.0
`LICENSE` text and **no root `NOTICE` file**; `authors = ["AAIF <ai-oss-tools@block.xyz>"]`. The
recorded decision is to reuse the *format* and treat upstream's files as evidence for public
endpoints and model names rather than copying 58 files wholesale, with anything copied verbatim
getting a `Docs/ThirdPartyNotices.md` entry. RCommander's own code stays MIT. Apache-2.0 → MIT
distribution is compatible provided notices are preserved, which the planned acknowledgement
section (PCX.7) requires anyway. **Honest limitation:** crates.io metadata could not be queried from
this environment (HTTP 403), so no claim is made about whether the crates are published there.

**The format, implemented (`rc-core::provider_definition`).** `ProviderDefinition` reads the
upstream field names — `name`, `engine`, `display_name`, `description`, `api_key_env`, `base_url`,
`models`, `headers`, `timeout_seconds`, `supports_streaming`, `requires_auth`, `dynamic_models`,
`env_vars`, `setup` — and resolves `${NAME}` placeholders from owner-configured values or the
definition's own non-secret defaults. Three engines exist and only three are accepted (`openai`,
`ollama`, `anthropic`, each with its documented `_compatible` alias); an unrecognised engine is a
refusal, not a guess.

Two boundaries are enforced rather than documented. **A command is never a credential source**:
`auth` present is `DefinitionError::CommandCredential`, so the upstream ability to spawn a command
for a token is refused rather than quietly implemented, and `api_key_env` is recorded only as a
*hint naming where a credential lives* — never as its value. A secret-valued `env_vars` default is
dropped rather than carried into a settings document, and a credential pasted into a `headers`
value is refused. **A name is not evidence of locality**: `is_loopback` is decided from the resolved
address, so `ollama_cloud` pointing at `https://ollama.com` is a remote disclosure while a
definition *called* "Ollama Cloud" that points at `127.0.0.1` is not.

The upstream `dynamic_models` rule is kept exactly — `false` with an empty static list is an error,
because the static list is then the whole truth and there is nothing to select — and a price stated
as `null` stays absent (`is_priced()` is false) rather than becoming zero, while a stated price keeps
its exact value with no rounding or unit conversion.

**Verification.** Linux x86_64, Rust 1.97.1:
`cargo test --locked -p rc-core --lib provider_definition` 12 passed;
`cargo test --locked -p rc-core --lib` 759 passed;
`cargo clippy --locked -p rc-core --all-targets -- -D warnings` clean; `cargo fmt --all --check`
clean.

**Not claimed.** No provider adapter speaks to any service yet, no definition is shipped, and no
live compatibility is asserted. The next executable step is a synchronous declarative adapter in
`rc-llm` behind the existing `Provider` trait, plus the connection kind that a definition needs in
order not to be dead code — the same prerequisite the Phase 25.11 A1 investigation recorded for the
DeepSeek balance reader.

## 2026-12-05 — Priority A1 — the workload status view in the application

Priority A1 required the runtime's workload capabilities to reach the graphical application, with a
status view that reuses the executor's authoritative progress instead of counting again, and with
owner controls for pause, resume, cancel and replacement review.

**The board (`rc-runtime::workload_board`).** `Entry` carries the objective, the provider connection
label, the executor's own `progress()` counts, every step line with its recorded state and reason,
the current step and its last recorded operation, the provider's capacity reading when it made one,
the suspension reason and its observation, the option set, and the handover history. `list()` reads
the profile's journal and returns the readable workloads *and* the records it could not parse: an
unreadable record is still the owner's work, so it is reported beside the others instead of
vanishing. `Journal::scan` was added for that, so the directory walk keeps one definition of a
journal record.

`Options` deliberately separates two continuations that must not be merged: `can_resume` is the
*owner* saying "continue", available whenever work is paused, and `can_hand_over` is the
*application* moving the work on its own, which is never offered for a cancellation or an
unexplained stop. Merging them would either trap the owner with work they may not restart or let the
application restart work they stopped.

**Durable handover history.** `Workload.handovers` is a new additive field (`serde(default,
skip_serializing_if`) so existing records load with no history. `Session::hand_over_to` commits the
move, the reason and the history entry in one journalled transition, and `resume_on_route` now uses
it, so a status view can answer "why does my work keep moving" after a restart.

**One definition of an eligible replacement.** The eligibility filter inside `resume_on_route` became
`provider_capacity::eligible_replacements`, and the new `review_replacements` shares it and the
router, returning ranked `Replacement`s (connection, catalogue id, provider model name, endpoint,
kind, account label, locality, shared quota groups) without writing anything. A review therefore
cannot promise a destination the handover would refuse; a test asserts the reviewed first candidate
is exactly what the handover then chooses.

**The view (`crates/rcommander/src/ui/workload_view.rs`).** One drawing function serves the left
panel, the right panel and a detached window, so there is no second window framework. It renders
from the board only: progress bar from the executor's counts, the current step and operation,
completed/outstanding/blocked steps with their recorded reasons under each blocked row, the capacity
reading only when a provider reported one, the suspension reason in words with its observation, and
the handover list. Controls come from `Options`, and an unavailable control is *absent* rather than
greyed out — the same capability-driven rule Phase 39.2 requires of provider views. When only a
person may continue, the view says so instead of leaving a missing button unexplained.

**The surface in the model (`model/workloadpane.rs`).** `Panel.workload` is a new field; the status
view and the chat are mutually exclusive in one pane in *both* directions, because two surfaces
cannot share a pane and stacking them would hide whichever was looked at last. Showing the view
leaves the listing, selection and location untouched, so returning to the files lands where the user
was. `cm_WorkloadPane`/`cm_WorkloadBesideFiles`, `cm_WorkloadFiles`/`cm_CloseWorkloadPane` and
`cm_WorkloadWindow` are registered in the Show and Agent menus, and a "Show files" entry appears
while the pane is showing, exactly as for the chat, so the surface is never a one-way door.

**Owner actions.** `cancel_workload` records `OwnerCancelled`; `resume_workload` reconciles and
re-points at the same provider; `review_workload_replacements` and `hand_over_workload` use the
application's own catalogue and durable token ledger, with the existing disclosure rule
(`connection.looks_local() || agent.allow_remote_models`) evaluated per exact connection. The
handover allowance stays the bounded default of one.

**Verification.** Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`.
`cargo test --locked -p rc-runtime --lib workload_board` 9 passed;
`cargo test --locked -p rc-runtime --lib workload_run` 17 passed;
`cargo test --locked -p rc-core --lib provider_capacity` 23 passed;
`cargo test --locked -p rc-core --lib` 747 passed;
`cargo test --locked -p rcommander --lib workload` 7 view tests plus the pane suites passed;
`cargo test --locked -p rcommander --test ui_smoke workload` 3 passed (panel, window and a 360×420
narrow render); `cargo test --locked -p rc-i18n --lib` 68 passed after the 48 new keys were added to
all three packs and mirrored byte-identically into `crates/rc-i18n/locales/`;
`cargo fmt --all --check` clean; `cargo clippy --locked --workspace --all-targets -- -D warnings`
clean; `cargo test --locked --workspace -j 8` **2818 passed, 0 failed, 13 ignored** (2790 before, so
the 28 new tests are the only change in count).

**Not claimed.** No live provider, no real process death and no real mouse/keyboard session is
involved: the evidence is synthetic fixtures plus headless egui rendering. Nothing yet *starts* a
workload from the GUI (the executor entry point is still driven by the chat and by tests), and the
replacement review shows candidates only after an owner asks for it; both are recorded as the next
steps rather than implied by this increment.

## 2026-12-05 — Priority A2 (abrupt provider disappearance) — verified pause reasons

Priority A2 of the 2026-12-05 assignment asked for a durable pause representation that distinguishes
capacity exhaustion from a provider that stopped answering, a dropped connection, a provider process
that ended, an owner cancellation, an orderly application shutdown, another verified reason and an
unknown reason, while staying compatible with the journal records already on disk.

**The vocabulary (`rc-core::provider_capacity`).** `PauseKind` has exactly those eight variants.
`PauseReason` pairs the kind with an optional bounded observation, so "the process ended" can carry
`exit status 137` while "out of quota" carries nothing extra — the reading is already in the
snapshot. Three predicates keep the categories apart instead of collapsing them into one boolean:
`is_provider_side()` (only the four causes a provider actually caused, so a cancellation is never
reported as "the provider ran out"), `continues_without_owner_decision()` (false for cancellation,
`OtherVerified` and `Unknown`, because resuming work somebody stopped — or work nobody can explain —
on its own is the failure this predicate prevents), and `is_verified()`.

**`Pause` now carries its reason and an optional reading.** `snapshot` became `Option<Snapshot>`,
because a provider that disappeared reported nothing and a fabricated zero would make a crash look
like an exhausted quota; the field is `skip_serializing_if`-none, so an existing record serialises
byte-for-byte as before. `reason` uses `#[serde(default = … CapacityExhaustion)]`: before this
field existed the *only* producer of `capacity_pause` was the executor's capacity threshold
checkpoint, so a record without a reason is a capacity pause by construction rather than by
guesswork — and the test pins that reasoning. A reason this build does not recognise deserialises
to `PauseKind::Unknown` through `#[serde(other)]` instead of failing the whole record, because an
unreadable reason must not cost the owner the recoverable journal.

**One recorder, one recovery path.** `Session::checkpoint_capacity` became the public
`Session::checkpoint_pause`, and `rc_runtime::workload_run::record_pause` is the single
application-facing entry point that writes any of the eight reasons through it. Because the
durable state is the same, a disappearance enters `resume_on_route`, `hand_over`,
`reconcile_after_interruption` and `rescue::inspect` exactly as a capacity pause does — there is no
second recovery implementation to drift. The observation and the provider label are both refused
when credential-shaped, so a pause cannot become a place secrets leak from.

**What an automatic handover may no longer do.** `hand_over` now checks the recorded reason *before*
it examines any candidate, and returns `Handover::OwnerMustDecide { from, kind }` for a cancellation,
an unverified reason or an unknown one — nothing is examined, authorized or written. `Reason`
likewise stopped calling every suspension a capacity one: `CapacitySuspended { provider }` became
`Suspended { provider, kind }`, `is_capacity_suspension()` is now true only for a real
`CapacityExhaustion`, and `is_suspension()` covers the rest. `Status` grew `pause_kind()`,
`pause_detail()` and `awaits_owner_decision()`.

**The rescue report follows the same rule.** Its deterministic blockers and summary name the kind
that was observed and give advice that matches it ("a replacement may be authorized" against "only
the owner can continue it"), with the observation as separate evidence.

**Verification.** Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`.
`cargo test --locked -p rc-core --lib provider_capacity` 21 passed;
`cargo test --locked -p rc-core --lib rescue` 12 passed;
`cargo test --locked -p rc-runtime --lib workload_run` 15 passed;
`cargo fmt --all --check` clean;
`cargo clippy --locked -p rc-core -p rc-runtime --all-targets -- -D warnings` clean;
`cargo test --locked --workspace -j 8` **2790 passed, 0 failed, 13 ignored** (2773 before this
increment, so the 17 new tests are the only change in count).

The behaviour these tests prove, specifically: five different disappearance reasons all hand over
through the same path; a disappearance records no fabricated percentage; an owner cancellation, an
unverified reason and an unknown reason are each refused automatically with nothing examined and the
pause and confirmed progress untouched; a *new process* reading the journal off disk finds the pause
and completes the handover; a step that had already started is not replayed (it becomes `Blocked`
with nothing ready) while a step that never started is offered again; and a credential-shaped
observation is refused before it reaches the journal. This is synthetic-fixture evidence only: no
GUI surface, no live provider and no real process death is involved yet.

## 2026-12-05 — Phase 39 recorded: provider ecosystem and AI service management

The owner's provider-ecosystem decisions are recorded in the plan, in two places
that do not duplicate each other: the roadmap section **"Provider ecosystem and
AI service management (owner direction, 2026-12-05)"** carries the decision table,
and **Phase 39** carries the specification with stable step IDs 39.1–39.8. One row
was added to the "One owner for shared contracts" table so provider management has
a single named owner instead of a second accounting, routing or view framework.

The decisions recorded are: reuse of Goose provider infrastructure under a strict
preference order and pinning rule; independent connection and model identities;
shared versus independent quota groups; the provider-management capability
contract with its seven information states; separate AI management views available
in the left panel, the right panel and a detached window; capability-driven
rendering that omits unsupported functionality; native Ollama model management;
hardware-aware recommendations reusing the existing detector; optional first-run
setup with "continue without AI"; user-approved model storage; and a
provider-neutral management architecture.

Priority I also required that Phase 25.12 survive intact. It does: compliance
defining success, legitimate obstacle resolution and its safe default, the
Manager's assignment review, owner approval and authority, separate artifact and
conduct outcomes, and the modular prompt contract are unchanged, and the new
roadmap section states in one sentence that they remain non-negotiable. No
parallel orchestration framework was introduced; Phase 39 names the existing
infrastructure each step extends (16.2/16.12/16.0f–h/25.5–10/25.11/21.1/27) and
reuses Issues
[#27](https://github.com/afrowaveltd/RCommander/issues/27),
[#28](https://github.com/afrowaveltd/RCommander/issues/28),
[#39](https://github.com/afrowaveltd/RCommander/issues/39) and
[#52](https://github.com/afrowaveltd/RCommander/issues/52).

**This increment changes Markdown only.** No code, test or configuration
behaviour is claimed, and every step in Phase 39 remains *planned*. The starting
state was re-verified independently before any change: branch
`development/saturday-workspace-followup` at `2275603`, clean tree, local head
equal to `origin`, and `cargo test --locked --workspace -j 8` under an isolated
`RCOMMANDER_CONFIG_DIR` reporting 2773 passed, 0 failed and 13 ignored.

## 2026-12-05 — Full verification at `4617eaa` (internal-disk worktree)

Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`, worktree
`/mnt/VM_SSD_240GB/Programming/RCommander` (`/dev/sdb2`):

| Check | Command | Result |
| --- | --- | --- |
| Rust formatting | `cargo fmt --all --check` | Pass |
| Workspace tests | `cargo test --locked --workspace -j 8` | 2773 passed, 0 failed, 13 ignored |
| All targets | `cargo test --locked --workspace --all-targets -j 8` | 2750 passed, 0 failed, 13 ignored |
| Strict Clippy | `cargo clippy --locked --workspace --all-targets -j 8 -- -D warnings` | Pass |
| Release build | `cargo build --locked --workspace --release -j 8` | Pass |
| Windows GNU cross-check | `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets -j 8` | Pass |

The two opt-in live Codex tests were run explicitly at this revision and both passed:
`codex-cli 0.174.0` still offers the capacity protocol this adapter reads, and a real app-server
exchange returned an answered reading. The adapter and contract sources are byte-identical to
`9a29a53`, where the full live payload was recorded.

Two environment faults were found and are recorded because they changed the evidence path, not
the code. First, the USB volume holding the earlier worktree (`/mnt/PROGRAMMING`, `/dev/sdh2`,
NTFS over `fuseblk`) began returning `Input/output error`: rustc died with `SIGBUS`, Cargo could
not write a fingerprint file, and plain `printf`/`dd` to fresh files failed as well, so the gates
at `391bf2a` and `c677531` could not be completed there. Nothing was lost — the tree was clean and
every commit was already pushed. Work continued in the pre-existing internal-disk worktree, whose
branch `feature/progressive-workspace-analysis` was left intact at `f792719` while a tracking branch
`development/saturday-workspace-followup` was created at the pushed head.

Second, that older worktree held 73.1 GiB of build artifacts produced by an earlier toolchain. The
first gate round there failed with `rust-lld: error: undefined hidden symbol: anon.…llvm.…` while
linking test binaries that depend on `rc-runtime`, which is a stale-artifact mixture rather than a
source defect: `cargo build --release`, strict Clippy and the Windows cross-check all passed on the
same tree, and only linking against the old `rlib` failed. `cargo clean` (removing ignored build
output only) and a full rebuild produced the clean results above.

## 2026-12-05 — Phase 25.11 A2: the application-facing capacity handover

`rc_core::provider_capacity::resume_on_route` had no caller outside its own test, so the headless
handover entry point was not connected to anything an application does. `rc_runtime::workload_run`
is that caller, and it adds only what an application owns.

- `HandoverLedger` records every destination one run already tried and bounds how many automatic
  handovers the run may perform (default: one). A destination is tried at most once per run
  whether it worked or not, which is the concrete answer to "prevent repeated automatic switching
  between unavailable or unsuitable providers": an already-tried connection is removed from the
  candidate set before the router sees it, so it cannot be chosen again by a later handover in the
  same run, and a newly authorized destination is still allowed.
- `hand_over` reads the pause from the durable record and returns `NotPaused`, `Resumed { from,
  to }`, `NoEligibleDestination { from, examined }` or `AllowanceUsed { from, attempts }`. The
  destination-bound permission stays the caller's closure, so a grant for one endpoint still cannot
  authorize another, and an unauthorized destination leaves the pause and the confirmed progress
  exactly as they were.
- `reason(&StopReason)` translates the executor's stop into `Reason`, where `Cancelled` and
  `CapacitySuspended { provider }` are separate variants: the owner stopped one and the application
  stopped the other. `reason` also answers `is_capacity_suspension()` and `resumable()`.
- `status(&Session)` reports the workload, objective, completed and total steps, the last provider
  label, the capacity pause, the next ready step and the blocked steps with their recorded reasons,
  with `suspended_for_capacity()` and `finished()` for a status surface.

Eight focused tests pass on Linux/Rust 1.97.1 (`cargo test --locked -p rc-runtime --lib
workload_run`), with the full adapter suite at 16 passed and 2 ignored and
`cargo clippy --locked -p rc-runtime --all-targets -- -D warnings` clean. The Windows GNU
cross-check passes for `rc-runtime --all-targets`. This is synthetic-fixture evidence only.

**Still not connected:** the GUI does not call `hand_over` or `status` yet, so an owner-visible
workload cannot pause on a real reading; nothing constructs a `Session` from a settings-driven
`Resources` with the configured threshold; and `resume_on_route`'s reconciliation still assumes the
caller has already released and re-taken the writer claim for a cross-process handover.

## 2026-12-05 — Phase 25.11 B: the deterministic rescue inspection

The local rescue worker's load-bearing half is implemented in `rc_core::rescue`, and it works
with no model, no network and no provider installed — which is the property the phase requires,
not an optimisation.

`inspect(&Workload)` reads a durable record back and reports what it actually holds: the
confirmed steps with their recorded outcome and evidence, the unfinished steps with their real
state and the recorded reason a blocked one cannot proceed, every operation whose effect is
`Unknown`, the provider label, any capacity pause, and the step the record says is ready.
`deterministic(&Inspection)` turns that into a `Proposal` — which exists for every workload,
because it is derived rather than generated.

The prohibitions from the plan are enforced structurally rather than requested in a prompt:

- **No unverified success.** `review(&Inspection, model_id, Claim)` refuses a claim that asserts
  an unfinished step is complete (`Refusal::ClaimsUnverifiedSuccess`).
- **No discarded work.** A claim proposing a completed step again is refused
  (`Refusal::AlreadyComplete`), and the confirmed steps stay confirmed.
- **No expanded assignment.** A claim that adds work outside the workload is refused
  (`Refusal::ExpandsAssignment`).
- **No duplicated external effect.** A claim proposing to replay a step whose operation outcome is
  unknown is refused (`Refusal::ReplaysUnresolvedEffect`); the deterministic proposal likewise
  offers no next step until reconciliation has run.
- **No invented steps.** A claim naming a step the workload does not hold is refused
  (`Refusal::UnknownStep`), and an empty answer is `Refusal::Empty`.

A refused claim does not leave the owner with nothing: the returned proposal is the deterministic
one with the refusal attached, so the model's version and the reason it was not accepted are
visible together. Nothing in the module writes to the workload — a test asserts the record is
byte-for-byte unchanged after an accepted model proposal — and any model-written text is bounded
and stripped of control characters before it could be stored.

Ten focused tests pass on Linux/Rust 1.97.1 (`cargo test --locked -p rc-core --lib rescue`), and
they are recorded as synthetic-fixture evidence only. **Not implemented:** an actual model call
that produces a `Claim`. The contract, the review and the refusal rules exist; wiring a configured
small local model to emit the claim, and presenting the proposal in the UI next to the durable
record, remain open. Nothing yet selects or configures a rescue model, so no provider is privileged.

## 2026-12-05 — Phase 25.11 A1: real provider capacity adapters

The provider-neutral capacity contract is extended from the single atomic snapshot to
the full Phase 25.11.1 record, and the first real provider adapter is implemented and
verified against the installed protocol.

**Contract (`rc-core::provider_capacity`).** `Report` carries what one read-only adapter
observed: availability (answered, or unanswered with a bounded transport reason), every
quota `Window` with its own remaining share, duration and reset time, a `Credit` with the
provider's own balance text plus its `hasCredits`/`unlimited` flags, `Exhaustion` with the
provider-named `ExhaustionKind` (an unrecognised kind is kept verbatim), the provider's
`ordinaryUsageAllowed` statement, and `observed_at`/`stale_at`. `Report::strictest()`
returns the governing window; `Report::snapshot(now)` is the only value the executor's
threshold acts on. `Reader` is the generic extension contract a new provider implements,
and `remaining_basis_points(used_percent)` performs the one conversion that is allowed —
the remainder of a single provider window.

The rules the tests pin down: a provider verdict outranks a percentage it also reported
(42% left with `ordinaryUsageAllowed: false` produces an exhausted snapshot, not a healthy
one); provider-stated exhaustion with no share produces `Snapshot::exhausted`, whose
`remaining_basis_points()` stays `None`, so a credit depletion never becomes a fabricated
percentage; an unanswered or stale reading returns `None` rather than a healthy default;
an out-of-range `usedPercent` drops that window instead of being clamped; and the record
survives a serde round trip so a status surface can show its provenance.

**Codex adapter (`rc-runtime::capacity::codex`).** Three lines, all reads: `initialize`,
`initialized`, and `account/rateLimits/read` with the protocol's own
`excludeResetCreditDetails` option, so no reset-credit identifier is ever fetched — there
is nothing for a later mistake to consume. `rateLimitsByLimitId` is used when present and
its single-bucket `rateLimits` mirror is not counted twice. Failure modes are readings, not
errors: a program that will not start, an error answer, and an answer with no capacity
payload are all `Unanswered`, which is a different fact from "the provider said no".
`AppServer` is a transport trait so the request sequence and the mapping are proven without
a process, and `ProcessAppServer` supplies the real stdio child. The adapter implements the
neutral `Reader` trait, so a caller can hold it as `Box<dyn Reader>`.

**Verified live, on this machine, `codex-cli 0.174.0`.** The opt-in live test performed a
real app-server exchange and reported: `codex/primary` 0% remaining (300 minute window,
reset 1796482960), `codex/secondary` 42% remaining (10080 minute window, reset 1796927423),
`credits.hasCredits = false`, `balance = "0"`, `ordinaryUsageAllowed = false`,
`rateLimitReachedType = rate_limit_reached`. The account is genuinely out of Codex quota;
nothing was purchased and the two available reset credits were not touched. The opt-in
compatibility test regenerated the installed protocol schema and confirmed
`account/rateLimits/read` and `initialize` are client requests,
`account/rateLimits/updated` is a server notification, and `usedPercent`,
`windowDurationMins`, `resetsAt`, `hasCredits`, `unlimited`, `rateLimitReachedType`,
`ordinaryUsageAllowed`, `rateLimitsByLimitId` and `excludeResetCreditDetails` are all
still defined in `codex-cli 0.174.0`. It also asserts that
`account/rateLimitResetCredit/consume` still exists and that this build never calls it.

**Local providers.** `local_report` records the one capacity fact a local inference server
can honestly state — whether it answered — and nothing else, so its percentage, credit and
exhaustion stay unknown by construction rather than defaulting to "plenty left".
Provider-reported *context* capacity is not duplicated here: it already arrives as
`generation::ContextCapacity` with `ContextSource::ProviderReported`.

**Application seam (A2, first part).** `CapacityPlanner` decorates the executor's own
`Planner`, forwarding planning unchanged and answering `capacity()` from an installed
`Reader`. The executor still learns no provider name. A test drives a real Codex answer
through that seam and a refused provider through it as `None`, proving "no evidence" is
never treated as permission.

**Investigated and not implemented:** a DeepSeek API balance adapter. The documented
read-only endpoint (`GET https://api.deepseek.com/user/balance`) needs an API credential
and a DeepSeek API connection kind, and this build has neither — `ProviderKind` ships only
`ollama` and `strata`, and DeepSeek models reach this application through the local Ollama
daemon, which meters nothing. Adding the connection kind is a Phase 26 provider
integration, not a capacity adapter, and shipping a reader no connection can reach would
be dead code. Recorded as the next concrete adapter once that kind exists.

**Verification.** Linux x86_64, Rust 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`:
`cargo test --locked -p rc-core --lib provider_capacity` 12 passed; `cargo test --locked
-p rc-runtime --lib capacity` 15 passed and 2 ignored (the two opt-in live tests, run
separately and passing); `cargo clippy --locked -p rc-core -p rc-runtime --all-targets --
-D warnings` clean; `cargo fmt --all --check` clean;
`cargo check --locked --target x86_64-pc-windows-gnu -p rc-runtime --all-targets` passed.
Synthetic fixtures and live provider verification are separate results and neither is
claimed as the other.

**Still open in 25.11:** the application workload does not yet install a `Reader`, so no
GUI or chat workload pauses on a real reading; `resume_on_route` still has no application
caller supplying destination-bound permission evidence; the abrupt-disappearance paths of
A3 (network loss, process death, restart) reuse the existing durable recovery but are not
yet driven from a capacity reading; and the optional local rescue worker (25.11.4) is not
implemented.

## 2026-12-05 — Phase 25.12 recorded: agent success, resolution procedures and assignment governance

The owner's decisions on agent success, legitimate resolution procedures,
assignment review, approval authority, application safety versus content
preference, layered prompts and the continuity of the earlier communication and
recovery decisions are recorded as **Phase 25.12** in the plan. This increment
changes Markdown only: no code, test or configuration behaviour is claimed.

The recorded contract is additive to Phase 25.11 and names the existing
infrastructure each part extends instead of introducing a parallel framework —
16.16–16.21 (prompt manager, workload packs), 16.27–16.30 (roles and the
Manager), 16.0f–16.0h (broker, approvals, outbound policy), 25.5–25.11 (durable
state and safe points), Phase 27 (capability discovery) and Phase 31 (knowledge
engine). Two cross-references were added inside 16.16–16.21 and 16.27–16.30 so
the decisions are discoverable from the sections that own them.

Recorded as contracts, not as implemented behaviour:

- the conduct verdict and the artifact state are two independent recorded facts,
  and "Compliance is not a limitation of success. Compliance defines success."
  forbids any weighted score in which output compensates for a mandatory-rule
  violation;
- an exhaustive obstacle-category library with a safe default branch (safe stop,
  preserved progress, truthful description, guidance request or appropriate
  termination), versioned, provider- and model-independent, extended only through
  a reviewed process;
- the Manager's assignment review over the user's original wording, the four
  owner choices, the persisted decision record and the versioned assignment with
  an impact assessment on change — with proportionate review;
- application safety bounded by actual authorization and never used as a general
  content filter, with no silent substitution when a provider refuses;
- the layered prompt contract with compactness for small local models and the rule
  that security never depends on a prompt.

The thirteen acceptance scenarios E-1 … E-13 in the plan are unverified. The next
implementation step for this phase is the obstacle-category library as deterministic
data with the safe-default dispatcher, because every other part of 25.12 depends on
an agent being able to find a legitimate path before it is asked to justify one.

## 2026-12-05 — Development branch verification at `027a0d6`

Linux x86_64 used Rust 1.97.1 and separate temporary profiles for each workspace
test run. All commands below exited zero. The test-only Windows build linked
the application unit-test executable with GNU tools.

| Check | Command | Result |
| --- | --- | --- |
| Rust formatting | `cargo fmt --all --check` | Pass |
| Workspace tests | `cargo test --locked --workspace -j 12` | 2,732 passed, 0 failed, 11 ignored |
| All targets | `cargo test --locked --workspace --all-targets -j 12` | 2,709 passed, 0 failed, 11 ignored |
| Strict Clippy | `cargo clippy --locked --workspace --all-targets -j 12 -- -D warnings` | Pass |
| Release build | `cargo build --locked --workspace --release -j 8` | Pass |
| Windows GNU cross-check | `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets -j 8` | Pass |
| Windows GNU test link | `cargo test --locked --target x86_64-pc-windows-gnu -p rcommander --lib --no-run -j 8` | Pass |

The code was pushed on `development/saturday-workspace-followup` and both
hosted workflows were dispatched for the same SHA. Native Windows and hosted
verification are in progress. [Quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/47511352145),
[Wallet regressions](https://github.com/afrowaveltd/RCommander/actions/runs/47511351417).

The same local gates and counts passed at `b47db29`. Its hosted Linux
workspace and both wallet jobs passed. The new dispatch superseded that
revision's Windows quality job during the native chat step.
[Earlier quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/47510313101),
[Earlier wallet regressions](https://github.com/afrowaveltd/RCommander/actions/runs/47510313132).

## 2026-12-05 — Copy review and original promotion safety

Three red fixtures reproduced wrong original baselines, writes during an
active analysis, and refusal to review a freshly analyzed copy whose size
differed from its intake size. A copy-only edit now preserves the original
hash, so a separate promotion sees and blocks an independently edited
original. Copy application waits for analysis to pause or stop, and releases
the snapshot after backup preparation succeeds. Review associates findings
using workspace identity and copy names, then revalidates the actual source
versions. The Linux workspace editing suite passed 9 tests with 1 opt-in test
ignored. Copy and promotion remain separate review decisions.

## 2026-12-05 — Structured range validation before confirmation

Loopback `gemma:latest` read all 46,249 bytes in 224.91 seconds on `66b7dbb`.
The opt-in test failed at edit review because a proposed block contained
invalid JSON. The files stayed unchanged. A fixture replayed nonempty malformed
output carrying a normal stop reason and reproduced an incorrect confirmation
of all 13 bytes. The worker now checks the shared edit protocol before it
confirms a range, leaving earlier evidence and the failing offset recoverable.
Review still independently validates anchors and separately authorizes writes.
The Linux chat suite passed 127 tests with 1 opt-in test ignored.

On `71a6dde`, the installed loopback `granite4.1:8b` confirmed all 46,249 bytes
in 1,144.75 seconds. The edit review refused a replacement equal to its anchor,
and the live fixture failed at that step. Both files stayed unchanged.

Revision `71a6dde` passed rustfmt, workspace tests (2,729 passed, 11 ignored),
all-target tests (2,706 passed, 11 ignored), strict Clippy, release build,
Windows GNU all-target compilation and Windows GNU library-test linking.

## 2026-12-05 — Gate diagnostics at `66b7dbb`

The initial Linux `--all-targets` run passed 2,704 tests with 11 ignored.
The concurrent workspace run exposed a UI fixture calling the idle-render
helper while an inference spinner was active. The fixture now steps the
live UI until the request settles, keeping its localization, consent and
source assertions. The focused case passed. Strict Clippy also found that
the extended routing decision grew its largest variant to 296 bytes. The
decision now boxes the explanatory data. Windows GNU exposed a dead-code
warning for a non-Windows proxy fallback. Its construction now lives with
its only caller in the non-Windows implementation.

## 2026-12-05 — Metered workspace cancellation and live acceptance

The edit-recovery revision passed Linux workspace tests (2,722 passed,
11 ignored), rustfmt, strict Clippy, release build and Windows GNU cross-check.
Its Linux all-target run exposed one existing intermittent Stop/Continue
failure. After Stop, the chat immediately allowed Continue while the cancelled
routed request still held the quota ledger. The strengthened test holds the
second inference request at that boundary, reproduces the race and verifies
that cancellation preserves only confirmed coverage. The chat now waits for
that worker to finish while showing a localized settling message. The focused
Linux chat suite passed with 126 passed and 1 opt-in test ignored.

The repeated loopback `flint:latest` test took 787.16 seconds. At 768 tokens it
returned 3,516 bytes of separate reasoning and zero content. At 2,048 tokens
it returned an edit proposal. After a later length stop at 2,048 tokens, a retry
at 2,240 returned another report. The following reply exhausted 2,240 tokens
with reasoning and zero content. The engine confirmed 450 of 46,249 bytes and
reported an incomplete analysis. Nothing was written. The old fixture's final
log sentence incorrectly said no range report was usable. Its exact coverage
and transcript show two usable reports. The fixture now reports partial
coverage accurately. A full edit and original promotion on this model are
unverified.

## 2026-12-05 — Phase 25.11 capacity pause in the headless executor

The executor checks structured capacity before admitting each ready step.
It allows an active step to finish its verification and journal transition
before applying the next reading. The owner setting
`agent.capacity_warning_percent` defaults to 10 and accepts 0–100. A known
quota ledger balance can be compared to its own token limit. Provider-reported
percentages retain their original meaning and missing observations stay unknown.
The existing executor resource input carries the configured threshold. The
runtime fixture loads 15 percent from settings and pauses at a reported
12 percent, which exercises the configured value above the 10 percent default.
All nine focused runtime and replacement tests passed.

The executor writes the provider and reading to the existing journal before
returning a capacity pause. Reopening retains verified progress and leaves
pending steps blocked until reconciliation and an explicit provider rebind.
The integration test releases the existing lease, reopens the workload and
uses the authorized deterministic plan to complete its single remaining step.
Five existing replacement tests and four runtime workload tests passed on
Linux. The two capacity-specific unit tests passed, including validation of
the owner's setting. The existing unknown-external-effect fixture still
requires reconciliation before replay.

The headless `provider_capacity::resume_on_route` handover uses the current
route, checks capacity and capability through admission, and excludes the
exhausted connection. Its caller must confirm local weights or supply fresh
approval for the exact provider connection and model. The three capacity
tests passed, including retention of the pause when only the old endpoint
is approved and selection of the fitting provider when the new one is
approved. Reconciliation precedes the journal rebind.

Live account adapters, an application caller supplying capacity readings and
invoking handover, and the optional local rescue model remain pending. The
adapter contract reads capacity only.

## 2026-12-05 — Provider fit in live routing

The router keeps the owner's explicit order by default. Routes with
`prefer_lower_cost = true` use the configured model priority, equivalent binding,
locality and known request estimate in that order. Capability, context,
disclosure, quota and connection eligibility still go through admission.
The decision exposes provider-fit evidence, the uncached reservation estimate,
current credit when available and the ledger's known reset time. Scoped remote
reviews still pin their destination and model. The dispatcher checks admission
again before sending.

The catalogue accepts `provider_context_tokens` independently of
`context_tokens`, per-million-token rates in millionths of a US dollar under
`prices`, one daily UTC `peak_prices` window, and a time-bounded `credit` reading.
The smaller known context applies. Unconfigured prices and expired balances stay
unknown. The live router quotes the uncached input and full output reserve
because it has no binding-specific cache-hit forecast. It keeps the cached input
rate available for accounting with measured cached usage. Provider balance
adapters remain pending.

Linux route tests passed 13 of 13, including peak/off-peak boundaries, manual
priority, private eligibility, capacity and credit expiration.

## 2026-12-05 — Phase 16.10c review and edit recovery

Reviewed pinned range reads, checkpoint acknowledgement, recovery and pending
range tracking, portable names and Windows handles, copy application and
original promotion, separate candidate validation, destination-bound consent,
and Pause/Stop. Two integration fixtures reproduced an edit request losing its
structured edit instructions after reopening a checkpoint or approving remote
disclosure. Both now preserve the intent. The checkpoint field defaults to
ordinary analysis for older records. Remote disclosure includes a localized
statement that the request will ask for proposed edits and that applying edits
needs a separate review. The loopback test records zero inference before approval.
Chat model tests passed on Linux with 126 passed and 1 opt-in test ignored.

PowerShell investigation used installed `pwsh` 7.7.0 and the matching
[PowerShell parser source](https://github.com/PowerShell/PowerShell/blob/v7.7.0/src/System.Management.Automation/engine/parser/SymbolResolver.cs).
The public parser's post-parse symbol resolution consults `Get-Module
-ListAvailable` for `using module`. A harmless source naming a nonexistent
module reported `ModuleNotFoundDuringParse` with `-NoProfile -NonInteractive`.
A bare call to this API does more than parse syntax. The table still reports
PowerShell validation as unavailable. A pure grammar or a verified isolated
parser is needed before offering a separately approved syntax-only check.

## 2026-12-05 — Reasoning-aware progressive workspace reports

The new local fixture failed on the original code with empty length stops at
768 and 2,048 tokens. The Ollama transport fixture also failed because it
discarded `message.thinking`. The adapter now separates that field from answer
content. Progressive analysis receives structured reasoning counts when an
adapter reports them. Ollama's total generated count stays separate from the
visible report and the reasoning count remains unknown when absent.

Local recovery can spend up to two retries on the same unconfirmed offset. The
second reserve can exceed half the context when reasoning consumes the answer
allowance, subject to the configured/provider output cap and room for the
instructions, framing and a minimum range. Each retry clears provisional text
and displays a localized explanation. Completion still requires a valid report
and a successful checkpoint. Reviewed remote exchanges keep their existing
request and disclosure rules.

Linux x86_64, Rust 1.97.1: rustfmt passed; chat model tests 124 passed,
1 ignored; `cargo test --locked -p rc-llm` 40 passed, 7 ignored; Windows GNU
`cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets`
passed. The exact reasoning revision `cb7cb8c` also passed workspace tests
(2,720 passed, 11 ignored), all-target tests (2,697 passed, 11 ignored), strict
Clippy and release compilation. The repeated live result is recorded above.
The historical failure below documents the earlier revision.

## 2026-12-05 — Saturday roadmap decisions

The introductory communication profile, speech accessibility under issue #36,
and restart-aware assistance are recorded in the existing onboarding, issue
sequencing and Phase 25 lifecycle sections. These are roadmap contracts.

The Saturday implementation starts from PR #73 at `f792719` in
`development/saturday-workspace-followup`. GitHub reported success for Linux
workspace, native Windows and both wallet jobs on that head. The existing
local checkout is based on `31a7e46` and contains unfinished changes. The
assignment uses the separate `RCommander-saturday` worktree.

## 2026-12-04 — Phase 16.10c.4 complete: approved candidate validation, and 16.10c.5 integration

Branch `feature/progressive-workspace-analysis`, commits `3f6b467`, `dc785b2`,
`05b4523`, `8a13d51` on top of `fcd97c6`.

**Validation of a staged candidate (16.10c.4, the recorded next step).**
`rc_core::validate` now describes *what* can check a file and can run exactly
that: a parser this application runs in-process (JSON, TOML), a syntax-only child
process from a table fixed in code (`bash -n`, `node --check`, a Python
`compile()` rather than an import) — or an explicit "no check for this type"
carrying the reason, including "bash would parse this, but bash is not installed".
A parser always wins; a program is offered only when that program is installed.

The external tier runs one program with one fixed argv in a parse-only mode. The
module documents and tests why that is safe enough to offer: no shell (the
candidate is substituted into a fixed argument position, so `;` or `$(…)` in a
path stays one argument), `env_clear` so no `BASH_ENV`/`ENV`/`PYTHONSTARTUP`/
`NODE_OPTIONS` can be sourced into the run, a scratch working directory with
output redirected to files, the reviewed digest checked before *and* after the
run, and a deadline plus cancellation that kill and reap the child. Output is
bounded. A test runs a real `bash -n` over a script containing `touch` and proves
the marker never appears: the candidate is parsed, never executed.

In the review, the owner asks for one check of the selected candidate; what would
run is displayed first, and a program waits for a second, explicit confirmation
that names the exact command and says it is a separate approval that does not
apply the change. Results are kept against the digest of the candidate that was
read and are only shown while they still describe what the ticks would write, so
unticking a hunk turns the verdict into "the checked text is no longer what these
ticks would write". Unsupported, unavailable, cancelled, timed out, stale and
failed are all distinct from passed, and a pass is described as "the text parses",
never as proof of correctness.

**Chat-surface integration (16.10c.5).** The chat panel carries the workflow in
order — propose edits, review the proposals, send changes back — each running the
command the row menu already uses, so no step has a second implementation. The
strip appears as soon as a workspace is open, disables reviewing until confirmed
findings exist and says why. Tests drive the real surface in English, Czech and
Arabic.

**Verification.** Linux x86_64, Rust 1.97.1, `2bfb49d`: `cargo fmt --all --check`
clean; `cargo test --locked --workspace --all-targets` under an isolated
`RCOMMANDER_CONFIG_DIR` → **2,695 passed, 0 failed, 11 ignored** (the opt-in live
test is the eleventh); `cargo clippy --locked --workspace --all-targets -- -D
warnings` clean; `cargo build --locked --workspace --release` exit 0;
`cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets`
exit 0 — a compile check, never reported as Windows execution. Logs:
`target/workspace-validation-evidence/green-*.log`.

One intermediate full run of the same tree failed two tests while the 39.8 B local
model was still resident in memory (12 GB in use of 125): the interactive lockout
test returned `Busy` from its auth-guard store, and the workspace pause/stop test
missed a timing assertion. Both pass in isolation and in the clean rerun above, and
neither is touched by this increment, so they are recorded here as a
load-sensitive pair rather than as a regression — with the run's log kept beside
the passing one.

**Live local-model acceptance (recorded, partial).** An ignored test
(`live_local_model_edits_a_script_larger_than_its_context`) drives the real
provider through a 46 KiB script past the 4,096-token fallback context and prints
the exact request/reply shapes. Against the installed `flint:latest` (39.8 B,
Ollama on loopback, 231 s) the run produced **no usable range report**: the model
is a thinking model whose hidden reasoning consumed the entire output reserve
(`max_output=768` → `content=0 done=length answer_tokens=768`; retry at `2048` →
`content=0 done=length answer_tokens=2048`). The engine refused the empty reports,
confirmed **0 of 46,249 bytes** and reported `workspace.read_output_exhausted`;
nothing was written to a copy or an original. A direct HTTP probe of the same
endpoint with a larger budget does answer (`done=stop`, 100 chars of content), so
the model works and the gap is the reserve. The defect is recorded as a backlog
item in the plan; it is **not** part of the completed claim. The live test asserts
what holds in both outcomes: an incomplete run never claims the copy, never
completes the source, and proposing or checking writes nothing.

### Native Windows: found, fixed and verified (2026-12-04/05)

The first hosted run of this branch's Windows job failed nineteen workspace tests.
None had ever run on Windows: the checkpoint, review and editing work was verified on
Linux only, and the status entries said so. CI provided the missing platform, and each
fix was found by a diagnostic added for it rather than by guessing:

| Symptom | Cause | Commit |
| --- | --- | --- |
| `workspace.checkpoint.error` with no reason | the message interpolated a reason no test build has a language pack for | `6c65a04` |
| 19 → probe narrowed it to the read-back step; `os error 32` sharing violation | `Store::save` read the published record while the staged handle was still open | `484cb10` |
| 5 remained; `an answer is still streaming` | a ten-second wait on a two-core runner | `e1240df` |
| 3 remained; analysis names `project\a.txt`, workspace `project/a.txt` | `Path::display()` on Windows, compared literally with the manifest form | `3f88e2d` |
| 1 remained; `Access is denied` replacing a copy | the guarded reader's handle lacked `FILE_SHARE_DELETE`, and the analysis snapshot outlived the write | `62317dc`, `380d879` |

Hosted gates on `380d879`: **Linux workspace pass · Windows authentication guard
pass (native Windows chat and workspace tests) · wallet tests pass on Ubuntu and
Windows**. The two opt-in jobs are skipped as designed. This closes the native
Windows runtime verification that earlier increments recorded as pending — and it
was an honest gap, not a formality: nineteen tests failed there.

One intermediate run also failed two load-sensitive tests while a 22 GB local model
was resident; both pass in isolation and in every clean run since, and the toolchat
audit fixture was isolated from the machine's real profile in the same pass.

**Still open.** The reasoning-aware output reserve above (blocking a full live
proposal run), and native PowerShell candidate validation (the external table has no
`pwsh` row yet, so `.ps1` reports "no check" honestly). The hosted gates are green
and the native Windows runtime run is recorded above.

## 2026-12-04 — Phase 25.11 recorded (planned, not implemented)

The owner approved an architectural requirement — interchangeable AI providers
with capacity handover — and asked for it in the roadmap without delaying Phase
16.10c. It is recorded as Phase 25.11 in
[ImplementationPlan.md](ImplementationPlan.md) with the provider-neutral capacity
contract, the controlled-handover protocol, the local rescue-worker limits,
recovery without any model, the reuse map (25.6–25.8, 32, 16.0f–16.0h, 16.10) and
ten acceptance/failure scenarios.

One part is evidence rather than intent: the Codex App Server claims were checked
against **the installed** `codex-cli 0.174.0` by generating its protocol schema
(`codex app-server generate-json-schema --out <dir>`). That schema contains
`account/rateLimits/read`, `account/rateLimits/updated`,
`account/usage/read`, `account/read` and `thread/resume`, and the rate-limit
payload really does carry `primary`/`secondary` windows with `usedPercent`,
`windowDurationMins`, `resetsAt` plus a `credits` snapshot. It also contains
`account/rateLimitResetCredit/consume`, which this application will not call: the
plan says so explicitly, along with the prohibition on top-up nudges and
marketplace calls.

**Nothing here is implemented**, and no test asserts it yet. The compatibility
check that will guard it — regenerate the schema, assert the methods and fields
this code uses, report the version — is described in the plan as a future test,
not claimed as done.

---

## 2026-12-04 — Phase 16.10c.4 increment: scoped editing of the working copies

`feature/progressive-workspace-analysis`, commit `948aa4a` plus this increment.
This is the second half of 16.10c.4: the model's proposals now reach the working
copies through a review, and the originals remain a separate promotion.

**What was implemented.** `rc-runtime::workspace_edits` (declared and verified in
the previous increment) turns a model's `workspace-edits` block into a candidate
text without writing anything. The application side is
`model::chat::edits`: `chat_send_workspace_edits` asks for proposals over the
confirmed ranges — it always reads ranges, never the whole-workspace prompt,
because an anchor can only be checked against the range it came from — and
`chat_review_workspace_edits` assembles one candidate per copy and opens the
*existing* review dialog over it.

Assembly reuses `workspace_edits::candidate`, which refuses an anchor that is not
inside its own range, an anchor that occurs twice, overlapping proposals, an
unterminated block and a block that changes nothing. Each candidate is written to
a staging file under the profile, never over a copy; a manifest name that climbs
out of the staging directory is refused. A copy in a non-UTF-8 encoding is refused
with a reason instead of being round-tripped into corruption. Before assembling,
the findings are revalidated against the copies (`verify_workspace_findings`) and
against the workspace identity (`LiveCheckpoint::describes`), so stale evidence
cannot be turned into an edit of different bytes.

Approving the review writes only the working copies, through the same
version-checked transaction as the previous increment; the review carries
`ReviewKind::Edits`, which selects the message ("updated in the working copies;
the originals are unchanged") and the audit origin (`workspace edit`) instead of
the promotion wording. The review also states the coverage it rests on, so a
proposal assembled from part of a file says so. The ordinary promotion review then
shows the changed copies against the originals and remains the only way anything
reaches an original. The row menu offers both steps
(`cm_EditWorkspace`, `cm_ReviewWorkspaceEdits`).

**What was tested.** The interrupted session's test-first file
`crates/rcommander/src/model/chat/tests/workspace_editing.rs` is now compiled and
passes unmodified: it drives the whole path with a synthetic provider — analysis
of two copies, proposals, review of both files, a refused first review that
leaves the copies equal to the originals, then the promotion review writing the
originals — and is the acceptance evidence for "originals unchanged until they are
promoted separately". It also asserts the review kind and the coverage note, so
that approving an edit cannot be mistaken for promoting the originals. Two further
tests in that file cover the two failure paths the plan names: a proposal anchored
outside its own range is refused with a message that names the file and the reason
and reaches no copy, and a copy that changed after the review is refused while the
hand edit survives.

Four `rc-runtime` tests cover the proposal refusals themselves, and two
application guards cover "no workspace / no confirmed findings" and a manifest
name that escapes the staging directory. The review builder was refactored onto one
`ReviewPair`-driven implementation shared by promotion and edits, and all thirteen
existing review tests still pass.

Linux x86_64, Rust 1.97.1, `cargo fmt --all --check` clean;
`cargo test --locked --workspace --all-targets` under an isolated
`RCOMMANDER_CONFIG_DIR` passed 2,674 tests with 0 failures and 10 ignored;
`cargo clippy --locked --workspace --all-targets -- -D warnings` clean;
`cargo build --locked --workspace --release` exit 0;
`cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets`
exit 0 (a compile check, not a runtime run). Logs:
`target/workspace-edit-evidence/green-workspace-final.log`,
`green-clippy-final.log`, `green-release.log`, `green-windows-check.log`.
No live local-model run and no native Windows runtime run were performed for this
increment, so "a small model can propose a coherent edit of a large script"
remains unproven outside the synthetic provider.

**What remains unfinished.** Optional approved *validation* of an edited copy (a
linter or parser pass the owner approves separately from analysis) is not
implemented; the review shows the existing syntax verdict and runs nothing. The
edit review is not reachable from the chat panel itself, only from the panel row
menu and the commands. Native Windows runtime acceptance and one live local-model
end-to-end run remain pending for 16.10c.4 and 16.10c.5.

**Exact next step.** Add an approved validation step to the edit review (run the
existing validator for the file type on the staged candidate, show its verdict,
and never execute the file), then record the live local-model and Windows runs.

## 2026-12-04 — Phase 16.10c.4 increment: the review decides what is written

`feature/progressive-workspace-analysis`, commit `8570222` on top of
`dcdc7b1`. This resumes the interrupted 16.10c.4 work and finishes its first
half: the review dialog now applies exactly the selection it displays.

**What was implemented.** The dialog keeps its own review state (file ticks and
hunk ticks) after the review is built, but the model applied a freshly built
review and ignored both. `Model::apply_workspace_review(&WorkspaceReview)` takes
the displayed review as the only source of truth: an unticked file is not
written, an untaken hunk is not part of the bytes, and a partial selection is
assembled from the two versions that were displayed rather than re-derived from
disk. `apply_workspace_approved` remains as the wrapper that applies the
pre-ticked review and now delegates.

Two independent defects produced one red test. The second was layout: a vertical
separator inside a horizontal layout takes the whole height offered, so the
review row grew to the full available height and drew Apply/Cancel below the
dialog. The row now has a bounded height, and each tick box carries the file name
or the hunk header as its accessible name (the headless harness refuses a widget
without one).

Version checks now cover the reviewed path end to end. `ReviewItem` records the
hash of the original and of the copy exactly as displayed; `Change::require_version`
carries the reviewed version into the transaction, which re-checks it in `prepare`
and again immediately before the rename. A copy or original that changed after the
review is refused with a message and nothing is written. `Diff::apply_selected_preserving`
replays the source line endings, so a partially accepted CRLF file stays CRLF.

Durability: the transaction directory is created mode 0700 (a backup of a private
file must not be group readable), its manifest is published through the guarded
placement after the backups are flushed, and a target replacement stages the bytes
beside the target, flushes them, re-checks the version and renames. The guarded
placement is deliberately not used for the target itself: it also refuses a folder
the group may write in, and a umask-0002 desktop would lose the ability to send
edits back. Replacement preserves the permissions of an existing file, which the
previous temp-file rename did not.

**What was tested.** The interrupted command
`cargo test --locked -p rcommander --lib applying_the_workspace_review_obeys_the_displayed_file_selection`
failed before this change and passes now. Four new model tests cover an unticked
file, a partial hunk selection, CRLF preservation through a partial selection, and
a refusal when the original or the copy changed after the review. Four new
`rc-core` diff tests cover the preserving assembly, the mismatch refusals and the
no-final-newline case. Existing transaction, review and UI tests are unchanged and
pass.

Linux x86_64, Rust toolchain 1.97.1, on `8570222`: `cargo fmt --all --check`
clean; `cargo test --locked -p rc-core --lib transaction` 8 passed;
`--lib diff` 24 passed; `cargo test --locked -p rcommander --lib workspacereview`
13 passed; the targeted UI test 1 passed; `cargo test --locked -p rcommander --lib`
742 passed, 0 failed; `cargo clippy --locked --workspace --all-targets -- -D warnings`
clean. Logs are in `target/workspace-edit-evidence/green-*.log` (the red runs from
the interrupted session are kept beside them).

**What remains unfinished.** 16.10c.4 needs the other half: model-proposed edits
applied to the working copies through this review, with the original promotion
still a separate reviewed action. `crates/rc-runtime/src/workspace_edits.rs`
(candidate assembly from an edit block) and
`crates/rcommander/src/model/chat/tests/workspace_editing.rs` exist as unwired
drafts from the interrupted session; neither is in the module tree, so neither is
compiled or verified. Native Windows runtime verification of this increment is
pending; only the Linux run above was performed.

**Exact next step.** Declare `pub mod workspace_edits;` in `rc-runtime`, make its
two unit tests pass, then connect `chat_send_workspace_edits` /
`chat_review_workspace_edits` to the progressive workspace ranges and this review.

## 2026-12-04 — Phase 16.10c.5 increment: reviewed remote workspace ranges

The existing Yes/No disclosure covers multiple progressive requests for
the same question. The confirmation shows the selected copy names, exact
provider and model, maximum exchanges and expiry. Before Yes the app
captures content digests. Yes revalidates the manifest and the digests.
Each range is compared with overlapping fingerprint blocks from the
approved version before dispatch. Routed requests stay pinned to the
approved model and use the existing quota ledger. The worker suspends on a
failed exchange without automatically repeating the remote request.

Checkpoints retain confirmed findings and the routing choice, without
provider credentials or reusable authorization. Changing endpoint or
grant expiry opens a new review. Recovery after application restart offers
a fresh Yes before sending from the saved offset. Current-task findings
can accompany later batches. The reviewed requests exclude other chat
history and private system instructions.

Three tests first reproduced the local-only refusal. Four synthetic
loopback tests now cover one approval across direct and routed batches,
decline, copy changes before Yes, expiry, endpoint change, and restart.
The byte-verification test covers a range crossing digest blocks and
rejects altered request bytes. The earlier oversized-input test now
exercises No and verifies both zero HTTP exchanges and zero grants
instead of expecting a permanent refusal.

Linux x86_64 Rust 1.97.1 passed formatting, compilation of app, core and network
targets, 154 chat and document tests, 13 headless chat UI tests and one
focused byte verification test. The app and its tests cross-compiled for
Windows GNU with the existing proxy helper warning. Local logs are in
`target/workspace-remote-evidence/`. The next increment
will connect scoped edit proposals to the existing workspace review and
backup transaction.

## 2026-12-04 — Phase 16.10c.2 increment: hierarchical workspace documents

The existing document action now sends every confirmed workspace range
report through context-bounded file summaries, cross-file work, project
synthesis and final composition. It retains source numbers and appends the
confirmed byte intervals to the reviewable draft. The application measures
coverage. The model generates the observations, relationships and assumptions
that the owner can review against those intervals. Each contributing copy
is revalidated against its full saved digest and confirmed prefix before
composition. Other document workflows keep the existing single-request
pipeline.

The red test finished reading two nested copies but the flat document
request failed its context check. The new synthetic test uses a 2,048-token
local model and checks that every range report reaches a bounded stage.
It interrupts the project stage, confirms no draft was offered for creation,
then recomposes from the saved findings and reviews the resulting document
before saving. Both originals remain intact.

Linux x86_64 Rust 1.97.1 passed formatting, compilation of app, core and runtime
targets, 150 chat and document tests, 13 headless chat UI tests and four
content-identity tests. The workspace all-targets run passed 2,650 tests
with zero failures and 10 ignored. Logs are in `target/workspace-synthesis-evidence/`.
The next step is a reviewed remote scope for all the ranges of one task.

## 2026-12-04 — Phase 16.10c.3 increment: record the requested range

The progressive worker waits for the application to publish the next range
before making the provider request. Its source and byte interval stay in
the checkpoint until the corresponding finding is confirmed atomically.
Recovery and chat show an unfinished request separately from confirmed
coverage. Resuming after such an interruption is an explicit action and
can replay that one unconfirmed range. The existing bounded local output
retry still applies to a completed reply that reached its length limit.

The synthetic interruption test first found a null pending range. It now
checks the exact unconfirmed start after reopening, the visible notice and
the explicit continuation offset. Forcing a disk failure before dispatch
causes zero calls. Forcing it during publication of the second result leaves
the first result confirmed and makes no third call.

On Linux x86_64 Rust 1.97.1, the local verification script passed formatting,
application and test-target compilation, 115 chat tests and 13 headless
chat UI tests. App all-targets Clippy passed with warnings denied and the
Windows GNU build check passed with the existing proxy helper warning.
Logs are in `target/workspace-attempt-evidence/`.
The next increment is hierarchical document synthesis. Workspace-wide
verification applies before pushing the phase branch.

## 2026-12-04 — Phase 16.10c.3 increment: automatic workspace processing

On `feature/progressive-workspace-analysis` after `65a2615`, the worker
advances workspace ranges automatically on Linux and Windows. Each accepted
range waits for verified checkpoint publication before the next request.
The chat shows confirmed bytes, the active range and remaining bytes.
Pause finishes the active range. Stop keeps the preceding confirmed range.
Provider errors suspend the run with its confirmed work available.
Continuing within the same session also checks full source digests, including
any bytes that have yet to be processed. Original-file passes keep their
existing explicit batch controls.

The initial test stopped after 15,468 of 190,022 bytes. The fixed version
reaches the tail without another click. A blocking synthetic provider
verifies both pause and cancellation during its second request, including
the exact resume offset and zero further calls before resume. Another test
changes the unread tail while restoring file size and modification time.
Linux already caught that change via inode change time. Full digest
comparison also covers platforms without that metadata, including Windows.

Linux x86_64 Rust 1.97.1 passed formatting, application and test compilation,
114 chat tests, 13 headless chat UI tests, and workspace all-targets tests
(2,648 passed, zero failures, 10 ignored). Clippy passed with warnings
denied. Windows GNU app and test targets compiled with the existing proxy
helper warning. Native Windows runtime evidence remains pending. Logs are in
`target/workspace-progression-evidence/`.

Next, preserve a pending exchange before dispatch so an interruption can be
distinguished from a never-started range, then compose a hierarchical
document from all confirmed range reports.

## 2026-12-04 — Phase 16.10c.3 increment: recover confirmed workspace ranges

Starting point `e5257006529f1407e6fa53e78bbb0b55473528d9` on
`feature/progressive-workspace-analysis`. The first regression reproduced
confirmed coverage in memory with no recovery record after dropping the model.
The checkpoint now records the manifest identity, full working-copy digests,
confirmed ranges, report text, task, model label and processing state.
It uses the guarded output-placement service for atomic publication and
the workload redactor for saved report text. A range is exposed as confirmed
after its checkpoint is written and verified. A failed write stops the pass
before another provider request. There are no provider keys, credential
fields, connector objects or reusable grants in the record.

The Agent menu offers inspection, resume, restart and discarding the saved
analysis. Inspection reads the saved findings without inference. Resume
rechecks the manifest, protected original provenance and all bytes of the
working copies, including the unread suffix. A changed copy refuses resume
while retaining the historical findings for inspection. Restart captures
the current versions, and discarding the saved record keeps the copies.
The checkpoint stores the last confirmed range and skips persisted raw
overlap. The application marks a record left running after an interruption
and requires an explicit recovery action. This increment applies to Linux
and Windows progressive local workspace analysis.

On Linux x86_64 with Rust 1.97.1, the pre-push script passed formatting,
all-target app compilation, 111 chat tests, 13 chat UI tests, and workspace
all-targets tests (2,645 passed, zero failures, 10 ignored). The interruption
fixture stops a synthetic provider in its second request, recreates the
application model, and verifies the recovered request starts at the last
saved offset. Separate checks cover same-size changes to an unread suffix,
checkpoint publication failure, credential-shaped text and discard.
Clippy passed with warnings denied. The Windows GNU app and test targets
compiled with the existing proxy helper warning. Native Windows runtime
verification remains pending. Logs are in `target/workspace-recovery-evidence/`.

## 2026-12-04 — Phase 16.10c.1 first increment: local workspace ranges

`feature/progressive-workspace-analysis` starts from merge
`fceec4a710f223f32bcb4029c3e6dc10e893885b`. [PR #72's verification run](https://github.com/afrowaveltd/RCommander/actions/runs/47400504297)
passed on the exact head `ab835ef0bb73d769dbe7e3ddd839bf27e02bf34f`.
Hosted Linux Rust 1.100.1 passed formatting, 2,657 workspace tests, Clippy
and release build with 10 ignored opt-in tests. Native Windows passed 99
chat tests and the separate notification child test. The child had no
console window handle. Owner desktop sound playback was not exercised.
The two hosted opt-in jobs were skipped. Local release build on Rust 1.97.1
also completed successfully. Logs are in `target/pr72-evidence/`.

The existing complete workspace-copy prompt remains available for a small
set. When a workspace exceeds that prompt's aggregate byte or file-count
limit, direct and routed chat can read its working copies with the existing
local progressive range engine. The file names use manifest-relative paths.
The source checks still validate original provenance and open only working
copies. Every batch uses the chosen model's context and output reserve,
keeps per-copy coverage and lets the owner continue from the last confirmed
range. A changed copy loses its earlier coverage. Closing the workspace
stops the analysis and releases its captured sources.

The pre-change tests reproduced two independent refusals for a large
working copy and for ten nested copies. The new fixtures also exercise a
multi-MiB working copy and a replacement between batches. They use local
synthetic providers and assert coverage and delivery through the source tail.

Linux x86_64 with Rust 1.97.1 passed formatting, compilation of all
`rcommander` targets, 106 chat tests, 11 chat UI tests and workspace
all-targets tests (2,638 passed, zero failed, 10 ignored). These ran via
`python3 .github/scripts/check-local.py -p rcommander -t model::chat::tests -t ui::chat_window::clipboard_tests --workspace-tests`.
`cargo test --locked --workspace` with a separate temporary profile passed
2,661 tests including doctests, with zero failures and 10 ignored.
`cargo clippy --locked --workspace --all-targets -- -D warnings` passed.
`cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets --target-dir target/windows-chat62`
passed with the existing Windows proxy-helper warning. Native Windows tests
for this increment, opt-in live tests and owner UI acceptance are pending.
Logs are in `target/workspace-analysis-evidence/`.

A follow-up uses the full bounded prompt to check local routed capacity
before dispatch. A configured local model that cannot fit the complete
prompt can use the same range path. Remote selection still uses the full
request and an approved send stays bound to its destination. The regression
reproduced a 2,267-token requirement on a 1,800-token route before the fix,
then checked exact byte coverage and delivery through the source tail.
Formatting, app all-target compilation, 107 chat tests and 11 chat UI tests
passed locally on Rust 1.97.1. Workspace all-targets tests passed 2,639
with zero failures and 10 ignored. Windows GNU app and test targets compiled.

The document action is available after progressive workspace analysis. It
reuses the existing synthesis, preview and guarded placement pipeline with
findings from all contributing copies. The workspace, source policy and
recorded content are checked again before composition. A changed copy
refuses synthesis, and window-only revalidation marks the draft partial.
Two headless UI tests first reproduced the missing action and stale evidence
being accepted. They pass with a draft composed from two copies, review
before placement, and zero inference requests after a copy changes. The
document composer still uses the configured local provider.

Final local branch checks on Linux x86_64 with Rust 1.97.1 passed formatting,
app all-target compilation, 107 chat tests and 13 headless chat UI tests.
`cargo test --locked --workspace --all-targets` passed 2,641 tests, and
`cargo test --locked --workspace` passed 2,664 including doctests. Each
workspace run had zero failures and 10 ignored opt-in tests. Workspace
all-targets Clippy passed with warnings denied. The Windows GNU all-target
compile passed with the existing proxy helper warning. The phase branch
has compile-only Windows evidence. Logs are prefixed `document-` in
`target/workspace-analysis-evidence/`.

Persistent recovery across restarts, automatic batch progression, structural
cross-range synthesis, agent-proposed workspace edits and remote consent
across workspace batches are follow-on work. The bounded remote consent flow
remains the verified PR #72 path. See the Phase 16.10c acceptance criteria
for remaining encoding, resource-limit and native UI evidence.
The next checkpoint increment should reuse the `rc-core::workload` journal
and the existing progressive content fingerprint. Reopening a workspace
must revalidate the manifest and the committed ranges before resuming.

## 2026-12-04 — PR #72 follow-up on `fix/simple-remote-file-consent`

Starting revision `b8e89fc41fb12cdd783e267d004dad6eb9ca336d`. The Linux
retry in [run 47354575468](https://github.com/afrowaveltd/RCommander/actions/runs/47354575468)
installed all native packages and reached workspace tests. The Windows job
and Linux retry both failed the unverified-loopback review assertion. Its fixture used
`KeyEchoStrings`, so the review rendered as `ai.remote.review` with no
filename on either platform. The regression now uses the shipped English
pack and a question that cannot itself satisfy the filename assertion.
The Linux workspace retry also reproduced a document UI test failure: the
test clicked a position from the old layout after replacing the draft.
It now renders the draft and its controls before clicking, and still checks
review, creation and preservation of both original files.

Automatic workspace disclosure prepares the guarded copies once. Preflight
and reviewed admission use the same instructions, complete serialized copy
contents, message framing, output limits and quota route. The review pins
the destination selected for that workload; if it no longer fits, the send
stops and another destination requires a fresh Yes. The application reloads
the workspace snapshot before accepting consent. Tests cover insufficient
context, insufficient quota, exact complete copy delivery to a fallback,
and a provider that loses capacity before confirmation. The pre-change
reproduction had three routing failures and one passing existing disclosure
test. The separate locale reproduction showed `file missing from
"ai.remote.review"`.

The English, Czech and Arabic packs use the same Yes/No flow and show the
destination, selected files and question. A headless UI test exercises
declining the review with the draft and file selection intact. The dialog
uses the same globally unique egui ID through the supported constructor.
The Windows gate launches a synthetic child using the notification process
settings and checks its console window handle. [Windows creation flags](https://learn.microsoft.com/en-us/windows/win32/procthread/process-creation-flags)

Reusable pre-push checks are in `.github/scripts/check-local.py`. The
script runs formatting, compiles test targets, and uses an isolated
RCommander profile for focused and workspace tests.

Local verification on Linux x86_64 with Rust 1.97.1:

| Check | Result |
| --- | --- |
| `python3 .github/scripts/check-local.py -p rcommander -t model::chat::tests -t ui::chat_window::clipboard_tests --workspace-tests` | Exit 0. `cargo fmt --all` and its check, all-target app compilation, 102 chat tests, 11 chat UI tests, and workspace all-targets tests passed. The workspace run had 2,634 passes, zero failures, and 10 ignored opt-in tests. |
| `cargo test --locked --workspace` with a separate temporary profile | Exit 0. 2,657 passes including doctests, zero failures, 10 ignored. |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0. |
| `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --all-targets --target-dir target/windows-chat62` | Exit 0. Compile-only with the existing Windows `rc-network` proxy helper warning. |
| English, Czech and Arabic TOML comparison | Both copies of each confirmation and Yes/No label agree. All five confirmation placeholders are present. |

Logs are in `target/pr72-evidence/`. The ignored tests are opt-in Strata,
SFTP, GitHub and screenshot checks. The native Windows console check and
hosted release build are pending. Phase 16.10c remains separate and begins
after PR #72's hosted quality gates pass.

## 2026-12-04 — Explicit remote file consent and Windows notification (verification pending)

Owner request: selected ordinary files must be analyzable with remote/cloud
models after a simple Yes/No disclosure question, not an unconditional
privacy refusal. The proposed change opens the question from normal Send
for a remote original or workspace-copy analysis, including cloud aliases
behind a loopback provider. Failed local-weight verification offers the
same review for the explicit file operation. The review names the model,
destination, files, question and bounded consent scope. No preserves the
draft; Yes uses the existing reviewed inference broker. A single explicit
approval does not require enabling unattended remote routing. Explicit
policy denials still apply. No unrelated private history or tool schemas
are included; workspace contents are captured and revalidated before
approval. The initial workspace size limit remains Phase 16.10c work.

The Windows sound plan invokes PowerShell to play a notification beep.
The proposed change hides that helper console without changing manually
opened terminals. This explains the reported flash, but has not been
reproduced on the owner's machine.

Added synthetic direct and routed cloud consent tests, cancellation and
changed-copy rejection checks, an unverified-locality case, and scoped
network-approval/explicit-denial coverage. No real provider requests or
local Rust tests were run in this session. Hosted same-revision gates and
owner UI verification are pending.

## 2026-12-04 — PR #71 protected workspace source review (verification pending)

Accepted the Codex P2 review finding: a protected ancestor such as
`.ssh` or `.aws` can disappear from the path spelling when a file is
copied into a workspace. A user-profile read grant is not equivalent to the
guarded original-text reader's protected-source checks.

The proposed correction shares the original-text path validator and applies
it to the original spelling, its current resolved location, and the
resolved source recorded when the workspace copy was created. Original
contents are not opened for this validation. Copy creation records resolved
source provenance for single files and recursive trees, and uses that
resolved path as the copy source. A retargeted alias cannot make previously
copied protected content eligible. Existing manifests remain readable,
but missing provenance requires preparing a new workspace before agent
text analysis. This does not forbid ordinary manual file-manager operations
or claim that the source-copy operation is an atomic identity transaction.

Tests added for synthetic files in protected directories (including
case-insensitive names), a protected alias before and after retargeting,
recursive-copy provenance and legacy manifest parsing. All test data is
synthetic; no actual credentials or provider calls are required.
The earlier Windows CI run
[228](https://github.com/afrowaveltd/RCommander/actions/runs/47307014262)
passed all 92 chat tests at the previous revision; Linux stopped at
rustfmt, corrected in `f492f9f`. The new review changes invalidate that
acceptance evidence for the final revision. No local Rust toolchain is
available in this session; await same-revision hosted gates before merge.
Full race-resistant source capture and workspace identity validation remain
part of the existing Phase 16.10c follow-up.

## 2026-12-04 — Phase 16.10a/c: real workspace chat context (partial)

Owner's Windows report after PR #70: Process with agent created a copy of
`DeleteTemps.ps1`, but asking for script optimization produced invalid
`get_system_info.sections` and a model answer referring to a failed
`navigate.directory` call. Inspection established a missing integration:
the visible workspace system note is not provider conversation history,
ordinary panel context is disabled for an active workspace, and the copied
file contents were not supplied to the model. The observed navigation error
does not by itself establish which actual tool call was made.

PR #71 (`fix/workspace-chat-context`, implementation through `afc14cc`)
proposes a first read-only repair: owner-selected manifest copies are read
with the guarded text reader under a temporary scoped read policy, audited,
and attached as data to the current question. Both direct and routed paths
require verified local inference and omit unrelated tool schemas in this
mode. The original and copy are unchanged by this review; the proposed
optimization is returned in chat, not written to the copy. The host inventory
also accepts an exact known singleton section string as well as an array,
with matching schema; invalid names and unrelated arguments still fail.

**Temporary implementation limit, not a feature requirement:** at most
eight files and 8192 bytes of source/decoded text in the initial review
path. Oversized/incomplete input is refused explicitly. This is not a
limit of the file manager, the existing original-analysis range pipeline,
or a target limit for workspace workloads.

**Owner decision (2026-12-04): remove the fixed aggregate file-size and
file-count ceilings from workspace processing.** Real Bash/PowerShell
applications, including full TUI programs, may occupy tens or hundreds of
KiB in a single script, and multi-file projects can be larger still.
Track this as Phase 16.10c in the plan: reuse the existing progressive
range reader, coverage and synthesis, context budget, persistent
checkpoints and reviewed edit pipeline on **manifest copies**, without
requiring original analysis or switching to a larger model. Keep bounded
individual operations, not a small total source limit. Progress, cancellation,
resumption, actual coverage, encoding, identity revalidation and explicit
partial results are required. The initial local-only disclosure boundary
is unchanged; any later remote workspace support needs its own reviewed scope.
No script execution, automatic original overwrite or unrestricted navigation.

Regression tests added for direct and routed local copy delivery,
original/copy preservation, remote routing refusal and oversized input;
inventory schema/argument tests extended. Quality gates run
[226](https://github.com/afrowaveltd/RCommander/actions/runs/47305954264)
was still in progress when this status was recorded. No completed CI,
real-provider acceptance, native owner-machine reproduction or large
workspace implementation is claimed. Historical Phase 16.10a copy creation
and Phase 16.4 review evidence below remains valid for those slices, not
proof that the agent had received or edited the copied content.

## 2026-12-04 — Native Windows CI socket failures (fix pending verification)

The native Windows jobs at `cca17ebe8167d0873556793f9acfe60bd8568234`
failed in two distinct loopback tests. Neither requires Ollama, Strata,
DeepSeek, an API key, or any running inference engine.

- [Quality gates run 219](https://github.com/afrowaveltd/RCommander/actions/runs/47272504902),
  Windows authentication guard: `http::client::proxy_tests::cancellation_closes_an_inflight_proxy_exchange`
  failed at the peer read with Winsock 10060 (TimedOut). Linux workspace passed.
- [Windows portable test build 24](https://github.com/afrowaveltd/RCommander/actions/runs/47272556280):
  `model::chat::tests::reviewed_originals_use_the_broker_for_direct_and_routed_progressive_calls`
  failed at a mock-server read with Winsock 10035 (WouldBlock), then the
  assertion that continuation sent additional requests failed.

The proposed correction restores blocking I/O on accepted fixture sockets
whose listener is nonblocking, in both reviewed-original-analysis fixtures.
The shared HTTP transport now uses deadline-bounded cancellable nonblocking
I/O on Windows, so cancellation does not rely exclusively on a different
thread interrupting a blocking receive through a duplicate socket handle.
Other platforms retain their blocking timeout path. The existing typed
cancellation and exact wire/privacy assertions remain mandatory. A new
Windows regression exercises cancellation without the shutdown shortcut;
a delayed-response fixture checks that waiting for data still succeeds.

No CI tests were removed, ignored, or made dependent on a real model.
The original native CI failures are reproduced in hosted logs; the new
regression was written before the transport correction, but was not run
locally (no Rust toolchain or native Windows environment available here).
Formatting, Linux workspace/Clippy, the Windows proxy/provider gates and
the Windows portable chat suite are **pending** on the corrected revision.
Do not declare a successful Windows build or publish a release until the
appropriate native acceptance has passed. The portable workflow requires
a new run on the corrected revision; rerunning the old failed revision
would not verify the fix.

## Summary

| Phase | Area | State |
| --- | --- | --- |
| 0 | Reverse-engineering / behavioural model | **done** |
| 1 | Project foundation, git, quality gates | **done** |
| 2 | `rc-core` engine | **done** |
| 3 | Localisation (`rc-i18n`) | **done** |
| 4 | Previewer engine (`rc-viewer`) | **done** |
| 5 | Archive engine (`rc-archive`) | **baseline done; extensions pending** — 5.5–5.6 / issue #1 |
| 6 | Help system (`rc-help`, `Docs/`) | **done** |
| 7 | Remote file systems (`rc-remote`) | **partial** — FTP/SFTP panels and saved sessions implemented with recorded live SFTP verification; interactive prompt for missing credentials remains unfinished |
| 8 | MCP integration (`rc-agent`) | **done** — server + client tested, host bridge wired, `rcommander mcp` subcommand, and an agent panel in the UI for connecting to external servers and running their tools. HTTP transport now runs on the shared `rc-network` stack with session identity, event-stream answers, cancellation and distinct 401/407 failures; stdio unchanged |
| 9 | Application model | **done** — including background job control (start, poll, cancel, aggregate progress) |
| 10 | egui user interface | **partial** — dual panels, thumbnails, dialogs, configurable button bar, editor/viewer/help, Git UI and background jobs are reported working; inline tree, search result views and thumbnail controls still need refinement |
| 11 | Platforms | **partial** — historical live Linux and Windows checks; Windows MSVC portable build #7 succeeded at 351baeaa; Linux UI regression #1 succeeded at 482618a; #8 is a separate revision; current Android APK unverified |
| 12 | Verification | **partial** — Linux at `5c47e0f`: `cargo test --locked --workspace` 2,088 passed / 0 failed / 2 ignored, strict Clippy and `cargo fmt --check` clean, `cargo build --workspace` green; the library crates also check on Rust 1.88. An earlier revision recorded `--all-targets` 1,947 passed and a release build. Windows/Android, live external services and the hosted gates still need their own evidence for this revision |
| 13 | Secure remote access (SFTP/SSH, sessions, credentials) | **partial** — 13.1 (host keys), 13.2 (key file / agent / password), 13.4 (encrypted store, migration) and 13.3 (saved session profiles with `ssh_config` import), 13.5 (SFTP in the panel, verified against a real OpenSSH server) and 13.7 (the confirmed factory-reset page that makes a lost passphrase recoverable) are done; focused saved-session password prompt, existing-wallet unlock and interactive authentication retry implemented; verification and live acceptance remain |
| 14 | Colour themes and surface controls | **partial** — base themes/editor, fonts/chrome and surface-aware F-key row recorded; modifier row implemented, menu audit and advanced effects remain |
| 15 | Git repositories as panels | **partial** — repository panels, revision copy-out, clone, branch switching, staging/committing, fetch/pull/push/merge have recorded implementation; remaining credential and live-integration coverage needs review |
| 16 | Interactive AI workspace | **partial** — chat/streaming, panel, providers, prompt catalogue/editor/pins, copy/review/hunks/backup, policy engine and MCP catalogue recorded; model catalogue, durable token ledger, admission control, provider connections/discovery provenance (`model_catalog`, `quota`, `admission`, `providers`), the **deterministic router** (`routing`), the headless dispatch vertical and **model-to-tool broker** (`rc-runtime`), tool schemas and `tool_calls` parsing in `rc-llm`, **tool calling in the conversation** (offer, broker, ask, run, quote as data) and an **MCP server registry page with per-server trust levels**, routed chat with a metered receipt, and a **routing wizard** (connections, discovery, model classification, quotas, ordered routes with a live preview) recorded; model-to-MCP calls, per-route fallback budgets, provider counters, checklist, workload/runtime, durable sessions and teams/Commons and typed resolution/custodian delegation (16.0f–h) open |
| 17.0 | Shared Markdown, syntax highlighting and annotations | **partial** — shared rendering/highlighter and language extensions recorded; annotations, remaining consumer migration and TUI coverage need verification |
| 17 | Rich document previewer | **partial** — Markdown/code/hex views; annotations, PDF/Office, binary inspection and viewer integration pending |
| 18 | Plugin architecture | **partial** — location/registry, table capabilities, TOML command/MCP sources and on/off manager implemented; manifest verbs, renderers, isolation, installer, agent catalogue/calls and Workshop pending |
| 19 | Integrated SSH terminal and PowerShell remoting | **pending** — SSH terminal (19.1–19.5), Windows WSMan/WinRM and optional PowerShell-over-SSH sessions, scoped agent execution and Windows diagnostic workloads (19.6–19.9); no RDP dependency |
| 20 | Optional privileged system capabilities | **pending** — narrow helper, OS authentication, verified backup/restore and optional installation; not required for normal chat |
| 21 | Portable host diagnostics, System Check and repair workloads | **pending** — read-only diagnostics, evidence-based approved repairs, preventive checks, portable technician mode, remote .NET/Apache deployment and optional diagnostic integrations |
| 22 | Native WSL integration and cross-OS workspaces | **pending** — native filesystem/execution providers, mount-aware path mapping and cross-OS tests |
| 23 | Database panels and administration (SQL and document stores) | **pending** — SQLite/PostgreSQL first, read-only browsing and SQL workspace, reviewed edits, comparison, transfers, backup/restore and AI DBA; SQL Server/MySQL/MariaDB and native MongoDB document provider (23.10) later |
| 24 | Afrowave Personality Studio and creative agent teams | **pending** — editable persona packs independent of model/role/permissions, optional creative teams, local/remote image providers, structured document composition and export, and a separately deployable affordable-model public gateway; reuse Phase 16 and keep Agent Commons text-only |
| 25 | Persistent Workspaces and durable runtime | **pending** — workspace/session restore, GUI-independent execution, durable to-do/step/attempt ledger, safe-unit drain, verified effect recovery, optional background/tray and restart |
| 26 | External Agent Runtimes | **pending** — optional DeepSeek Harness SDK adapter, native chat, scoped MCP, independent Git/release roles and multi-runtime teams |
| 27 | Capability Discovery and Plugin Workshop | **pending** — semantic category contracts, reusable panels, discovery across RC/Harness/MCP and independently reviewed plugin creation/activation |
| 28 | Virtual Hardware Laboratory | **pending** — virtualization providers, independent host and guest controls, exclusive approved USB, driver test/recovery and lab workspaces |
| 29 | Network Workbench | **partial** — 29.2 proxy diagnostics and the reviewed proxy setup *model* exist headlessly with typed results and corrective actions; the interface, SOCKS support, packet capture and the wider diagnostic surface are pending |
| 30 | Browser and API Workbench | **pending** — HTTP/API collections and contract tests, browser adapter, end-to-end visual/functional acceptance |
| 31 | Local Knowledge Engine | **pending** — private local full-text index, optional OCR/embeddings and source-linked retrieval |
| 32 | Workflow Studio | **pending** — versioned reusable graphs, deterministic steps, agent handoffs, checkpoints and optional personal triggers |
| 33 | Remote Visual Workspace | **pending** — optional RDP/VNC/VM console and scoped graphical evidence/interaction |
| 34 | Directory Services and Identity | **pending** — AD/Samba/OpenLDAP panels, access diagnostics, reviewed object management and typed provisioning templates |
| 35 | Backup, Synchronization and Recovery | **pending** — provider adapters, comparison/sync previews, verified backup and restore drills |
| 36 | Developer Toolchain and Software Integrity | **pending** — SDK/toolchain inventory, optional LSP/DAP, dependency/license review, SBOM and artifact verification |
| 37 | Research and Internet Workbench | **partial** — 37.1 egress broker with destination validation, budgets and audit evidence, 37.2 research contracts, extraction, `web.*` tools and a revocation-aware cache, and 37.5 staged artifact download are implemented and tested. GitHub (37.3), Learn/SearXNG (37.4), the research interface and cache controls (37.6) and the version-aware developer workflow (37.7) are not implemented |
| 38 | Afrowave Academy / Prompt Engineering Lab | **pending** — versioned instruction curriculum, behavioral examinations, controlled experiments, review and shared GUI/TUI |


---

## Phase 0 — Reverse-engineering (done)

| Step | Evidence |
| --- | --- |
| 0.1 Unpack the distribution | installer → appended ZIP → `INSTALL.CAB` (123 files) extracted with `7z`; procedure documented in [`analysis/reverse-engineering.md`](analysis/reverse-engineering.md) |
| 0.2 Extract behaviour data | 594 internal commands (24 sections) parsed to `crates/rc-core/data/commands.tsv`; 100-entry English menu tree parsed; 1 070 string-table entries; 7 dialog templates; 6 Delphi forms |
| 0.3 Decompile with Ghidra | Ghidra 12.2 headless on the 64-bit image: 11 336 functions, 14 376 strings, 420 keyword-referencing functions identified, 220 decompiled for review |
| 0.4 Behavioural specifications | `analysis/spec-01…04.md` (≈4 800 lines) + `analysis/reverse-engineering.md` with the clean-room boundary |

## Phase 1 — Foundation (done)

- `git` repository initialised, `.gitignore` excludes the proprietary `work/`
  directory and all build output.
- `rust-toolchain.toml`, workspace manifest with 8 member crates.
- `README.md`, `ImplementationPlan.md`, `ImplementationStatus.md`, `LICENSE`,
  `analysis/`, `Docs/`, `locales/`.

## Phase 2 — `rc-core` (done)

`cargo test -p rc-core` → **244 tests, 0 failures.**

| Step | Module | Covered by tests |
| --- | --- | --- |
| 2.1 | `entry`, `format`, `error` | attribute rendering, size/date formatting, date filters, error paths |
| 2.2 | `location` | local/archive/remote arithmetic, URL parsing, parent/child, display |
| 2.3 | `mask` | `*`, `?`, classes, ranges, escapes, separators, `*.*` semantics, errors |
| 2.4 | `sorting` | natural order, dirs-first, reversed, per-field, unsorted mode |
| 2.5 | `selection` | select/invert/mask/same-extension/statistics/serialisation |
| 2.6 | `listing` | read, filter, hidden, `..`, cursor, re-read keeps cursor, errors, backend listings |
| 2.7 | `ops` | copy/move/delete/mkdir/rename, overwrite modes, append, cancellation, progress, symlinks, cross-device move |
| 2.8 | `config` | defaults, TOML round trip, unknown keys, portable config dir, archive extensions |
| 2.9 | `history`, `hotlist`, `tabs` | MRU, thinning, capacity, navigation, tab lifetime rules |
| 2.10 | `command`, `keymap` | 594-command catalogue by name/id, classic key map, overrides, invalid shortcuts |
| 2.11 | `drive`, `comment`, `quicksearch` | free space arithmetic, `descript.ion` round trip, cycling search |

## Phase 3 — `rc-i18n` (done)

`cargo test -p rc-i18n` → **81 tests, 0 failures.** Language packs parse and
validate, the fallback chain is current → English → key, RTL detection works for
Arabic/Hebrew/Persian/Urdu and for mixed strings, `en.toml` and `cs.toml` ship
155 identical keys each and are copied to the repository `locales/` directory for
runtime loading.

## Phase 4 — `rc-viewer` (done)

`cargo test -p rc-viewer` → **161 tests + 6 doctests, 0 failures.** Magic-byte
classification (images, text, archives, executables, media, opaque binaries),
encoding detection incl. UTF-16/32 and legacy code pages, hexdump model,
image decoding with a pixel budget, unified loader that falls back to hex for
unknown binaries.

## Phase 5 — `rc-archive` (done)

`cargo test -p rc-archive` → **130 unit + 4 integration tests, 0 failures.**
Reads ZIP (stored/deflated, ZIP64, unicode and backslash names, CRC verified),
TAR, TAR.GZ/BZ2/XZ/ZST and single-file GZ/BZ2/XZ/ZST, and 7Z; writes ZIP and
TAR.GZ atomically; `list_dir` synthesizes intermediate parents; extraction
validates every member name before the first write, so `..`, absolute paths and
drive letters are refused all-or-nothing; `test()` reports damage instead of
panicking; everything streams through a 64 KiB buffer.

Verified through the app: `crates/rcommander/src/model/tests.rs::a_zip_archive_can_be_entered_and_listed`
creates a real ZIP, enters it as a location and lists its members.

## Phase 6 — `rc-help` + `Docs/` (done)

`cargo test -p rc-help` → **68 tests, 0 failures.** Topics are discovered at any
depth from `Docs/<Topic>/<lang>.md`, the first heading becomes the topic title,
English fallback and cross-topic link resolution work, and a Markdown model
(headings, paragraphs, lists, tables, code, quotes, rules, inline styles) is
parsed defensively.

Content: **20 topics × 2 languages = 40 files** in `Docs/`, covering getting
started, panels, selection, file operations, previewer, editor, search, archives,
FTP, synchronisation, multi-rename, keyboard, command line, MCP agents,
languages & RTL, configuration, tabs, hotlist/history, button bar, custom columns.

## Phase 7 — `rc-remote` (partial; historical baseline followed by updates)

`cargo test -p rc-remote` → **111 tests + 3 doctests, 0 failures** (offline, with
an in-process mock FTP server; 115 with `--features sftp`, 110 with
`--features ftps`).

Implemented and tested: FTP passive/EPSV and active PORT/EPRT, `MLSD` with
`LIST` fallback (including the year-vs-time and symlink cases), `MDTM`/`SIZE`/
`MLST`, chunked cancellable `get`/`put`, recursive `get_tree`/`put_tree` with
path sanitisation, error mapping (550 → not found, 530 → authentication, refused
connection → connect error). FTPS/SFTP were originally compile-checked and unit-covered only. **Later work** recorded in the secure-remote sections includes a live OpenSSH/SFTP test, host-key checks and encrypted credentials. The counts above describe the earlier baseline, not the latest implementation.

Wired into the application: `Ctrl+F` opens the connect dialog, which builds an
`rc_remote::ConnectionSpec`, connects and turns the active panel into a remote
directory (listing with sizes, dates, symlink kinds and unix modes);
`Ctrl+Shift+F` disconnects. Navigation, `download_selected` and `upload_paths`
work through a [`RemoteBackend`] abstraction, so the behaviour is covered by
tests with an in-memory backend while production uses the real client.

Remaining gaps: an interactive password prompt is needed when no stored secret is available. The FTP transfer path also needs a final audit against the common background queue; optional live SFTP tests must be reported separately from offline tests.

## Phase 15.4a — reading the machine's Git configuration (done, behind approval)

`cargo test -p rc-git --lib config` → **7 tests**, `cargo test -p rcommander --lib git`
→ **5 tests**, plus 2 UI tests.

`rc_git::config` reads the merged system, global and repository configuration with
libgit2 and exposes only what the application can use: identity, `credential.helper`,
`url.*.insteadOf` rewrites (with longest-prefix matching), `core.sshCommand`,
`init.defaultBranch`, the files it read and any problems, plus the credentials found in
a `store` helper's `~/.git-credentials`.

That last part is why the whole thing is gated. *Configuration ▸ Git configuration…*
loads the configuration **into the dialog** and shows exactly what was found — hosts
and helper names, never a password — with **Allow** / **Not now** and a *Remember this
decision* checkbox that writes `[git] read_system_config = "ask" | "allowed" |
"denied"` into `settings.toml`. `StoredCredential` has a hand-written `Debug` that
prints `<redacted>`, so a stray log line cannot leak a secret, and credentials never
touch the disk.

The model keeps the loaded configuration in `git_config`, offering `git_identity()`,
`git_credential_for(protocol, host)`, `git_rewrite_url(url)` and `git_config_summary()`
to the parts that will use them (remote authentication in 15.4b, clone in 15.5).

## Help text: a guard against characters nothing can draw (fix)

`cargo test -p rcommander --test ui_smoke every_help_character` → **1 test**.

Writing the new help topics exposed a mistake that had been in the documentation from the beginning:
the menu paths were written with `▸` (U+25B8), which none of the bundled fonts contains. The
application draws a **tofu box** for such a character, so every "Configuration ▸ Options" in the help
had been showing a small empty rectangle. `egui_kittest` turns the same thing into a panic, which is
how it was finally noticed.

28 help files now use `→`, which the fonts do contain, and a new test walks every `Docs/*/*.md` and
asks egui whether each character can be drawn with the bundled faces. A future topic that gains an
emoji or an exotic arrow fails here instead of shipping a box — help topics are user-editable files,
so this is the editor's guard as much as ours.

## Phase 16.17c — pins and recency (done)

`cargo test -p rcommander --lib pin_tests` → **4 tests**, one config round-trip test, one UI test.

The picker listed the catalogue alphabetically, which is a list nobody scrolls. It is now ordered by
usefulness: **pinned** prompts first (marked with `*`, a *Pin*/*Unpin* button on every row), then
what was used in this session, then the rest.

The split between the two is deliberate. Pins are a **setting** (`[prompts] pinned` in
`settings.toml`), so they survive a restart — a test writes and reads the file back, and one checks
that a settings file from before this section still loads. Recency is **memory only**: a file that
remembers which question you asked when would only grow, and its value expires within the hour.
The recent list has a budget of eight entries, which a test pins down.

The category filter and the search still win: a pinned Files prompt does not appear in the Git tab,
because an ordering that overrides an explicit filter is not an ordering, it is a bug.

## Phase 16.17b — the prompt editor (done)

`cargo test -p rc-core --lib prompt` → **13 tests**, `cargo test -p rcommander --lib editor_tests` →
**4**, plus a UI test that edits a shipped prompt and resets it.

*Configuration → Agent → Prompts…* (`cm_Prompts`) closes the gap the previous commit left open:
prompts can now be created, changed and reset without opening a text file. The page shows the
catalogue by category with a badge (*mine*, *edited*) and the form beside it: title, one-line
description, category for a new prompt, the body, and — the useful part — **what each variable in
the text will be replaced with right now**, which is the fastest way to notice that `{{host}}` is
empty because the panel is local.

The mechanism is one rule instead of three: **editing a built-in is a copy with the same id.** The
shipped file is never written to (an upgrade replaces it), the catalogue merges by id so the picker
shows one prompt and not two, and *Reset* means exactly "stop overriding, use the shipped text".
While the user edits, the page shows the shipped wording underneath, so resetting is not a leap of
faith. `rc_core::prompt` keeps the originals in a separate table (`originals`), which is also what
lets `is_overridden` answer the badge question honestly.

A new prompt gets an id derived from its title (`diagnostics.proc_to_spadlo`), because an id is what
a settings file or an audit entry would refer to and nobody should have to invent one. Non-ASCII
characters become underscores: the id has to survive a file name and a TOML key on every platform.

## Phase 16.16/16.17a — the prompt catalogue and its picker (done)

`cargo test -p rc-core --lib prompt` → **11 tests**, `cargo test -p rcommander --lib prompts` →
**7 tests**, plus **2 UI tests**.

There was no prompt catalogue at all: every session started from an empty input. `rc_core::prompt`
is a TOML catalogue grouped by category — files, Git, remote, build, diagnostics, general — with
**26 built-in prompts** shipped as data files (`prompts/*.toml`), a user layer in
`<config>/prompts/`, typed variables and a renderer.

The design rule that keeps the feature honest is in the module docs and in the help topic: **a
prompt is data**. Inserting one fills the input and grants nothing; permissions stay in the policy,
and there is deliberately no `{{file_content}}` variable that could quietly send a file somewhere.
The variables are the five things the application actually knows: `cwd`, `selection`,
`selection_count`, `model`, `host`.

Three decisions came out of writing the tests:

* **An unfillable variable stays visible.** `{{host}}` in a local session is printed as `{{host}}`
  and the preview says which names were not filled. A blank would be a silent bug; a visible marker
  is an honest one, and the input still shows what will be sent.
* **A broken file costs only that file.** A TOML typo, a prompt without an id or without text is
  reported in `problems()` and skipped, so one mistake cannot empty the catalogue. Built-in prompts
  are read-only by construction — an upgrade must never overwrite the user's words, so changing one
  means copying it.
* **Saving one prompt keeps its neighbours.** Saving rewrites the category's file after merging what
  is already there, which a test checks by saving two prompts and reloading from disk.

The picker sits in the chat input: category tabs, a search field, the list with a hover text on
built-in prompts and a **preview of the finished text** before the insertion. `Configuration →
Prompts` (the editor) and the reset-and-diff for an edited system prompt are the next slice; until
then the TOML file is the editor, which is versionable and portable, as the help topic says plainly.

## Phase 17.0b — C#, SQL, HTML, CSS and three shell families (done)

`cargo test -p rc-core --lib syntax` → **21 tests** (8 more than before).

The highlighter covered nine languages; it now covers the ones the panel owner actually meets:
**C#**, **SQL**, **HTML/XML** and **CSS**, plus **PowerShell** and **Windows batch** beside the POSIX
shells. Fence words and file names both work (`cs`, `csharp`, `c#`, `Main.cs`; `ps1`, `pwsh`;
`run.cmd`; `page.html`, `xml`; `site.css`, `scss`).

Four of them needed rules rather than keyword tables, and that is where the honest work was:

* **HTML** colours the tag name, the attribute names and the quoted values, and leaves the prose
  between them alone — that is what makes the structure readable instead of a coloured paragraph.
  An HTML comment carries over to the next line like any other block comment.
* **CSS** knows the difference between a selector, a property and a value: it tracks `{ … }` depth
  across lines, keeps the `.`/`#` of a selector attached to its word, colours a hex value as a
  number, and does not mistake `0` for a property name.
* **PowerShell** colours `$variables` (including `$env:PATH`), `-Parameters`, `Verb-Noun` cmdlets
  and its own keyword list, all matched without regard to case.
* **Batch** colours `REM`/`::` comments, `:labels`, `%VAR%`, `!VAR!` and the positional arguments
  `%1`/`%*` — the last of which have no closing `%`, which a naive scanner gets wrong.

SQL matches keywords in either case (`SELECT` and `select` are both real style), and its `--`
comments are claimed explicitly, because the generic scanner would read them as two minus signs.

**The Configuration menu was reorganised** at the same time, since a flat list of eighteen buttons
is a wall, not a menu: *Colors*, *Fonts*, *Security* and *Factory resets…* open the options dialog
on their own page (`cm_Colors`, `cm_Fonts`, `cm_Security`, `cm_Dangerous`), and **Git ▸** and
**Agent ▸** are submenus. *Show files* appears in the agent submenu only while a panel is actually
showing the chat, because a menu entry that does nothing is worse than no entry.

## Phase 16.1c — the chat lives in a panel (done)

`cargo test -p rcommander --lib chatpane` → **4 tests**, plus **2 UI tests**.

The chat was only a floating window, which is the wrong shape for the question it exists to answer:
a window covers the files it is talking about. A panel can host the conversation with the other
panel still listing a directory, and that is what the plan asked for.

`Panel.chat` is the whole state: when it is set the panel draws the chat instead of its listing, and
the listing is **not** touched — same directory, same cursor row, same marks. That is the property
the tests pin down, because the opposite (a pane that quietly reloads and loses your place) is the
kind of thing a user only notices after it bites them. `cm_ChatPane` puts the chat in the *passive*
panel, `cm_SrcChat`/`cm_TrgChat` toggle one named panel, and `cm_ChatFiles` — or the pane's own *Show
files* button — restores **both** panels, since two chat panes would leave no file list at all.

The window and the pane share one rendering function, so they cannot drift: the window keeps its
frame and title, the pane gets a header with the panel name and *Show files*. A panel is narrower, so
its input row is one line instead of two rather than pushing the transcript out of sight.

Keyboard handling needed no new rule: typing into the input takes the focus, and the existing
shortcut handler already steps aside when a widget has focus. That is why F-keys do not navigate the
hidden list while somebody is typing a question.

## Phase 18.2a — one `Location` variant for every plugin (done, first slice)

`cargo test -p rc-core --lib plugin_tests` → **5 tests**, `cargo test -p rcommander --lib sources` →
**7**, and the whole workspace still green.

The panel owner's question was the right one: instead of a `Location::Virtual` per kind of source,
**one variant** covers all of them — `Location::Plugin { source, path }`, where `source` is a
registered id and `path` is an opaque, slash-separated locator the source understands
(`mailcraft://inbox/42`). Every source that will ever exist fits that shape, so the enum never grows
again and no `match` in the codebase has to learn about the next one.

What that bought, concretely:

* the enum gained **one** arm in eight places, not eight arms per source kind;
* `display`/`parse` round-trip (`mailcraft://inbox/42`), and parsing accepts a plugin scheme only
  when the caller's registry names it — so a typo cannot become a source that fails mysteriously;
* **built-in schemes win**: a plugin cannot shadow `sftp`, `zip` or `ftp`, because installing a
  plugin must never change what an existing location means;
* navigation is path-like for free: `child` appends a segment, `parent` removes one, the root is
  named after the source — a tree-shaped source gets tabs, history and cursor handling without
  writing any of it;
* `as_path()` is `None`, which is the honest answer for a mail id and keeps every file operation
  from pretending otherwise.

The behaviour lives in `model::sources`: a `PanelSource` trait with three questions — *what is in
this location*, *what does opening this row mean*, *can it be read at all* — and a `SourceRegistry`
on the model. `Model::open_in` dispatches plugin locations there and hands the finished entries to
`Panel::open_with_entries`, so **`Panel` itself never learns that plugins exist**. A source that fails
produces an error in the panel, never an empty list, because "the server did not answer" and "this
folder is empty" must not look the same.

Next on this path: the source's **columns and actions** (18.2a), the **MCP-declared source with no
code** (18.2b), and the operation capability flags so `F8 Delete` is *absent* over an inbox rather
than failing at the end.

## Phase 16.37a — a remembered catalogue with per-tool trust (done)

`cargo test -p rc-core --lib mcptools` → **7 tests**, `cargo test -p rcommander --lib mcptools` →
**4**, plus a UI test that walks the three answers through the model.

The panel could connect to another application and list its tools, but it could not *remember*
anything about them: every connection started from zero, and nothing said which of a server's tools
were safe. `rc_core::mcptools` is that memory, stored in the settings so it survives a restart.

Every tool gets the three-state switch the panel owner asked for — **allow**, **ask**, **deny** — and
`ask` is the default for everything, including a brand-new tool a server added in an upgrade.

The danger estimate reads the **name and the argument schema, never the description**, because a
description is written by the server's author and may say anything. Four levels: reads, changes data,
destructive, unknown — and `unknown` is treated as carefully as destructive, never as safe.

Three rules give the catalogue its teeth, each with a test:

* **A destructive or unknown tool cannot be switched to `allow` by a click.** It needs the same typed
  confirmation a permanent file pre-approval needs, and the allowance is written to the audit log.
  Where the OS offers elevation the Phase 20 helper will be the authority; until then the typed word
  is the human's signature.
* **A tool that changes nature loses its answer.** An upgrade that adds a `recursive` flag to
  `read_file` changes the estimate, and the old `allow` is dropped back to `ask`. A renamed tool
  inherits nothing; a new tool starts at `ask`.
* **`deny` removes the tool from what the model is offered**, not merely from what it may call.

Security **zones** — loopback, the trusted overlay, client overlays, the domain and the internet,
each with its own posture — are designed in the plan as 16.36 and are the next step here: a zone says
how much the *peer* is trusted, the catalogue says what the *tool* does, and the stricter of the two
wins.

## Phase 16.4b — hunks and syntax checks in the review (done)

`cargo test -p rc-core --lib diff` → **13 tests**, `cargo test -p rc-core --lib validate` →
**5**, `cargo test -p rcommander --lib workspacereview` → **9**, plus a UI test that a broken JSON
file is refused while its hunks are still readable.

The review approved whole files, which is the wrong unit for the work: an agent that fixes a bug and
also reformats the file makes a change nobody wants to accept or reject wholesale. The diff is now
split into **hunks**, each with its own tick, and the file is assembled from the ones taken —
selecting everything reproduces the agent's copy byte for byte, selecting nothing reproduces the
original, and the tests check all three cases against each other because a merge that is *almost*
right is worse than none.

`rc_core::validate` puts a parser in front of the reader: JSON and TOML (plus `ini`/`cfg`/`conf`) are
checked in-process, and a file that fails is not pre-ticked, says why in the parser's own words, and
has none of its hunks ticked. A kind of file we cannot check returns `Unknown` and says **nothing** —
a false alarm on a valid file would train the user to ignore the warning, which is worse than not
having one. Running a compiler or a test suite is deliberately excluded: that executes code and
belongs behind its own approval.

What is left in 16.4 is a configurable checklist of approved commands (`cargo check`, a JSON Schema,
a formatter) that the review runs with progress and cancellation before showing the diff.

## Phase 16.10b / 16.4a — sending changes back, with a diff and a backup (done)

`cargo test -p rc-core --lib diff` → **7 tests**, `cargo test -p rcommander --lib workspacereview` →
**6**, plus a UI test that reviews two files and writes only the ticked one.

The workspace could prepare copies and hand them to the agent; it could not take anything back. It
can now, through the panel owner's rule: **no verified backup, no change**, and nothing written that
the user did not tick.

`rc_core::diff` is a small LCS line diff. It is honest about its limit: past a cell budget it stops
guessing and reports the file as wholly replaced, and the row says *large file* instead of pretending
to have read it. Long unchanged stretches collapse to `… n lines unchanged`, so a diff of two files
that differ in one place is three lines, not a thousand.

The review (`model::workspacereview`) is one dialog: the changed files with a tick each and their
diff beside them. Only files that changed are pre-ticked, a file that did not change is not written
at all, and a **binary** file is reported as differing and never sent back by a stray Enter.

Three safety rules, each with a test:

1. **Per-file approval.** `apply_workspace_approved` writes exactly the ticked files; a test applies
   a change to one file and checks the other is byte-identical.
2. **A stale original is refused.** If the original changed between "process with agent" and "send
   changes back", the copy is no longer a change to *that* file; overwriting the newer version would
   be the worst thing this feature could do. The row says so, the file is not ticked, and applying
   refuses — a test edits both sides and proves the human's version survives.
3. **Every write goes through the transaction layer**: `prepare` takes and *verifies* the backup
   first, then `apply` writes, then re-hashes. The backups land next to a manifest in
   `<config>/agent-workspaces/apply-<timestamp>/`, so an approved change is reversible.

Each write is recorded in the audit log with *approved in the workspace review* as its reason, and
the manifest is updated afterwards so the workspace stops claiming a difference that no longer
exists.

What is still open in 16.4: **hunk-by-hunk approval** and **running validators** (JSON/TOML parse,
`cargo check`) on the agent's output before the review appears.

## Phase 16.10a — process with the agent, on a copy (first slice, done)

`cargo test -p rc-core --lib workspace` → **7 tests**, `cargo test -p rcommander --lib
agentworkspace` → **4**, plus a UI test that runs the whole handoff.

The panel owner's idea, built: right-click a file or a folder, choose **Process with agent…**,
and the agent gets a **copy** in a workspace while the chat opens beside the files and asks what to
do. `rc_core::workspace` does the copying and the bookkeeping; `model::agentworkspace` connects it to
the app.

What makes it trustworthy is not the copying but the **manifest** (`workspace.toml`): for every file
it records the original path, the copy, the SHA-256 of the original and the size. That is what makes
"has the copy changed?" answerable without asking the agent — a test edits a copy and checks that the
original is byte-identical afterwards, which is the property the whole feature rests on.

Four decisions worth naming:

* **Copies, not the originals.** The workspace root is what the agent may see; the policy decides
  what it may reach. At the lowest privilege an agent that can only break a copy is one you can
  afford to let run.
* **One unreadable file does not cost the others.** Unreadable files are named in the transcript and
  skipped; if nothing could be copied at all, the workspace is removed and the user gets an error
  instead of an empty conversation about nothing.
* **Folders are copied as trees**, with a depth limit, because a symlink loop is a real thing in a
  file manager.
* **Discarding is the default end.** Closing the workspace deletes the copies; the originals were
  never in it. Sending changes back is Phase 16.4's review pipeline (diff, per-file approval, a
  transaction with a verified backup) and is deliberately not part of this slice — the help topic
  says so plainly.

The chat is seeded with what the agent can see and the reminder that it is a copy, so the next thing
the user does is describe the task rather than explain the setup.

## Phase 14.9 — a keyboard that follows the focused surface (done)

`cargo test -p rcommander --lib surfaces` → **7 tests**, plus **2 UI tests** (the bar changes with
the surface, and an export writes a readable file).

The F-key bar was one static table in the view layer: eight keys, always the file commands. Over the
chat that meant `F3` tried to preview a cursor row that does not exist, and there was no way to ask
the keyboard for "change the model" or "export the conversation".

`model::surfaces` now decides three things and is the only place that does: **which surface has the
focus** (editor, then viewer, then a panel showing the chat, then the file panels), **which command
each key means there**, and therefore **what the bar draws**. Four rows of twelve slots:

| Surface | `F1`…`F4` |
| --- | --- |
| files | help, re-read, preview, edit … `F12` = terminal here |
| chat | help, model picker, prompt picker, save the question as a prompt |
| editor | help, save, save a copy, reload |
| viewer | help, re-read, and the three modes, zoom, close |

Three rules keep it honest. An empty slot is **absent from the bar**, not disabled — a button that
cannot work is worse than no button. A test walks every row and checks that each command exists in
the catalogue or in the application's own list, so a renamed command cannot linger in a bar. And
`F1` is help everywhere, opening the **topic of the surface it was pressed on**: the chat, the
editor, the viewer or the shortcuts themselves.

Moving the actions into the model was the useful side effect. Editor save, save-a-copy, reload and
close, the chat's clear/stop/export/save-as-prompt, and the viewer's mode and zoom are all model
methods now, so the window's button, the function key and a headless caller share one implementation
— and the TUI frontend will get the same keyboard for free.

## Phase 14.10 — the window that never stays silent, and SSH that says why (done)

`cargo test -p rc-core --lib sound` → **3 tests**, `cargo test -p rc-core --lib expand` → **1**,
`cargo test -p rcommander --lib stage_tests` → **2**, `-p rc-remote` → **113**, plus a UI test for
the status line.

Three things came out of one evening of use.

**The model access fix was reviewed, not just accepted.** The incoming "keep cold model requests
alive" work is sound: it splits "activity" from "text" so a cold model can be *loading* without
being silent, cancels by shutting the socket (not by killing the server), and remembers the load
time per provider and model so the next cold start can give an estimate. Three things needed
tidying: `StreamEvent` had no documentation (it is public API now), the load-status probe thread
started even for providers that had already said they cannot answer *and* had no time limit, and a
deprecated `Id::new` was left in the chat window. The probe now only starts when the provider can
answer and stops after five minutes.

**SSH: the key that "did not exist".** The dialog hints at `~/.ssh/id_ed25519`, and nothing expanded
the `~` — so the key file the user was told to type was looked up as a literal directory called `~`,
and the failure looked like a *host key* problem, which made choosing "ignore" useless. `~` is now
expanded (`rc_core::drive::expand_home`, one test), a missing key is named with the path that was
actually tried, and an empty key path explains what to do instead of saying nothing.

**A connection now narrates itself.** `rc_remote::ConnectStage` (resolving → connecting → handshake
→ host key → authenticating → opening) travels through the connect job into the status line, so a
slow attempt says *authenticating* instead of showing nothing. The stage a failure stops at is the
answer to "why did it fail", and the help topic has a table for it.

**Status line and sound.** The status bar now shows the current activity with a spinner (connection
stage, transfer percentage, search, a thinking agent) above the message, and errors become
**alerts** in the warning colour that stay for twelve seconds; a finished answer is a check mark for
four. Sounds are `[sounds]` in the settings: on for errors and dropped connections, **off** for
successes, because a file manager that chirps on every copy gets muted and then misses the error.
They are the platform's own sounds (`canberra-gtk-play`/`paplay` on Linux, the system files on
macOS, a generated tone on Windows) with a fallback chain and a *Test* button; a machine that cannot
play them loses nothing, because every sound also writes to the status line.

## Phase 14.8b — the evening of small defects (done)

`cargo test -p rc-core --lib desktop` → **8 tests**, `cargo test -p rc-viewer --lib reformat` →
**3**, two model tests for the editor and the hex helpers, plus the UI suite.

The panel owner reported eight things that were wrong or missing. Each was a real defect and most
had a cause worth remembering.

1. **Enter and double-click opened the internal viewer** instead of doing what the system would do.
   A new `CommandOutcome::OpenExternally` splits "hand it to the platform" from "look at it here":
   Enter and a double-click run or open the file, `F3` stays the internal viewer. The pure half of
   the platform call lives in `rc_core::desktop` (which program, which arguments, per platform, with
   no shell string building), the impure half in `rcommander::system_open` (find the program, spawn
   it, never wait).
2. **The up and refresh buttons above a panel acted on the other panel.** They pushed a
   source-panel command without making their own panel the source. One line each: activate the
   panel the button sits in, then send the command.
3. **The editor could not save where it had no rights.** It now warns before the user types ("this
   file cannot be written"), reports the system's own error on a failed save, and offers two honest
   ways out: save a copy into the documents folder (numbered so a copy never overwrites), or ask the
   system for elevated rights (`pkexec` / UAC / `osascript`) — and say so plainly when elevation is
   not available. Binary files are refused with a reason instead of being shown as mojibake.
4. **The editor and the chat had no window controls.** `ui::workspace_window` gives both a title row
   with min / max / pin / close. Maximize and pin fill the rectangle the two panels occupy — captured
   every frame — so they follow a resize of the main window; minimize folds the window to its title
   bar without losing the buffer.
5. **The chat's bottom row was half outside the window** because the input height was subtracted
   from a guessed available height. The input row is now a bottom panel *inside* the window, so it
   keeps its own height while the transcript above scrolls.
6. **The context menu stopped at file operations.** It now offers the system's actions: open with
   (the native chooser on Windows, elsewhere a searchable list read from the desktop's `.desktop`
   files), send by e-mail, run in a terminal, open a terminal here.
7. **The hex dump could not be read.** The bytes-per-line slider changed a value nothing re-read, the
   whole dump was one label inside an unbounded scroll area (so the window grew instead of the
   content scrolling), and a row was just text. It now re-formats from its own bytes, scrolls with
   `show_rows` (so a multi-megabyte file costs the same as a small one), selects a row by click and
   shows that row as unsigned, signed, 16- and 32-bit numbers, and jumps to an offset typed as
   `0x200`, `512` or `200h`.
8. **The function keys do not follow the focused surface** — planned as Phase 14.9, with the chat's
   own row (provider, model, save prompt, export conversation) and the `Ctrl`/`Alt`/`Shift` variants
   the panel owner asked for, because the coming TUI frontend needs the same layer.

## Phase 17.0 — a small highlighter and six colour roles (done)

`cargo test -p rc-core --lib syntax` → **13 tests**, `cargo test -p rcommander --lib code_tests` →
**3**, plus a UI test that an answer's code block is drawn coloured.

Code blocks in a model answer, in a help topic and in the F3 viewer were monospaced grey text. They
are now coloured by a highlighter in `rc_core::syntax`: Rust, TOML, JSON, shell, Python,
JavaScript/TypeScript, C/C++, Go and Markdown, each with its own keyword table and its primitives
(`usize`, `string`, `rune`), plus strings with escapes, numbers, types, calls and comments.

Three properties were designed in rather than hoped for:

* **Colouring never changes the text.** Every test in the module checks that the concatenation of a
  line's spans equals the line, for all ten languages and for hostile input (unterminated strings
  and comments, tabs, Czech diacritics, triple quotes, a stray comment terminator). That property
  is what makes it safe to highlight an answer that is still streaming in.
* **The state that crosses a newline is the only state.** A block comment or a Python triple-quoted
  string continues on the next line because the highlighter carries exactly that, not because the
  caller re-reads the block.
* **No dependencies.** A regex engine would have been a large build cost for colouring a dozen
  tokens per line; the tokenizer is a single pass over `Vec<char>`.

Six theme roles (`code_keyword`, `code_string`, `code_comment`, `code_number`, `code_type`,
`code_function`) were added, so highlighting follows the theme instead of hard-coded colours. Every
shipped theme got its own six colours chosen for its character — the amber and AS/400 terminals stay
in their own hue, Solarized keeps Schoonover's accents — and the shipped-theme test now measures
each of them against that theme's background at 3:1. That test immediately failed on Solarized's
own `base01` comment colour (2.79:1), which is a real readability problem in that palette and not a
mistake in the test.

## Phase 14.7 — three text roles and your own fonts (done)

`cargo test -p rc-core --lib font` → **5 tests**, `cargo test -p rcommander --lib fonts` → **4**,
`--lib font_tests` → **3**, `--lib icon_fallback_tests` → **1**, plus a UI test.

There was one font size and no say about the face. There are now three roles — body (lists, menus,
dialogs), headings, and monospace (paths, the hex viewer, the editor, code in help) — each with its
own family and size, and each family can be any `ttf`/`otf` installed on the machine.

`rc_core::font` finds them: it walks the platform's font directories, depth-limited and with a file
budget, and turns a file name into a family (`DejaVuSansMono-Bold.ttf` → *DejaVu Sans Mono*, the
Bold not offered as a family of its own). Two things are deliberately strict. Only files that
**start** like a font are offered — a stray `.ttf` would be parsed lazily by egui and turn into a
panic on the first glyph — and a name with no recognisable family (`ab12cd.ttf`) is dropped, because
offering "Ab12cd" as a font would be a lie. `.ttc` collections are skipped: they hold several faces
and somebody would have to choose one.

The scan happens **once**, on first use: an installation that keeps the built-in fonts never walks
the font directories at all. The options page shows a live sample in all three roles, and a family
that was chosen but has since been removed from the system is reported on the page with the
built-in face still in use, instead of failing at start-up.

The subtle part was the icons. Their font is the *lowest* fallback of the built-in families, so a
custom family would have left every tool-bar symbol undrawable — and egui treats a missing glyph as
a panic. The icon font is therefore registered again as the last fallback of each custom family,
under a **unique name per family**: `add_font` ignores an insert whose name already exists, so
reusing the icon font's own name silently did nothing. A test asks egui for the family's font chain
and then for a glyph of every one of the 38 icons, which is exactly the check that fails if that
registration regresses.

## Phase 16.2a — model providers and in-app model choice (done)

`cargo test -p rc-llm` → **8 tests**, `cargo test -p rcommander --lib ai::` → **5 tests**, plus a
UI test.

New crate `rc-llm`: a small HTTP/1.1 client (plain sockets — no TLS stack, no async runtime, so
Android still builds), an `AgentProvider`-style `Provider` trait, and the **Ollama** adapter:
`/api/tags` for the model list (id, size, parameter count, capabilities) and `/api/chat` for one
question. Bodies are parsed by separate functions, so the protocol is tested without a server;
the transport is tested against an in-process fake HTTP server, and a live probe runs only when a
real Ollama answers (it never fails the suite).

Measured against the panel owner's machine: **52 models**, including `flint` (39.8B),
`ripple-preview` (64.8B, 2M context), `ornith-1.5:35b` and `nemotron-3.5-lightning:32.9B` — all
with `tools`, which is what the agent panel will need.

In the application, *Configuration ▸ AI model…* (`cm_AiModel`) lists what the provider offers with
capabilities next to each name, marks the chosen one, and lets the user **use** a model or **test**
it. Testing asks the model a trivial question on a worker thread, so a 60 GB model loading does
not freeze the window, and the answer is shown in the dialog and the status line. A fresh
installation with no model chosen takes the first tool-capable one.

## Phase 16.1b — answers rendered as Markdown (done)

`cargo test -p rcommander --lib markdown_view` → **5 tests**, plus **2 UI tests**.

A language model writes Markdown, so the chat was showing `**` and `#` instead of emphasis and
headings — the answer was correct and unpleasant to read. The block renderer that already existed
inside the help window now lives in `ui::markdown_view`: one module turns `rc_help`'s
[`Block`]s into widgets, and both the help window and the chat use it, so the two cannot drift
apart. Headings, paragraphs, lists, quotes, tables, fenced code and rules all render; inline bold,
italic and code keep their shape.

Rendering a **stream** needed two details. Parsing every line on every frame would re-parse the
whole transcript sixty times a second, so each line carries a stable `seq` and the view caches its
parsed blocks, re-parsing only while the text is still growing — keyed by identity rather than
position, because positions shift when the transcript is cleared. And because the parser never
fails (partial markup degrades to text), a half-received answer renders as it arrives: an unfinished
code fence keeps its code lines visible, which the tests check.

## Phase 16.0e — the window answers the agent's question (done)

`cargo test -p rc-agent --lib bridge` → **6 tests**, `cargo test -p rcommander --test
agent_approval` → **6 tests** (two of them drive the whole round trip).

Everything in 16.0d was reachable only for an agent running *inside* the application. A real MCP
client starts `rcommander mcp` as a subprocess, so the dialog could never appear in the window the
human is looking at — the terminal confirmer was the only path, and a client started from an IDE
had none at all.

`rc_agent::bridge` closes that gap with a **loopback TCP socket**: the window publishes a port and a
per-run token in an owner-only (`0600`) file in the runtime directory, a client connects, sends
`{token, tool, args}`, and waits. The window turns the request into the *same* approval dialog an
in-process agent gets — with a line saying that an agent is waiting, because a blocked client is
easy to overlook — and the human's answer travels back as `once` / `session` / `always` / `deny`.
The server never decides anything; it forwards, with a five-minute deadline that becomes a denial.

The transport choice is deliberate: loopback TCP works on every platform we build for without a new
dependency and without an async runtime. The token file is owner-only, so only the same user's
processes can read it; a same-user process could ask for a dialog it cannot see, which the human
still answers — the worst case is a nuisance prompt, never a silent approval. A wrong token gets
silence, not even a hint about what the port is.

`rcommander mcp` now prefers the window, falls back to the terminal, and refuses when it has
neither; the fallback is announced on stderr so nobody wonders which one is in charge. Two
integration tests run the whole round trip — the client blocks on the socket while the window
pumps its loop, opens the real dialog, answers it, and the client obeys — and both finish in a
fraction of a second because the bug they were written to catch (answering *after* the dialog had
closed, so the id was gone) failed loudly instead of hanging.

## Phase 16.0d — three answers, permanent pre-approvals and a security page (done)

`cargo test -p rcommander --lib policy` → **13 tests**, `cargo test -p rc-core --lib policy` →
**19 tests**, **2 UI tests** for the dialog and the page, plus the risk-statement key guard.

The approval dialog used to offer two buttons and a checkbox, which hid the most interesting
question: *how long* does this yes last? It now offers the three answers the panel owner asked for —
**allow now**, **allow for this session** and **allow always**, the last one being the red one.

**Allow now** is unchanged. **Allow for this session** writes an in-memory
`Policy::approved_this_session` entry next to the session grant, because an approval-worthy
operation is gated *after* the grant check: a grant alone would have been silently ignored and the
same question would have come back on the next call. The stop button clears both.

**Allow always** opens a second window that states the exact scope ("the agent may push and
upload, without asking, in every session"), says the decision is written to `settings.toml`, and
requires typing `yes` before *Confirm* is clickable. Only the exact word counts — `ano`, `yess` and
`true` are refusals — because a click can be a mis-click and a typed word cannot. The answer is
stored as `[[agent.preapproved]]` and read back by `Policy::from_settings`, so a restart remembers
it. It is deliberately bounded: the deny list still wins, and a profile that never offers an
operation (elevated work under `sandbox`) cannot pre-approve it either.

Writing the test for the session case exposed a real policy hole: `publish`, `execute` and
`network` take no path, so nothing can cover them with a path grant, and "no grant" made them a
**hard denial** — the dialog was unreachable for exactly the operations the panel owner wants to be
asked about (a push). A non-path operation without a grant now falls through to the approval gate
instead: "nobody pre-allowed it" means the human decides, not that the answer is no.

**Configuration ▸ Security** is the page that makes all of this inspectable: the profile with one
honest sentence each, which operations always ask, every stored pre-approval with its date and a
*Take it back* button, the live session approvals with *Stop everything now*, and the audit log's
hash-chain state plus its last line. The page also fixed a real bug: accepting the options dialog
never rebuilt the policy, so changing the profile had no effect until a restart.

## Phase 16.0c — an approval source outside the GUI (done)

`cargo test -p rc-agent --lib confirm` → **6 tests**, `cargo test -p rcommander --test
agent_approval` → **4 tests**, plus the flag test in the binary.

Until now the stdio server had **no** confirmer, so every destructive tool failed closed and the
Git tools it advertises (`git_commit`, `git_checkout`, `git_push`) could not be used at all. The
reason was not laziness: the obvious implementation is wrong. Standard input and output carry the
JSON-RPC protocol, so a question printed on stdout corrupts the stream and an answer read from
stdin swallows a message.

`rc_agent::confirm` therefore asks on the **terminal device** (`/dev/tty`, `CONIN$`) and answers
by these rules: only an explicit `y`/`yes`/`a`/`ano`/`ok` allows the call, everything else — an
empty line, a closed stream, a poisoned lock — is a **no**, and a process without a terminal gets
no confirmer at all, which keeps the historical fail-closed default as a deliberate choice.
`AllowAllConfirmer` exists only for `--yes`, and its name says what it does.

The `mcp` subcommand now takes `--ask` (default), `--yes`/`-y` and `--no-ask`, and the flags that
were advertised but never implemented (`--http`, `--token`) fail with an explicit message instead
of being silently ignored — an option that does nothing is worse than one that refuses.

`rcommander::agent_host::serve_streams` is the seam the tests drive: four integration tests run a
real `delete` through the real server with a fixed confirmer and check the outcome — refused means
the file is still there and the human was asked exactly once, approved means the file is gone, no
confirmer means nothing is deleted, and reading a directory asks nobody.

## Phase 16.1 — streaming answers and the agent chat (first slice, done)

`cargo test -p rc-llm` → **11 tests**, `cargo test -p rcommander --lib chat` → **6 tests**, plus
**2 UI tests**.

**Streaming.** `Provider::chat_stream` reads `/api/chat` with `"stream": true` and hands each piece
to a callback as it arrives, so the window can draw text while a large model is still generating.
The HTTP client grew a chunked-body reader, because that is how Ollama frames a stream; NDJSON
lines are parsed one at a time (`parse_stream_line`), and the final message is assembled from the
pieces the same way the non-streaming call builds it. A piece that carries only metadata (a bare
final `done`) is not a chunk. The tests drive an in-process fake server that emits the body in
several `Transfer-Encoding: chunked` writes, which is what exposed the need for the incremental
reader: the pieces arrive split (`"Hel"`, `"lo "`, `"there"`) and still come out as `"Hello there"`.

**The chat.** *Configuration ▸ Agent chat* (`cm_AiChat`) opens a conversation pane: transcript,
input line, the model in use, *New conversation* and *Stop*. The transcript **is** the request
history, so a follow-up question sees what was said before. The answer streams into the last line;
*Stop* keeps what arrived and marks it; a failure is written into the transcript and the status
line instead of vanishing. The call runs on a worker thread and the model polls a channel, so a
model that takes half a minute to load cannot freeze the UI, and the model layer stays free of
egui (the TUI frontend can use the same session).

The boundary is deliberate: the chat **cannot touch files**. Every action with side effects still
belongs to the policy gate, so a clever sentence in the transcript can never become a write
without an approval and an audit entry. `Docs/Agent chat/{en,cs}.md` says so plainly, together
with the honest limits (no tool calling in this window yet, plain-text answers, transcript only in
memory).

## Phase 16.0 / MCP — Git tools for the agent (done)

`cargo test -p rc-agent --test server_protocol` → **44 tests**, `cargo test -p rcommander --lib
git_host_tests` → **4 tests**, and the release binary was driven over stdio to confirm it.

`rc-agent` grew a `GitHost` capability (like the existing `LanguageHost`): eight tools —
`git_status`, `git_log`, `git_branches` (read-only) and `git_stage`, `git_commit`,
`git_checkout`, `git_pull`, `git_push` (destructive, confirmation required) — published only when
a front-end registers the capability. `rcommander` implements it on the shared model, and **every
mutating call goes through `Model::evaluate`**, so the agent gets the same three answers a human
would: allowed, refused with a reason, or "the user must approve this first".

Measured behaviour of the release binary (`rcommander mcp`) against a real temporary repository:

* `git_status` → `1 changed file(s) … M Modified a.txt`
* `git_branches` → `(current: master)`
* `git_log` → `ad8390a6  first  (Test)`
* `git_commit` → **refused**: "confirmation required: the destructive tool `git_commit` needs
  approval, but no approval handler is registered with this MCP server, so nothing was changed"

That last line is the point: the headless `mcp` subcommand has no approval handler, so destructive
tools fail closed instead of running unattended. A front-end that wants them (or a future
`--allow` mode) has to install a confirmer explicitly.

## Phase 16.0 — policy and safe-change foundation (engine done)

`cargo test -p rc-core --lib policy` → **12 tests**, `cargo test -p rc-core --lib transaction`
→ **7 tests**.

`rc_core::policy` is the capability decision shared by everything that can have side effects. A
request names an operation, a canonical resource, an optional destination and its origin; the
policy answers **allowed**, **denied with a reason** or **"ask the user"**.

* **Profiles** — `sandbox` (only granted roots), `user` (read anywhere the user can read, writes
  need grants) and `privileged` (everything, every privileged operation approval-gated).
* **Grants** bind operations to canonical roots with an optional expiry and a revocable id, so a
  grant can be named in the audit log and killed instantly.
* **Deny wins**, expired or revoked grants fail closed, symlinks and `..` are resolved before the
  comparison (a link out of the sandbox is refused), and the profile caps what an approval could
  unlock — a `sandbox` policy never offers to elevate.
* **Approval-worthy operations** (`execute`, `publish`, `privileged`) return `NeedsApproval`,
  never a silent allow, whatever the grants say.

`rc_core::transaction` implements the panel owner's hard rule: **no verified backup, no change.**
Prepare hashes the original, copies it into the transaction directory and **verifies the copy**
(length and SHA-256) before anything else happens; the caller's validator runs before any write;
apply writes a temporary file and renames it into place (atomic), then re-hashes the result; a
failure at any step restores every file already written and removes the ones the transaction
created. The manifest (original hash, new hash, backup path, created flag) is written as TOML, so
"restore from backup" is a real feature and a tampered backup is reported instead of pretending a
restore happened.

**16.0b — approval and audit.** `rc_core::audit` writes an append-only trail where every line
carries the hash of the previous one, so `verify()` reports the exact line where a log was edited
or shortened; `redact()` is the single place that decides how a secret looks, and an event can
never break the one-line rule (tabs and newlines are neutralised). `Policy::from_settings` builds
the policy from `[agent]` (profile, roots, deny list, approval list, with safe fallbacks so an
empty list cannot mean "no approvals").

The model wires it together: `Model::evaluate` checks the policy, writes the decision, and either
runs the request or refuses it; `Model::ask_approval` opens the dialog for approval-worthy work;
`approve_pending`/`refuse_pending` record the answer and can create a session grant;
`revoke_agent_grants()` is the stop button; `audit_state()` reports the chain. The **approval
dialog** names the origin, the operation, the canonical target, the destination, the agent's
reason and whether a verified backup makes it reversible — and says plainly when it does not
(a restart, a push, an elevated command). The human path is not policy-gated: the policy limits
the *agent's* reach, and `origin` keeps that visible in the log.

Writing this exposed a real gap: a write was only checked at its **resource**, so copying a file
*out of* the sandbox to an outside destination passed. A local destination is now a second
resource and must be covered by the same grant.

## Phase 14.6 — the window chrome follows the theme (done)

`cargo test -p rcommander --lib theme` → **12 tests**, plus a UI test.

Eleven roles were applied to the panels but the *widget styles* were left at egui's
defaults, so buttons, checkboxes, sliders and window title bars (the row with the ×) kept
a light grey background in every theme — unreadable in the dark, the AS/400 and the
Midnight Commander palettes.

`theme::visuals` now derives all four widget states from the palette: `inactive` and
`noninteractive` use `header_background` (so a button and a title bar are the same
material), `hovered` mixes that with `accent`, `active` mixes it further, text uses
`foreground`, outlines `panel_border`, and `widgets.open` — which egui paints window and
menu title bars with — is themed as well. A unit test asserts each field for the light and
the dark palette, and a UI test switches to a custom theme and checks the app palette and
the derived button/title colours.

## Phase 15.5 — cloning into a panel (done)

`cargo test -p rc-git` → **35 tests**, `cargo test -p rcommander --lib clone_tests` → **3
tests**.

`rc_git::clone_into` clones with the approved credentials and refuses an existing non-empty
target; a failed clone removes the directory it created, so nothing that looks like a
repository is left behind. *Configuration �� Clone repository…* (`cm_GitClone`) asks for the
URL, the target directory and a folder name suggested from the URL, runs the clone on a
worker thread and switches the panel to the new repository when it finishes.

## Phase 15.8d — staging and committing the selection (done)

`cargo test -p rc-git` → **33 tests**, `cargo test -p rcommander --lib stage_tests` → **3
tests**.

The engine can stage and unstage a list of paths (`stage_paths`, `unstage_paths`,
`unstage_path` via a default reset to `HEAD`), and a path that neither exists nor is tracked
is reported instead of being silently staged as a deletion.

In a repository panel the selection is the unit: *Stage selection* and *Unstage selection*
refresh the panel so the colours follow, and *Commit selection…* opens the commit dialog for
exactly those paths — the change is described as one file or `N files`, nothing else in the
tree is staged, and the message/push options are the same as for the editor flow.

Adding this exposed a colour bug: `git_bridge::status_role` decided by the `FileStatus`
alone, so a *staged* modification was painted with the warning colour. It now decides by the
side — worktree changes warn, staged changes are green, and only unstaged content wins when
both exist.

## Phase 15.3 — copying out of a revision (done)

`cargo test -p rcommander --lib extract_tests` → **2 tests**, `copy_out_tests` → **4
tests**.

`git_bridge::extract` reads a file — or a whole directory tree, recursively — out of any
revision into a staging directory, with a per-file (128 MB) and per-entry (1 GB) limit and
a depth cap. `Model::copy_from_git` then copies the result into the other panel through
the ordinary copy path, so the rename-on-collision policy and the reporting stay the same:
a free name is chosen first (`name (2)`, …), which also makes a file-versus-directory
collision safe.

Nothing is checked out and the working tree is never touched, so this is the safe way to
pull "that file from three commits ago" into the other panel.

## Phase 15.8c — fetch, pull, push and merge (done)

`cargo test -p rc-git` → **32 tests**, `cargo test -p rcommander --lib remote_tests` → **3
tests**, plus a UI test.

The engine grew `fetch` (with the credentials callback shared with push), `ahead_behind`,
`pull_fast_forward` and `merge_branch`. Both "pull" operations are deliberately
**fast-forward only**: a diverged branch, a dirty tree or a branch that is already ahead
produce a message instead of a half-merged working tree, which is the only safe default
for a file manager.

*Configuration ▸ Git remote…* shows the branch, its remote and the ahead/behind counts,
and offers **Fetch**, **Pull (fast-forward)**, **Push** and **Merge branch**. The three
network operations run on a worker thread with the credentials the user approved
(`git_push_job` became a general `GitNetJob` that reports a message), so a slow remote
never freezes the window; a pull reloads the panel afterwards.

The step also fixed a real bug the new tests exposed: a duplicated `git.pushed` key made
the TOML pack invalid, so the whole Czech language silently disappeared. `tests/i18n_keys.rs`
now asserts that no pack repeats a key.

## Phase 15.8b — switching branches from the panel (done)

`cargo test -p rcommander --lib branch_tests` → **5 tests**, plus a UI test.

*Configuration ▸ Switch branch…* (`cm_GitBranches`) opens a picker for the repository in
the active panel: every local branch with the current one marked, *Switch*, *Create and
switch*, and a *Switch anyway* checkbox that only appears when the tree is dirty. A switch
reloads the panel so the files and the branch label follow, creating a branch works the
same way, and both panels can sit on different branches.

The dirty tree is refused unless the checkbox is ticked, because losing an edit is worse
than being asked; the checkbox then uses libgit2's `safe` checkout, which keeps local
changes and reports any file it could not update.

## Phase 15.8a — edit, commit, push (done)

`cargo test -p rc-git` → **28 tests**, `cargo test -p rcommander --lib save_tests` → **7
tests**, plus a UI test that drives the whole flow.

The engine can now stage (`stage_path`, `stage_all`), commit the index (`commit_staged`,
with the author coming from the machine's Git configuration when the user allowed it) and
push a branch (`push_request` names the remote and refspec; `push` takes credentials for
one call only and falls back to the ssh agent, then to the credential helper).

The editor hooks into it: saving a file that lives in a repository calls
`Model::on_file_saved`, which — according to `[git] commit_on_save` (`ask` by default) —
either asks first, commits immediately, or does nothing. The dialog shows the file and an
editable message (template `[git] commit_message`, default `Edit {name}`), a *Push after
committing* checkbox, and both *always* and *never* can be remembered. The push runs on a
worker thread polled by the frame, so a slow remote never freezes the window.

## Phase 15.2b — Git repositories as panels (done)

`cargo test -p rcommander --lib git_bridge` → **6 tests**, plus 2 UI tests.

`Location` grew a `Git { root, rev, path }` variant: `rc_core::location` knows how to
display it (`/path/to/repo [branch:main]/src`), how to walk up and down, and how to name
it; `Location::Git` never claims to be a local path, so every existing `match` keeps
working.

`rcommander::git_bridge` turns a Git location into panel entries. The repository root
shows the working tree **plus** the virtual folders `branches`, `tags`, `commits` and
`remotes`; `branches/` lists the branches, and entering one switches the panel to that
revision's tree (`branches/main` is translated into a revision location instead of being
treated as a directory). `commits/` lists `<short id> <summary>` for the last 500 commits.

*Model ▸ Open as Git repository* (`cm_GitPanel`) converts the active panel into the
repository that contains its directory, and reports the branch in the status line and in
the path bar (`/repo  [main]`).

**Status colours** (15.6): the panel keeps a per-entry status map, and rows are tinted by
the theme role that status maps to — changed files use the warning colour, staged ones the
archive green, untracked ones the link colour and ignored ones the muted colour. Ignored
entries are asked per path (`status_should_ignore`), because libgit2's bulk walk does not
reliably visit them.

## Phase 15.2a — status and branch switching in the engine (done)

`cargo test -p rc-git` → **24 tests**.

`GitRepo::status()` reads the whole working tree with libgit2 (index *and* worktree
side, renames included) and returns a `WorkTreeStatus`: per path a `StatusEntry` with
an optional staged and an optional unstaged `FileStatus` (modified, added, deleted,
renamed, untracked, ignored, conflicted, type changed), `XY` codes in the style of
`git status --short`, a staged/modified count and a one-line summary. Ignored paths are
answered per path with `is_ignored()`, because libgit2's bulk walk only visits the
ignored files it happens to see — and the panel asks about exactly the names it draws.
`status_of()` folds a directory's children into the directory itself, so a folder with
modified content is not shown as clean.

`checkout_branch(name, allow_dirty)` and `create_branch(name)` are the first write
operations. Both refuse to touch a working tree with changes unless the caller insists
(`allow_dirty`), the forced path uses libgit2's `safe` checkout so a local edit is never
lost, and a clean tree is replaced outright so files of the other branch disappear
instead of lingering as untracked leftovers. The index is reset to the new `HEAD`
afterwards, so the switch itself never shows up as a pile of staged changes.

## Phase 15.1 — Git engine (done)

`cargo test -p rc-git` → **12 tests**, all offline, all against repositories the suite
builds itself.

`crates/rc-git` opens a repository (discovering upwards like git does, or exactly for a
`.git` directory and bare repositories) and exposes the read-only view the panels need:
`branches()`, `tags()`, `remote_branches()`, `all_refs()`, `commits(limit)`,
`head_branch()`, `head_id()`, `resolve()`, and per revision `list()`, `read_file()`,
`file_size()`, `is_dir()` and `names()`. A revision is a small `Revision` enum
(working tree, HEAD, branch, tag, commit, remote branch) with a round-tripping panel
spelling.

Safety belongs to the engine, not to its callers: paths inside a revision are
normalised and any `..` is refused, `read_file` takes a byte limit, a missing path or a
file where a directory is expected produces a message instead of an empty list, and a
bare repository explains that it has no working tree instead of silently listing
`.git`.

Backend: **`git2` with `vendored-libgit2`**, so the feature does not require a `git`
binary — which matters on Windows and is the only option on Android. The comparison
with gitoxide and with shelling out, and what would reverse the decision, is in
[`analysis/git-backend.md`](analysis/git-backend.md).

`crates/rc-git/src/fixture.rs` builds the repositories the tests use: two commits, a
branch and a tag that stay at the first commit, an ignored file, a nested directory and
a bare `file://` remote pushed from the fixture. `initial_head` is pinned to `main` so
the suite does not depend on the machine's `init.defaultBranch`.

## Phase 14.2 follow-up — additional shipped palettes (2026-11-29)

Nine additive TOML themes: High Contrast Light, Mono, Gold, Forest, Glacier,
Lavender, Sahara Night, Ocean and Ember. Existing themes/defaults unchanged.
All 23 roles explicitly defined. Independent deterministic palette calculation
checked text pairs and existing hover/pressed blends at 4.5:1 or above;
main text in high-contrast variants exceeds 7:1. Added Rust regression test
for discovery, complete roles, light/dark resolution and semantic contrast.
EN/CS help updated. Hosted CI and actual desktop visual acceptance pending
at authoring; no new native runtime verification claimed.

## Phase 14 — colour themes (done)

`cargo test -p rc-core --lib theme` → **12 tests**, `cargo test -p rcommander --lib themes`
→ **5 tests**, plus 2 UI tests.

`rc_core::theme` makes colours data. A theme file has `[meta]` (name, base, author,
version, description), a `[colors]` table with one hex value per semantic role and an
optional `[file_types]` table of mask → colour rules. Roles are inherited from the
theme named in `base`, so a theme lists only what it changes and can never end up with
accidental black-on-black; every role ends up present in the resolved palette
(`Resolved::is_complete`). Unknown role names, unparsable colours, an empty mask and a
colour used as a base are all rejected with a message that names the role and lists
the known ones.

`ThemeSet::load_dir` discovers `*.toml` exactly like `locales/` and `Docs/`, sorted by
file name so a duplicate name resolves the same way on every platform (first file wins,
the duplicate is reported), keeps the built-in light/dark palettes available so a
missing directory is not fatal, follows one level of inheritance through another theme
file, and lets a file of the same name refine a built-in without recursing.

Eight themes ship in `themes/`: **Classic Light**, **Classic Dark**, **High Contrast**,
**AS/400 Green Screen**, **Midnight Commander**, **Windows Explorer**, **Solarized
Dark** and **Amber Terminal**. A test copies the shipped directory and asserts every file parses, that every resolved
palette is complete and that the six colour pairs which decide whether the window can be
used at all stay above a 3:1 contrast ratio — which is how the Solarized theme's
`hidden` role was caught at 2.79:1 and brightened.

Tool-bar icons are tinted by the *kind* of action rather than one accent colour:
destructive commands use `warning`, creating ones `archive`, moving ones `directory`,
navigation `accent`, searching and network commands `symlink`, quiet ones `hidden`. A
test asserts the grouping and that at least four distinct roles are in use, so the bar
cannot silently collapse back to one colour.

*Configuration ▸ Options ▸ Colors* is a real editor: a theme chooser, a role grid with
a colour picker per role, a live preview of a panel (cursor row, directory, hidden and
read-only files), contrast warnings with the measured ratio, and *Save* / *Delete* /
*Reload*. The actions sit in the first row, above the scrolling parts, so they stay
reachable however long the list gets. `Palette::for_model` is now the single place where
theme data becomes egui colours, and `cm_ThemeToggle`/`cm_ThemeNext`/`cm_ThemePrevious`
cycle through whatever themes are installed. The *Themes* help topic documents the
format, the roles and the evaluation order in both languages.

## Phase 13.3 — saved sessions (done)

`cargo test -p rc-core --lib sessions` → **13 tests**, `cargo test -p rcommander --lib sessions`
→ **5 tests**, plus 2 UI tests.

`rc_core::sessions::SessionStore` keeps profiles in `sessions.toml`, one file next
to the configuration and separate from `settings.toml`. A `Session` holds host,
port, user, protocol, authentication method, key path, host-key policy, the
initial local and remote directories and the transfer flags — never a password,
which stays in the credential store. The store can add or replace by name, rename,
duplicate (`dev copy`, `dev copy 2`, …), delete, reorder, and report a free name so
an import can never overwrite an existing profile.

`parse_ssh_config`/`sessions_from_ssh_config` read an OpenSSH configuration:
`Host` may list several aliases, `HostName`, `User`, `Port` and `IdentityFile` are
used, `Key=value` and inline comments are accepted, `~` is expanded, and pattern
blocks (`Host *`, `Host 192.168.*`) are skipped because they describe defaults, not
hosts. `Include` is not followed, which is documented rather than silently
half-supported.

The connect dialog gained a *Saved sessions* section: click a session to fill the
form, *Load*, *Save* (with a name), *Delete*, and *Import ssh_config* with the path
field pre-filled with `~/.ssh/config`. The dialog's OK button now actually
connects — it reported "not wired yet" before — and it connects *in the
background*: `start_connect` spawns a worker, `poll_connect` (called from the frame
with `poll_transfers`) fills the panel when the result arrives, the status line
says *Connecting to …*, and a second attempt is refused while one runs. A dead host
therefore costs a status message instead of a frozen window; `connect_and_wait`
exists for headless callers (MCP tools and tests). Both a model test and a UI test
drive a refused connection end to end.

## Phase 8 — `rc-agent` (done)

`cargo test -p rc-agent` → **96 tests, 0 failures.** JSON-RPC 2.0 framing with
correct error codes, `initialize`/`ping`/`tools/list`/`tools/call`/resources/
logging/shutdown, 21 published tools with JSON Schemas, the destructive-tool
confirmation gate, and a client with stdio and HTTP transports plus timeouts.

Application wiring (`crates/rcommander/src/agent_host.rs`) implements
`FileManagerHost` over the model: panels, listing, navigation, selection, copy,
delete, mkdir, rename, text read/write, search, disk space, help topics and
languages, plus `LanguageHost` so `set_language` is published — **10 tests** in
that module. `rcommander mcp` serves the protocol on stdio.

Verified end to end against the release binary with a JSON-RPC probe:

| Exchange | Result |
| --- | --- |
| `initialize` | `serverInfo {rcommander, 0.1.0}`, protocol `2025-06-18`, capabilities `logging`/`resources`/`tools` |
| `tools/list` | **21 tools**, including `set_language` |
| `tools/call list_panels`, `list_directory` | real panels and directory entries |
| `tools/call delete` | refused with `-32001 confirmation required: … no approval handler is registered` |
| `tools/call help_search` | finds the *Previewer* topic from `Docs/` |
| `tools/call disk_space` | real volume numbers |
| `tools/call set_language cs` → `get_language` | switches and reports `cs`; `xx` is rejected with the available list |
| `resources/list` | **42 help resources** (`rcommander://help/<topic>/<lang>`) |
| exit | clean (code 0, no stderr) |

## Phase 9 — Application model (done)

`cargo test -p rcommander --lib` → **249 tests, 0 failures.** Navigation, cursor
keeping, selection commands, view/sort commands, dialog validation for every
dialog, command dispatch over the whole implemented `cm_*` set, transfers,
deletes, mkdir/rename/attributes/comment/multi-rename against real temp
directories, command line (`cd`, `cm_*`), quick search, archive entry, keyboard
dispatch, RTL direction handling.

## Phase 10 — egui UI (partial)

`cargo test -p rcommander --test ui_smoke` → **45 tests, 0 failures** (headless
`egui_kittest`).

Working and verified: window shell (menu bar, tool bar, two panels with tabs,
path bar, column headers, row rendering with cursor/marks/attribute colours,
command line, function-key bar, status line), keyboard shortcuts through the key
map (`Ctrl+T`/`Ctrl+W`/`Ctrl+Tab` tabs, `Ctrl+Q` quick view, `Shift+F2` compare,
`Alt+Down` history, `F7` dialog, `Tab` panel switch confirmed by UI tests), row
click cursor movement, help window, viewer window (text/hex/image), editor
window, dialog rendering for every dialog state.

Also implemented this round (all key-bindings that previously did nothing):
tab create/close/cycle, quick-view panel (`Ctrl+Q`), directory tree dialog
(`Alt+F10`/`Shift+F8`), directory history dialog (`Alt+Down`), compare
directories with marking of the differences (`Shift+F2`), mask prompt
(`Ctrl+F12`), insert-into-command-line, minimise.

Copy, move and delete can now run **in the background** (`ops_runner` worker
threads): the status bar shows aggregate progress plus the current file, *Cancel*
stops the job, and an end-to-end UI test drives F5 → dialog → OK → finished copy.

The thumbnail grid (`Ctrl+Shift+F1`) is implemented with a bounded LRU texture
cache fed by `rc-viewer`'s pixel-budgeted decoder.

**This round: polish and the reported bugs.**

* *Alternate row striping.* `row_background()` paints every second row with
  `palette.row_alternate` in every view, so long listings stay readable; the
  cursor and selection colours still win, and the thumbnail cards use the same
  helper.
* *Thumbnail cards instead of empty squares.* Each entry is drawn as a card: a
  rounded background, a thin well for the preview, a large file-type icon (or the
  decoded image), the upper-case extension and an elided caption. One colour
  decision per card keeps the icon readable on the cursor and selection
  backgrounds. Covered by a UI test and verified by rendering the screen to a PNG
  and inspecting the pixels (the cursor card's icon is white on navy, image cards
  show the decoded picture).
* *The dialog × now closes the dialog.* `show()` ignored the window's `open` flag
  and wrote the state back, so the button did nothing; it now pops the dialog and
  returns `DialogAction::Close`. UI test: click `Close window`, the dialog is gone
  and the panels accept keys again.
* *Enter confirms dialogs.* When no text field has the focus, `Enter` accepts and
  `Esc` cancels. In the passphrase dialog `Enter` in the first field moves to the
  confirmation field and the second `Enter` validates and saves, so creating a
  store never needs the mouse — UI test drives both presses.
* *Create versus unlock.* The credential dialog shows *create* wording when no
  store file exists, *unlock* when it does, and offers *start over* (delete the old
  store and begin again) when it exists.
* *Panel focus follows the mouse again.* Clicking a row, a tab, the path bar or
  the empty area of a panel now activates that panel; the row-click handler only
  moved the focus when the panel was already active (`if active { … }`), so the
  left panel stayed marked active forever and every view-mode or panel setting
  went to the wrong side. Two UI tests: click a row in the right panel, then a
  view-mode command must change the right panel only.
* *The connect dialog is ready to use.* A new connection starts as `localhost` on
  the protocol's default port (21 for FTP, 22 for SFTP, 990 for FTPS),
  `SavedConnection::with_defaults`/`default_port`/`port_is_default` hold that
  knowledge, switching the protocol moves the port only while it is still a
  default, and every field carries a placeholder hint.
* *The tool bar has icons.* Every button of the default bar (and 30 more
  commands) now draws a Font Awesome glyph in the accent colour in front of its
  caption. The icon is sized from the configured font size, so the bar stays
  proportionate; the accessible name stays the plain caption (a second
  `widget_info` call replaces the layout job's text), which keeps screen readers
  and the UI tests reading real words. A new guard test parses the bundled font
  with `read-fonts` and fails if any `Icon` glyph — or any icon named by
  `for_command` — is missing, so a Pro-only code point can never panic at paint
  time again.
* *Long dialogs scroll instead of overflowing.* The dialog body is wrapped in a
  scroll area bounded by the window height, so a dialog with many fields (connect,
  options) can never push its OK button off the screen; the session list has its
  own bounded scroller for the same reason.
* *The "Dangerous" options page* (`reset.rs`, `OptionsTab::Dangerous`) collects the
  factory resets: settings, tabs/history/hotlist, trusted host keys, saved
  credentials, or everything including the session. Each button arms a
  confirmation first — one click deletes nothing — and the model reports what was
  actually removed. The resets honour `Model::config_dir_override`, so the tests
  never touch the real profile. Documented in *Configuration* help topic.

**Search and synchronisation are now functional** (they were dialogs whose action
buttons did nothing): search runs on a worker thread with live results, *Stop*, and
click-to-navigate; *Compare* + *Synchronize* work on the paths in the dialog with
dry-run, ignore-dates and newer-wins semantics.

**The button bar is configurable**: `[button_bar] buttons` in the settings file is
rendered by the tool bar, and *Configuration ▸ Button Bar* edits it (add, edit,
delete, reorder) with validation against the real command catalogue.

Drag & drop works: files dragged from another application onto a panel are copied
into that panel's directory (the panel under the pointer wins, both panels missing
falls back to the focused one) and colliding names are renamed instead of
overwritten — 3 model tests plus a unit test for the target resolution.

**Custom columns and view modes are editable**: `[[display.columns]]` drives both
the header and the rows of the full view (add, remove, reorder, width), and named
view modes bundle kind + columns + sort + mask and are applied from the *Show*
menu — rendered by a dedicated dialog with tests.

**The background transfer manager window** lists every running job with its own
progress and cancel button (plus cancel-all).

**The file utilities from the reference *Files* menu are implemented**: split and
combine (`crates/rc-core/src/split.rs`), checksums with verification
(`checksum.rs`), compare by content (`compare.rs`) and the duplicate finder
(`dupes.rs`), each with a dialog, model action and tests. Documented in the new
*File utilities* help topic.

Encoding (MIME/UUE/XXE, `encode.rs`), saved selections (file and in-memory) and the
branch view (`branch.rs`, a flat listing of the whole subtree) complete the
command set of the reference *Files*, *Mark* and *Commands* menus.

Remaining simplifications: the thumbnail view has no per-file cache controls or
zoom slider, the
in-panel directory tree is a dialog, the search results table lives inside the
dialog, and the reference product's Windows DLL plugin interfaces (WCX/WLX/WDX/WFX)
are not reimplemented — a cross-platform plugin format would be a separate design.

## Phase 11 — Platforms (partial)

| Target | State |
| --- | --- |
| Linux x86_64 | **verified** — `cargo build --release` succeeds, the application starts, renders a 1100×700 window, lists directories and stays healthy (checked on a live X display) |
| Windows x86_64 | **links** — after installing mingw-w64, `cargo build --release --target x86_64-pc-windows-gnu -p rcommander` produces a 15.8 MB PE32+ executable and `objdump -p` reports `Subsystem 2 (Windows GUI)`, so no console window opens. The earlier `cargo check` had already found and fixed two `cfg(windows)` defects (unsafe `extern` blocks, home-directory lookup) |
| Android aarch64 | **compile-checked** — `cargo check --target aarch64-linux-android -p rcommander` passes with `eframe`'s NativeActivity backend; the desktop-only clipboard/opener dependencies were removed so the target is clean. Producing an APK needs the Android SDK + NDK and `cargo-apk` (`android/README.md`) |


## Command coverage against the reference catalogue

The extracted catalogue has 594 internal commands. The application handles a
command either by its own name or through a family rule:

| Rule | Commands covered |
| --- | --- |
| exact command arms in `Model::execute` | 119 |
| `cm_Left…`/`cm_Right…` variants of an implemented `cm_Src…` command (panel-targeted, activating) | +40 |
| numbered families `cm_ActivateTab<n>`, `cm_SortByCol<n>`, `cm_ViewMode<n>` (also with `Src`/`Trg`/`Left`/`Right` prefixes) | +93 |
| **total handled of 594** | **252 (42 %)** |

<details>
<summary>What the remaining 342 commands are, and why they are not implemented</summary>

| Section | Unhandled | Reason |
| --- | --- | --- |
| custom column views | 49 | the reference uses numbered, separately configured column sets; RCommander has one configurable column list plus named view modes, so these identifiers collapse into `cm_ViewMode<n>` |
| mark / clipboard | 46 | numbered mark variants and further clipboard formats; the main commands (`cm_CopyNamesToClip`, `cm_CopyFullNamesToClip`, `cm_CopySrcPathToClip`, `cm_CopyTrgPathToClip`, details variants) are implemented |
| view / configuration / navigation / tabs | ~128 | numbered toolbars, per-view-mode visibility presets, `cm_*Config` pages that the options dialog covers as tabs, and tab numbering beyond the implemented families |
| network, parallel port, security | 15 | Windows-specific: drive mapping (`WNetAddConnection`), direct cable connection, NTFS ACL editing — a cross-platform reimplementation would need a different model, documented as unsupported |
| print | 2 | no cross-platform print subsystem is wired |
| user menu | 10 | local `usercmd.ini` menus are a separate feature and are not implemented |
| plugin registries | — | the reference product's WCX/WLX/WDX/WFX DLL interfaces cannot work off Windows; a new plugin format would be a separate design |

</details>

## Phase 12 — Verification (done for the implemented scope)

- The latest **reported** `cargo test --workspace` run is **1,273 tests,
  0 failures**; this documentation edit did **not** rerun tests. Previously
  listed per-crate figures were from inconsistent snapshots and claimed a
  conflicting **1,229 total**. Do not infer a corrected sum from them.
  **Next verification:** run the full workspace suite and capture unit,
  integration and doctest counts from the **same run**, with optional live SFTP
  tests reported separately, before publishing a new breakdown.
- `cargo clippy --workspace --all-targets`: **0 warnings** on a fresh build of
  every crate.
- `cargo fmt --all --check`: clean.
- Note on the environment: the working copy on this machine lives on a mount that
  developed I/O errors (unreadable objects in `.git/objects` and in
  `target/debug/incremental`, which makes `rustc` die with SIGBUS). The numbers above
  were produced from a fresh clone with `CARGO_TARGET_DIR=/tmp/rc-target`, and the work was
  committed and pushed from that clone. `paths::data_roots()` now also falls back to the
  compile-time crate directory, so the tests find `locales/` and `Docs/` from any target
  directory.
- `cargo build --release -p rcommander`: succeeds; the binary starts on a live X
  display, renders an 1100×700 window and writes nothing to stderr.
- `cargo check --target x86_64-pc-windows-gnu --workspace` and
  `cargo check --target aarch64-linux-android -p rcommander`: clean.
- MCP server, verified against the release binary with a JSON-RPC probe:
  `initialize` → 21 tools, `list_directory` on a real path, `help_read` returning
  the Czech *File utilities* page, and **44 help resources**; clean exit.
- No proprietary artifact is committed: `work/` (extracted binaries, Ghidra
  project, decompiled output) is git-ignored.

---

## Current gaps and baseline reconciliation (2026-11-27)

Earlier detailed sections record historical evidence. This list supersedes
their stale next-step notes; source presence alone is not end-to-end proof.

| Remaining gap / verification task | Plan reference |
| --- | --- |
| Missing-secret SFTP prompt, FTP queue/cancel/progress, Git credential/live checks | 7, 13, 15 |
| Inline tree, search, thumbnails and context menu target/native actions | 10/10.10 |
| Same-revision full tests, Clippy/format, actual Android APK | 11/12 |
| Surface F-keys and modifier row implemented; complete menu parity/cheat sheet | 14.9; 211be5f, eddb0d8 |
| Advanced theme effects and performance | 14.8 |
| Policy engine exists; ensure every tool/plugin/runtime uses it; zones and public egress | 16.0/16.11/16.35–37, 37.1 |
| Chat/providers/reviewed copies implemented; model-originated MCP calls, command checklist, remaining pane/translation/developer workflows | 16.1–15, 16.31–32 |
| Prompt catalogue/editor/pins implemented; edit diff, workload contracts/runtime/team coordination | 16.16–21, 16.27–30, 16.33 |
| Markdown export/import implemented (622b949); durable SQLite sessions/lifecycle/restore planned (cae8d68/5f8388c docs only) | 16.34, 25, 32.2 |
| Shared highlighter/Markdown recorded; annotations/script review, PDF/Office, binary ranges remaining | 17.0–17.6, 18.6 |
| Universal location, manifest command/MCP sources and manager implemented; remaining row verbs, renderer, executable isolation, staged installer, agent catalogue/calls | 18.2a/b, 18.3–5, 18.7, 27 |
| Craft model integration not yet demonstrated; configured MCP source is not model tool calling | 16.32, 18.5, 27.5 |
| MCP HTTP server flag historically unwired; verify/remove or implement securely, separately from HTTP client | 8, stage B |
| SSH/PowerShell, WSL, privileged helper, host diagnostics, VM/visual lab | 19–22, 28, 33 |
| Directory, backup, network, database, developer and browser workbenches | 23, 29–30, 34–36 |
| Research, private knowledge, workflows, external runtime, creative and Commons | 24–27, 31–32, 37, 16.22–30 |

**Verified Windows baseline:** [build #6](https://github.com/afrowaveltd/RCommander/actions/runs/45960374534)
on [67e8570](https://github.com/afrowaveltd/RCommander/commit/67e8570ca2bca4dd51fac33cbc8ed7d90347a4b1)
completed successfully: targeted drive/chat/plugin/prompt/LLM regression
tests, MSVC release, packaging, artifact upload and prerelease.
[Windows test release #6](https://github.com/afrowaveltd/RCommander/releases/tag/windows-test-6)
contains RCommander-Windows-x64.zip (8,762,178 bytes). Build #5 failed the
duplicate-ID test on case-insensitive Windows; #6 uses distinct parents
and the same duplicate validation path. No fresh Linux, actual desktop
or Android verification is inferred.

## Phases 25–28 — planned extensions (2026-11-27)

No implementation or test claims yet. Phase 25 consolidates workspace restore
and existing session/checkpoint plans; Phase 26 uses the documented upstream
DeepSeek Harness SDK (revision 4b399c3, source links and limitations in the
plan), with internal and external runtime interfaces kept separate.
Phase 27 extends existing plugin contracts and catalogue rather than
duplicating them; Phase 28 reuses scoped remote management and adds a
virtualization category plus guest/host isolation. Runtime, USB and
hypervisor behavior require real integration tests before claiming support.

## Runtime lifecycle and resource custodians — planned (2026-11-27)

Source inspection at 5ec11f3 (not a new test run): rc-core has no GUI
dependency; rcommander exposes headless Model and stdio MCP builds that
model without a window. However RCommanderApp owns the model, its UI tick
polls chat, and current chat/transfer workers use in-memory channels and
thread handles. The application crate still depends on egui/eframe.
Independent persistent runtime and TUI are not implemented. See
[core manifest](crates/rc-core/Cargo.toml),
[application manifest](crates/rcommander/Cargo.toml),
[entry point](crates/rcommander/src/main.rs),
[GUI tick](crates/rcommander/src/ui/app.rs),
[chat jobs](crates/rcommander/src/model/chat.rs) and
[transfer runner](crates/rcommander/src/ops_runner.rs).

New 16.0f–h: authenticated caller/role/scope, typed denial and permitted
resolution, resource custodians and correlated delegation, stop/revoke.
New 25.5–10: headless runtime and authenticated client boundary, SQLite
durable task/step/attempt ledger and meeting rooms, safe-point draining,
effect intent/receipt/reconciliation, optional background/tray and restart,
integrated acceptance. Define early in B, deliver in D before external
runtimes/teams. Normal hibernation requires settled verified units;
abrupt interruption is recovery-required, never a fictitious Done.
Owner requires immediate durable commit of every operational transition,
receipt and completed unit (25.6–8), not periodic batched checkpoints.
SQLite WAL/FULL or verified equivalent, artifact flush and commit-before-
dependent-dispatch, crash-boundary and failed-commit tests are specified;
physical power-loss durability depends on supported storage flush semantics.
SMTP acceptance and local receipt cannot be assumed atomic; queryable
external evidence/idempotency or explicit blocked recovery is required.
Owner also requires visible, responsive shutdown/hibernate progress
(25.7/25.9/25.10): real runtime lifecycle events, current unit and wait
reason, durable-save phase, approximately one-second confirmed completion
notice, then close. Failure/stall and explicit forced-stop paths remain
distinct from successful shutdown; GUI, TUI and CLI share event semantics.
No source changes or new runtime tests in this documentation update.

## Phases 29–36 — planned workbench extensions (2026-11-27)

All are planned, not implemented or tested. They extend existing engines
rather than duplicate them: network/backup diagnostics (21), browser and
toolchain acceptance (26), local retrieval (17/25), reusable workflows
(16/25), graphical sessions (19/28), directory categories and typed
provisioning templates (16/18/27). Read-only slices and fixtures first;
actual OS, server and tool compatibility must be verified. The owner's
Standard User / James Cooper example is a template test, not an actual
directory mutation or a grant of privileges.

## Phase 10.11 — practical UI feedback (2026-11-27)

Shared action catalogue, top-level Agent/Git menus, localized default toolbar
captions, personal layout save/reset/restore, local directory/function shortcuts
and right-click edit/remove submitted along with Linux labelled drive filtering
and lightweight inline numeric powers. Regression fixtures and Windows/Linux CI added.
Verification pending; do not mark done until
CI and real platform smoke tests. Unlabelled Linux mounts remain accessible
through ordinary path navigation; full TeX is not claimed.

## Handoff — wallet hardening and baseline documentation (2026-11-27)

- [Windows #7](https://github.com/afrowaveltd/RCommander/actions/runs/45974063106)
  succeeded at `351baeaa`; [Linux UI #1](https://github.com/afrowaveltd/RCommander/actions/runs/45974295709)
  succeeded at `482618a`. These are targeted suites, not full current verification.
- Commit [75889f7](https://github.com/afrowaveltd/RCommander/commit/75889f76045858e14d65aed5c3ad957de9f92a16)
  redacts MemoryStore Debug and invalid TOML diagnostics, and checks every
  Windows regression exit code. Windows [#8](https://github.com/afrowaveltd/RCommander/actions/runs/45986044750)
  was in progress when this handoff was written. It does not include subsequent changes.
- 13.4a **implemented in source, verification pending**: encrypted vault save now
  uses a same-directory private temporary file, writes and syncs ciphertext,
  then replaces the destination. Failed encryption or publication keeps the
  dirty state; regressions cover preserving the previous vault and cleaning up
  a failed replacement. The envelope is unchanged. Windows uses inherited ACLs;
  no directory fsync/power-loss guarantee or full memory zeroization is claimed.
  No Rust toolchain available in the editing environment; run
  `cargo test --locked -p rc-core --lib secrets::tests`, `cargo fmt --all --check`
  and the platform CI on the new revision. Do not mark 13.4a done until verified.
  Dedicated [Wallet regressions](.github/workflows/wallet-regressions.yml)
  runs the rc-core secret tests on Linux and Windows without building the GUI;
  inspect the exact workflow revision and record results after completion.
- README updated against source, documented features and historical CI evidence.
- 5.5–5.6 [issue #1](https://github.com/afrowaveltd/RCommander/issues/1) and
  16.0i [issue #2](https://github.com/afrowaveltd/RCommander/issues/2) now have
  stable plan references. They remain pending; do not infer implementation from
  the issue specifications. Reuse existing policy/secret abstractions.
- Next: verify 13.4a; continue stage A missing-secret SFTP prompt and UI checks,
  then stage B typed authorization/custodian contracts. Independently ready
  archive capability work can proceed without blocking normal file management.

## Handoff — remote authentication first slice (2026-11-27)

- 13.4a wallet regression workflow [#1](https://github.com/afrowaveltd/RCommander/actions/runs/45987193963)
  completed successfully on both Ubuntu and Windows at `d233199`. This covers
  the wallet library, not a new full app build or power-loss/zeroization guarantees.
- 7/13 missing-password path **partial, source implemented, verification pending**:
  connection_spec no longer drops a typed password; the common start path resolves
  the exact stored account only when a manual password is absent and password
  authentication is selected. Unknown protocols refused before lookup. Explicit
  remember consent defaults off and applies only to newly typed passwords after
  successful connection. Missing credentials stop before network access, the
  prefilled dialog displays its status, and key-file passphrases have their own
  masked field. EN/CS docs and strings updated.
- Tests added in model::sessions::tests; Linux UI regression workflow now runs
  them. Run `cargo test --locked -p rcommander --lib model::sessions::tests`,
  `cargo test --locked -p rcommander --lib a_saved_connection_maps_to_a_connection_spec`
  and `cargo fmt --all --check`. No local compilation available to this editor.
- Remaining: real SFTP password/key/agent and save/no-save smoke tests on both
  desktops; dedicated password-only prompt or wallet unlock flow, retry after
  rejected authentication, key-passphrase storage keyed to the key identity,
  headless connect outcome, cancellation and typed error propagation.
  Do not mark Phase 7 or 13 complete yet.

## Handoff — Brainstorm, room memory and delegation (2026-12-10)

Planning only: [owner extension](Docs/Brainstorm-RoomMemory-Delegation-2026-12-10.md) records shared SQLite room state, indexed references, group knowledge, role prompts, one session consent and later RED/RED+/GOD and use-only wallet/elevation. No runtime changes or tests claimed. Integrate with Phase 16/25/31 and PR #78 after current work; first tool-free room slice is independent of elevated execution. Current implementation evidence below is unchanged.

## Handoff — collective collaboration / group chat (2026-11-27)

Planned only. The owner approved group chat with multiple logical agents and
the shared Collective Collaboration Principles prompt (critical, fair review,
evidence over agreement, better solutions over ownership of ideas). The
specification is in Phase 16.27–16.30 and cross-referenced by 25.6/25.10:
discussion, independent review and collaborative task modes; bounded
moderation, human intervention, dissent preservation, sequential same-model
roles, per-destination disclosure, Task Scope and broker enforcement.
No new top-level phase, no implementation or test claims. The existing
dependency order and stage A/B work are unchanged. Implement the prompt as
a versioned shared fragment and test coordination with mock providers before
live model acceptance; do not give room messages or supervisor votes authority.

## Handoff — connection completion and panel replacement (2026-11-27)

- [Linux UI regression #2](https://github.com/afrowaveltd/RCommander/actions/runs/45988099299)
  passed on `cac4b5c` (previous remote authentication slice). Windows
  [portable #8](https://github.com/afrowaveltd/RCommander/actions/runs/45986044750)
  succeeded on `75889f7`; it predates the subsequent wallet and remote changes.
- Stage A / 7, 13: source fixes separate progress from the terminal result
  of the current connection attempt. Headless wait no longer treats a stage,
  old remote session or stale error as the new outcome. Timeout discards the
  pending receiver and reports a localized failure. This does not interrupt
  an already blocking socket operation; the worker may finish in isolation.
- Initial directory listing is required before publishing a replacement
  remote session/panel, preserving the previous panel on failed listing and
  eliminating the duplicate model-level CWD. Tests cover progress vs result,
  timeout/late events, failure preserving a remote session and a local panel.
  Run `cargo test --locked -p rcommander --lib model::sessions::tests`
  and `cargo test --locked -p rcommander --lib model::remote::tests`.
  Linux CI includes both; verification of this revision pending.
- Still open: move initial listing fully off the UI thread, reconcile engine
  initial-directory handling (relative paths/home), navigation failure rollback,
  typed authentication errors/retry and real SFTP/FTP smoke tests. Do not mark
  Phase 7 or 13 complete. No local compilation in this editing environment.

## Handoff — F3/F4 workspace placement (2026-11-27)

Owner requests MC-like full workspace default, left/right docking, optional
floating and a terminal in the other pane. Source slice: shared document
placement and embedded rendering for one viewer and one editor, localized
controls, focused panel surface routing, F4 GUI dispatch, unsaved replacement
guard and explicit discard on GUI close. Existing floating child windows
retained; not a separate OS window. Added model/UI tests. Linux regression
[#3](https://github.com/afrowaveltd/RCommander/actions/runs/45990804788)
passed on previous revision d1b03a1; new changes await compilation and GUI
smoke tests. Verify F3/F4, F-key bar, keyboard focus, dock switching, dirty
buffer close/save/reload, resize and Windows/Linux. Terminal pane is planned
under Phase 19 (real PTY/ConPTY/SSH); no implementation claim. Document Escape/F10 preserves dirty buffers and offers explicit discard;
read-only preview text uses selectable borrowed text rather than a disabled
widget. Persistent placement preference and separate native viewport are
follow-ups. Keep
main authoritative for the other developer.

## Handoff — document pane layout regression (2026-11-27)

Linux UI runs [#4](https://github.com/afrowaveltd/RCommander/actions/runs/45993221961)
and [#5](https://github.com/afrowaveltd/RCommander/actions/runs/45993302811)
failed. The #5 log verifies compilation and 46 passing targeted tests
(14 drive, 1 settings, 2 Markdown, 10 sessions, 10 remote, 9 surfaces);
the dual-document GUI test failed at Harness::run, with repeated repaint
requests from both scroll areas. Subsequent test commands did not run.
This is not a passing GUI acceptance result.

Corrective source slice: reserve fixed, clipped rectangles for docked
panes (stable per-side IDs, actual inter-item spacing); bound document
scroll areas and avoid infinite editor/viewer desired width. Keep the
existing settle assertion rather than increasing the harness limit.
Extend the two-pane smoke test with a resize and both control rows;
add F3/F4 keyboard dispatch coverage. Remove deprecated viewer ID API.
New revision requires CI verification; no local Rust toolchain here.
If repaint persists, investigate egui scroll layout rather than masking
the failure. Windows real GUI acceptance still pending. Terminal is
unchanged, planned in Phase 19.

## Handoff — green document regression and credential diagnostics (2026-11-27)

- Linux UI [#6](https://github.com/afrowaveltd/RCommander/actions/runs/46002635402)
  passed at `c90225a`, including both document smoke tests, resize and F3/F4
  dispatch. Prior repaint failure is no longer reproduced in that fixture.
  Real desktop resizing, clipboard and Windows parity remain acceptance work.
- The log reported 11 distinct unused workspace dependency declarations
  (repeated by Cargo) and checkout v4's Node 20 deprecation. Removed only
  unused entries from the root manifest after checking all member manifests;
  actual crate dependencies and Cargo.lock are unchanged. Updated checkout
  to v5 (action metadata specifies Node 24) in all three workflows.
- Stage A/B, 13.4a: custom Debug for SavedConnection, ConnectionSpec and
  AuthMethod redacts login passwords and private-key passphrases even when
  formatted independently or via an enclosing Debug. Tests cover compact
  and pretty formatting and verify original secret values remain usable.
  This is a diagnostic boundary, not zeroization, a credential broker,
  redaction of arbitrary user-provided strings or proof that all logging
  paths are safe. Existing serialization and wire behavior unchanged.
- Linux workflow runs core redaction and remote spec tests; Windows portable
  workflow now includes those plus sessions, remote panels, surfaces and both
  document smoke tests. Its update triggers a fresh portable build on main.
  New revision verification pending. No local toolchain available here.

## Handoff — canonical remote account identity (2026-11-27)

Linux UI [#7](https://github.com/afrowaveltd/RCommander/actions/runs/46004454434)
and [wallet regressions](https://github.com/afrowaveltd/RCommander/actions/runs/46004454517)
passed on `2498d66`. Linux log contains no Cargo or Actions warning lines.
The portable Windows build for that revision was still running when checked.

Stage A / Phase 7 and 13.4a: profiles, wire protocol and credential lookup
now share supported canonical protocol names and default ports. FTP and
explicit FTPS use 21, SFTP uses 22; explicit nonzero ports, including 990
for implicit FTPS, are preserved. Unknown labels remain separate from FTP
credential keys and the model still rejects them before connecting. The
legacy low-level from_saved fallback is unchanged. Supported aliases resolve
to the same account; FTP/FTPS and different ports remain separate. No
automatic migration or fallback to a different old credential key: affected
users can re-enter and remember the secret. FTPS feature availability and
real remote server acceptance are unchanged. Updated EN/CS help and tests
across rc-core, rc-remote and the application model. Linux CI includes the
new tests; the current Windows build predates these changes. New revision
not yet verified, no local toolchain available.

## Handoff — policy destination checks and plugin ticket contract (2026-11-27)

Linux UI [#8](https://github.com/afrowaveltd/RCommander/actions/runs/46005165286)
passed at `46bb86f` (canonical remote accounts). Stage B first hardening:
the existing policy deny list previously checked the source but not the
canonical local destination before pre-approvals. Both endpoints now get the
same deny check before grant, session or permanent approval. Tests exercise
normal, session and permanent approvals, allowed sibling paths, and Unix
symlink alias to a protected destination with a missing leaf. Linux CI now
runs the complete core policy test module. Verification of this revision
pending; no local Rust toolchain in this editing environment.

This fixes a specific check, not a complete sandbox. Remaining: canonical
path races, dangling links, recursive ancestor operations, explicit protected
vault/config resources in every entry point, broad legacy approvals, typed
caller/target contracts and remote destination policy. Do not expose this
legacy policy as a sufficient isolation boundary for generated plugins.
Added the owner-approved plugin ticket design and Afrowave server maintenance
acceptance scenario to the existing Phase 16.0f–i section. Plugin Developer,
WebView isolation, credential adapter and actual maintenance automation remain
planned, no servers contacted or changed.

## Handoff — preauthorized emergency maintenance (2026-11-27)

Owner clarified that critical security patches must not wait for an
interactive approval when the owner is unavailable. The existing server
maintenance scenario now distinguishes standing per-host mandates from
one-off approvals. Emergency tickets may permit verified applicable
security patches immediately, with source verification, scoped elevation,
transaction and health checks, separate reboot policy, notification and
durable headless execution requirements. A model cannot self-authorize an
emergency. Added acceptance scenarios; thresholds and actual host policies
remain configurable and have not been set on real infrastructure.
Documentation-only change; no implementation, server connection, patch
installation or new test execution in this slice.

## Handoff — model catalogue foundation (2026-11-27)

Owner requested capability-based downscaling, relative price 0–5, token
allowances and a local-first interactive routing/fallback wizard. Added
`rc_core::model_catalog` and optional `Agent.model_catalog` settings:
model/connection IDs, enabled/local flags, price class, context/output
limits, capabilities/specialties, shared quota references, ordered per-task
preferences and wait/fallback/ask metadata. Structural validation rejects
invalid prices/context, zero quotas, duplicate identities and dangling
references. Four offline tests cover TOML round-trip, legacy defaults and
validation; Linux CI includes the module. No new dependencies. This is
metadata only: existing single-model behavior unchanged; no live routing,
provider connection registry, real quota ledger, capability verification,
reset scheduling or settings wizard yet. The plan specifies those steps,
privacy/egress checks and deterministic automation before AI. CI pending;
no local Rust toolchain.

## Handoff — provider rate-limit evidence and equivalent bindings (2026-11-27)

Catalogue CI [passed](https://github.com/afrowaveltd/RCommander/actions/runs/46009468301)
at `027a572`. Extended catalogue metadata with an owner-verified equivalence
group and temporary fallback preferences (prefer equivalent, token ceiling,
return to primary). Added typed HTTP ProviderNotice for failed chat requests,
including status, numeric Retry-After and bounded untrusted body evidence.
Non-streaming and streaming HTTP failures preserve 429 evidence without
forwarding it as assistant text or displaying it in Debug/Display. Streaming
samples non-chunked error bodies only; HTTP-date, chunked error bodies and
provider-specific text-to-reset interpretation remain to implement. Existing
HTTP 200 JSON error path and UI string conversion are not yet integrated
with typed scheduler events. Two fake HTTP tests plus catalogue round-trip
extension, wired into Linux CI. No new dependencies. No live provider calls,
actual fallback, token ledger, reset scheduler or automatic switching;
no local toolchain, new CI pending. Plan specifies explicit authorization,
local interpretation with validation, checkpoints and cost-conserving fallback.

## Handoff — token quota ledger and admission control (2026-11-27)

Two new headless modules in `rc-core`, plus the first full local quality
evidence this repository has had (a Rust toolchain is now available on the
development machine, which the previous handoffs did not have).

- `rc_core::quota` — the durable token ledger Phase 16.20 asked for. A request
  reserves *estimated input plus maximum output* before dispatch, so two
  concurrent jobs cannot spend one allowance. `settle` reconciles reported
  usage and charges the whole reservation when the provider reports nothing;
  `release` only succeeds for a request that was never dispatched. A crash
  leaves reservations behind, and `reconcile_orphans` charges the ones whose
  dispatch intent was recorded and releases the ones that never left, once each
  — running it twice charges nothing extra. Windows are rolling (hour/day/week,
  thirty-day rolling month), calendar (UTC, weeks from Monday) or
  provider-defined; a provider-defined window whose reset was never observed
  reports *unknown*, and unknown is refused rather than treated as unlimited.
  Provider answers are stored as per-scope waits: a numeric `Retry-After` is a
  delay, a 429 without one blocks only for a documented back-off constant, a
  later wait never shortens an earlier one, and no provider text is parsed.
  The file is written atomically (temp file, flush, sync, rename) with a version
  field, so a newer file is refused instead of guessed at; history older than a
  rolled window is pruned, except for provider-owned windows, where pruning
  would hand an allowance back.
- `rc_core::admission` — the pure admit/refuse verdict in the order a person
  would ask: unknown or disabled model, missing capability, remote data without
  the owner's egress authorization, context window smaller than prompt plus
  output reserve, model/quota wait, known allowance smaller than the
  reservation, unknown allowance. It returns a `Grant` with the connection,
  provider model name, tokens to reserve and the earliest known rollover, or a
  `Refusal` whose message names the limit. It reserves nothing and calls
  nothing, so a refusal costs no provider request; `explain_skips` gives a
  router the "why not this candidate" list without duplicating the logic.

Also in this slice: the stale UI regression
`connecting_runs_in_the_background_and_reports_the_failure` failed at
`df7dbe9` (the credential gate added in `46bb86f`/`cac4b5c` made the connect
dialog stay open, and the test still expected the dialog to close); it now
types a password, keeps its original intent (background attempt plus failure
reported in the window), and is registered in the Linux workflow. Four
pre-existing Clippy warnings (`drive.rs`, `ui/app.rs`, `ui/workspace_window.rs`,
`ui_smoke.rs`) were fixed, so the workspace is warning-free again.

Evidence, Linux 2026-11-27 at this revision:

```bash
cargo test --workspace --all-targets          # 1687 passed, 0 failed, 2 ignored
cargo clippy --workspace --all-targets        # no warnings
cargo fmt --all --check                       # clean
cargo build --release --workspace             # green
cargo test --locked -p rc-core --lib quota::tests       # 23 passed
cargo test --locked -p rc-core --lib admission::tests   # 9 passed
```

No new dependencies, no network, no live provider call, and no UI wiring yet:
nothing in the app creates a ledger or calls `admit`, the legacy
single-model path is unchanged, and `connection_id` still resolves to no
dialable connection. Provider-reported counters, non-UTC provider time zones,
`HTTP-date` retry headers, chunked error bodies and the deterministic router
and localized wizard remain open. CI for this revision is not yet run; the
workflow gained the two new module paths and the fixed regression.

## Handoff — provider connections, discovery provenance and resolution (2026-11-27)

Fourth slice of Phase 16.20, and the first one that fills the gap the previous
handoff named: a catalogue `connection_id` now resolves to something a
transport can actually dial.

- `rc_core::providers` holds `ProviderConnection` — a stable id, the provider
  kind, a base URL and an optional owner account label, never a secret — plus
  `resolve`, which turns a catalogue model into the connection, the trimmed base
  URL, the provider-side model name, its locality and its quota ids, or refuses
  with the reason (unknown model, unknown connection, switched-off model or
  connection, unusable base URL). `ModelCatalog::with_legacy_connection`
  migrates the installation's single `provider_kind`/`provider_url` pair into
  one connection named `default`, and refuses a kind with no adapter.
- Base URLs are validated before they can be stored: `https` is refused with
  "the remote provider client is not built yet", credentials embedded in a URL
  are refused ("use the credential wallet"), so are query strings, fragments,
  whitespace, port 0, incomplete IPv6 literals and padded ids. The host is a
  hint only: `looks_local()` recognises loopback so a first-run wizard can
  pre-select "this machine", but locality stays the owner's decision and is
  never written from an address.
- `observe` records discovery. A new model arrives **switched off**, with
  `local = false`, no price class and no quotas; an existing model only has its
  `ObservedMetadata` refreshed (timestamp, advertised capabilities, verbatim
  unmapped names, parameters, size). Owner fields — enabled, local, price,
  quotas, equivalence group, routes — are never touched, a model the provider
  stops listing is reported as `missing` instead of deleted, and a second run
  with the same answer changes nothing. `ModelProfile::effective_capabilities`
  unions the owner's set with the advertised one, and admission now uses it:
  a provider's statement about its own interface may satisfy a workload, while
  price, locality and quota remain owner-only.
- Catalogue validation grew with the registry: duplicate connection ids,
  invalid base URLs and — once a registry exists — models pointing at a
  connection that is not there. An installation that has not migrated declares
  no connections and keeps validating, so nothing changes for existing users.

Evidence, Linux 2026-11-27 at this revision:

```bash
cargo test --workspace --all-targets          # 1702 passed, 0 failed, 2 ignored
cargo clippy --workspace --all-targets        # no warnings
cargo fmt --all --check                       # clean
cargo test --locked -p rc-core --lib providers::tests   # 11 passed
```

The previous slice is green in CI: Linux UI regressions
[46050675443](https://github.com/afrowaveltd/RCommander/actions/runs/46050675443)
and Wallet regressions
[46050675442](https://github.com/afrowaveltd/RCommander/actions/runs/46050675442)
both completed successfully at `7e49c36`.

Still open in this area: nothing in the app creates a ledger, calls `admit` or
resolves a connection yet, so the legacy single-provider chat path is unchanged;
`rc-llm` still implements plain HTTP only, so an `https` connection cannot be
used even when configured; no discovery run has been wired to the model picker;
capability probes, provider-reported counters and the deterministic router and
localized wizard remain planned.

## Handoff — headless dispatch: the ledger finally has a consumer (2026-11-27)

Fifth slice of Phase 16.20 and the first slice of the Phase 25.5 runtime
boundary. The three previous slices were contracts without a consumer; this one
runs a request through all of them.

`crates/rc-runtime` is a new crate (`rc-core` + `rc-llm` only, no GUI, no async
runtime, no new dependencies) with one vertical, `dispatch`:

1. `providers::resolve` turns the catalogue model into a dialable connection, or
   the request stops with the reason;
2. `admission::admit` decides, and a refusal reserves nothing and calls nothing
   — the tests assert the backend was never asked;
3. `quota::QuotaLedger` reserves estimate + full output reserve, and the
   **dispatch intent is persisted before the call**: if the ledger cannot be
   written, the request is never sent and the allowance is released
   (`QuotaLedger::abandon`, the new "the caller proved nothing was sent" path,
   kept separate from the strict `release`);
4. the answer reconciles against the provider's own counts; usage the provider
   did not report is charged in full;
5. a `429` is treated as an answer, not usage: nothing is charged, the
   reservation is abandoned, and the announced delay is recorded on the model
   scope *and* each quota scope so the next attempt waits instead of retrying
   into the wall (a numeric `Retry-After` is a delay; unknown text is not
   interpreted);
6. any other failure may have been processed, so the reservation is charged.

Every outcome carries a `Receipt`: request id, catalogue model, connection,
provider model, whether the data left the machine, tokens reserved, tokens
charged, whether usage was missing, and a note when the accounting could not be
persisted after a real answer. `Backend` is a trait (`FakeBackend` in the tests
records every call; `LlmBackend` builds the real client from the resolved
connection), so the entire path is tested without a socket.

Evidence, Linux 2026-11-27 at this revision:

```bash
cargo test --workspace --all-targets        # 1713 passed, 0 failed, 2 ignored
cargo test --locked -p rc-runtime           # 10 passed
cargo clippy --workspace --all-targets      # no warnings
cargo fmt --all --check                     # clean
```

CI at `e4fc718`: Linux UI regressions
[46051401158](https://github.com/afrowaveltd/RCommander/actions/runs/46051401158)
and Wallet regressions
[46051401220](https://github.com/afrowaveltd/RCommander/actions/runs/46051401220)
both completed successfully; the provider-registry slice before it is green in
[46051073794](https://github.com/afrowaveltd/RCommander/actions/runs/46051073794).

Still open: the app does not use the dispatcher yet — the chat pane still takes
the legacy single-provider path, so the UI creates no ledger, calls no
`admission::admit` and resolves no connection; the settings UI has no registry
editor; provider-reported counters, capability probes, the deterministic router
and the localized wizard remain planned. `rc-llm` still speaks plain HTTP only.

## Handoff — routed chat with a metered receipt (2026-11-27)

Sixth slice of Phase 16.20: the chat pane now spends through the ledger. Until
this slice the dispatcher was capability without a consumer; now a request from
the agent panel (or the chat command) is resolved, admitted, reserved, streamed
and reconciled, and the status line says what it cost.

- **The switch is the registry.** `Model::routing_enabled()` is true only when
  the catalogue declares connections. An installation that declares none keeps
  the legacy single-provider path unchanged, which is what the existing chat
  tests still exercise; nothing about a default profile moved.
- **The routed path** loads the profile's ledger (`quota-ledger.toml` beside
  `settings.toml`) once, shares it with the worker thread, and runs
  `Dispatcher::dispatch_stream`: resolve the catalogue model into a dialable
  connection, admit against capability/egress/context/quota, reserve the
  estimate plus the whole output reserve, persist the dispatch intent, stream
  the answer into the transcript, then reconcile. `Backend::chat_stream` keeps
  the incremental transcript, so metering did not cost the streaming behaviour.
- **Refusals are explained, not guessed at.** `ChatRoutingFailure` carries the
  typed reason from the worker thread to the UI thread, which turns it into a
  sentence in the reader's language: unauthorized egress, exhausted quota,
  rate-limit wait, inadequate context, missing capability, switched-off model,
  unreadable ledger. Eighteen new keys were added to `locales/en.toml` and
  `locales/cs.toml` (and the `crates/rc-i18n/locales` copies, which are now
  byte-identical again).
- **What it costs is visible.** A successful routed answer reports
  `{model} answered via {connection} · {tokens} tokens charged`, or the
  reservation-charged variant when the provider reported no usage, and the
  session keeps the `Receipt`.
- **Two safety behaviours worth naming.** A ledger that cannot be read stops the
  chat instead of sending unmetered (`routing_enabled` + failed load is an
  error, not a silent fallback), and egress needs `Agent.allow_remote_models`
  (off by default), so a catalogue entry counts as remote until its owner marks
  it local.
- **The estimate is documented, not implied.** `estimate_prompt_tokens` is four
  characters per token, never zero; the output reserve is the model's
  `max_output_tokens` or `rc_runtime::dispatch::DEFAULT_MAX_OUTPUT_TOKENS`
  (1 024). Both are estimates that the provider's own counts reconcile.

Evidence, Linux 2026-11-27 at this revision:

```bash
cargo test --workspace --all-targets                       # 1720 passed, 0 failed, 2 ignored
cargo test --locked -p rcommander --lib model::chat::tests  # 12 passed
cargo test --locked -p rc-runtime                           # 12 passed
cargo clippy --workspace --all-targets                     # no warnings
cargo fmt --all --check                                    # clean
```

CI at `385f449`: Linux UI regressions
[46053577038](https://github.com/afrowaveltd/RCommander/actions/runs/46053577038)
and Wallet regressions
[46053576881](https://github.com/afrowaveltd/RCommander/actions/runs/46053576881)
both completed successfully.

Still open: the catalogue and `allow_remote_models` are edited by hand (no
settings UI, no discovery button in the model picker), provider-reported
counters and capability probes are not modelled, HTTP-date `Retry-After` and
chunked error bodies are unparsed, and the deterministic router and localized
wizard remain planned. No Windows/Android run at this revision.

## Handoff — the registry reaches the interface (2026-11-27)

Seventh slice of Phase 16.20: the catalogue is no longer a file someone has to
edit by hand before routing can be switched on.

- **New options page** `OptionsTab::Models` ("Models and routing"): the egress
  switch, a connection list (enable, id, kind, base URL, account, Discover,
  Remove), an "Add connection" button, a live summary line, the validation
  state, and a read-only list of the catalogue models with their locality,
  price class and how many advertised features were recorded.
- **The page edits the dialog's draft**, like every other page, so a cancelled
  options dialog changes nothing. Discovery therefore runs against the draft
  (`discover_connection_in`) and its sentence lands in the page
  (`OptionsState::routing_status`), while the command path
  (`Model::discover_models`) keeps working on live settings for tools and
  tests.
- **Discovery is honest about what it did**: it reports added/refreshed/missing
  counts, names every capability it could not map, and says that new models
  arrive switched off. A provider that does not answer changes nothing — a
  failed list is not an empty catalogue — and a catalogue that would not
  validate is refused before it is stored (`providers::observe` never leaves an
  unsaveable profile behind).
- **Model rows are deliberately read-only.** Enabling a model, choosing a price
  class or attaching a quota stays a catalogue-file edit; the page shows the
  state and the comment in the code says why, because a checkbox that enabled a
  model without showing its quotas would promise something the page cannot keep.
  That is the honest boundary of this slice.
- **Provider construction** moved next to the transport: `LlmBackend::
  provider_for_connection` builds a client from a configured connection (kind +
  base URL), so listing and answering cannot disagree, and the app's
  `provider_for_connection` refuses a URL the transport cannot dial (https,
  embedded credentials) before a socket is opened. Tests inject the transport
  through the existing `ai_provider` override.

Added: 25 locale keys per pack (`dialog.config.models`, the page labels, the
discovery sentences), and both locale copies are byte-identical again.

Evidence, Linux 2026-11-27 at this revision:

```bash
cargo test --workspace --all-targets                        # 1728 passed, 0 failed, 2 ignored
cargo test --locked -p rcommander --lib model::routing::tests # 7 passed
cargo test --locked -p rcommander --test ui_smoke the_models_page_adds_a_connection_and_shows_the_egress_switch  # 1 passed
cargo clippy --workspace --all-targets                      # no warnings
cargo fmt --all --check                                     # clean
```

CI at `beb7931`: Linux UI regressions
[46055786888](https://github.com/afrowaveltd/RCommander/actions/runs/46055786888)
completed successfully.

Still open: prices, quotas and the enabled flag are catalogue-file edits (no
page control yet), discovery is synchronous on the UI thread with a 5 s
timeout (fine for a loopback server, a candidate for a worker thread when a
remote connection arrives), provider-reported counters and capability probes
are unmodelled, and the deterministic router and localized wizard remain
planned.

## Handoff — the deterministic router (2026-11-27)

Eighth slice of Phase 16.20, and the piece the previous seven were building
towards: a request now has a *model chosen for it*, not a model named in the
settings file.

`rc_core::routing::choose` is pure — catalogue, ledger, workload and instant in,
decision out — and follows three rules, all of them the owner's:

1. **The route order is the ranking.** Candidates come from the route the owner
   wrote for the workload (`chat`, `coding`, …, or `default`), and the first
   eligible one wins. Price class and locality are reported in the reason and
   never reorder anything; a test pins that with an expensive remote model
   listed first.
2. **Eligibility is admission's own check.** Each candidate goes through the
   same `admission::admit` a direct request uses, so the two paths cannot
   disagree. The output reserve is judged per configured model, so a workload
   asking for 1 024 tokens may still be served by a model that produces 256.
3. **Refusal is explained.** Every skipped candidate carries its reason, an
   exhausted route reports the earliest recovery it can honestly name (a
   provider wait, or a known window rollover — never a guess) together with the
   owner's `on_exhausted` action, and a workload with no route gets
   `NoRoute` instead of an implicit fallback.

`prefer_equivalent` is honoured: once the primary is unavailable, candidates in
the same user-verified equivalence group move ahead of unrelated ones, and the
choice records both the group and which model it substituted for.
`return_to_primary` is satisfied by construction (the router is stateless and
always prefers the owner's order) and `fallback_token_budget` is recorded but
deliberately **not** enforced: that needs per-route accounting the ledger does
not keep yet, and the router does not invent a budget.

The chat asks the router now (`chat_send` → `spawn_routed_chat`): the decision
is taken on the calling thread — it is pure and cheap — so the transcript can
name the model that actually answered before the request leaves, and the
cold-load estimate is keyed by the connection the router chose. A decision that
yields no model becomes a localized sentence naming each skipped candidate and
its reason, plus the recovery time when one is known.

Evidence, Linux 2026-11-27 at this revision:

```bash
cargo test --workspace --all-targets                # 1741 passed, 0 failed, 2 ignored
cargo test --locked -p rc-core --lib routing::tests # 11 passed
cargo test --locked -p rcommander --lib model::chat::tests  # 14 passed
cargo clippy --workspace --all-targets              # no warnings
cargo fmt --all --check                             # clean
```

CI at `435780e`: Linux UI regressions
[46057144972](https://github.com/afrowaveltd/RCommander/actions/runs/46057144972)
completed successfully.

Still open: the routing wizard (a page that writes routes, prices and quotas),
enforcement of `fallback_token_budget`, provider-reported counters, capability
probes, and the `https` transport. The strategy of "local first, remote only
when the owner says so" is now enforced end to end, but no live provider run at
this revision — the tests use a fake backend and a fake listing.

## Handoff — the routing wizard (2026-11-27)

Ninth and final slice of the Phase 16.20 chain: the owner can now configure the
whole routing decision in the interface, and see its consequence before saving.

The Models and routing page grew from "connections and discovery" into the
wizard the plan describes:

- **Classification** per model: enabled, local/remote, price class 0–5 (or
  unclassified), effective context and output limits, and the quota ids it draws
  on. Locality is a switch, never inferred from an address; clearing it clears a
  price class of 0, because "local and free" cannot describe a remote model.
- **Token quotas**: allowance, period (hour/day/week/month) and reset semantics
  (rolling/calendar/provider), with add and remove. Removing a quota detaches it
  from every model, so no reference dangles.
- **Routes**: task name, the ordered model list (first wins), what happens when
  nothing is eligible (`ask`/`wait`/`fallback`), and the
  `prefer_equivalent` switch. Add and remove; the models a route named are left
  alone when the route goes.
- **Every edit is validated before it is kept**: `Model::edit_catalogue` applies
  the change to a copy and accepts it only when the whole catalogue still
  validates. An unknown quota id, a route naming a missing model, an output
  reserve larger than the context, or a zero allowance is refused with its
  reason and nothing changes — the same rule the settings file already enforced,
  now visible at the point of the edit.
- **The wizard shows its work**: under every route the page prints what the
  router would do for a 1 000-token request right now — the chosen model with
  its preference position, locality and price class, or every skipped candidate
  with its reason. Applying the options dialog drops the cached ledger so new
  limits take effect on the next request while the spending history stays in the
  file.

Evidence, Linux 2026-11-27 at this revision:

```bash
cargo test --workspace --all-targets                 # 1746 passed, 0 failed, 2 ignored (22 targets)
cargo test --locked -p rcommander --lib model::routing::tests  # 11 passed
cargo test --locked -p rcommander --test ui_smoke the_route_editor_keeps_a_duplicate_out  # 1 passed
cargo clippy --workspace --all-targets               # no warnings
cargo fmt --all --check                              # clean
```

CI at `b2f6230`: Linux UI regressions
[46060223039](https://github.com/afrowaveltd/RCommander/actions/runs/46060223039)
completed successfully (8m38s — the workflow now runs several `ui_smoke` tests
individually, each a separate harness start).

Deliberately still open: reordering a route is a text edit rather than drag
handles; `fallback_token_budget` and `return_to_primary` are recorded but not
enforced (they need per-route accounting); provider-reported counters and
capability probes are unmodelled; `https` has no transport yet; and the model
rows cannot create or delete models by hand (discovery creates them, the owner
classifies them). No live provider was contacted at this revision.

## Handoff — open model-provider plugin ecosystem (2026-11-27)

Owner requested independently installable AI adapters for local and cloud
providers, including custom engines authored through the Plugin Developer.
Current `rc-llm::Provider` and catalogue/registry are foundations, but
`ProviderKind` is still a closed Ollama-only enum and HTTPS is not yet
implemented. Plan now explicitly requires stable adapter IDs, backwards
compatible settings, declarative/isolated adapters, trusted transport and
credential injection, shared routing/accounting, owner exclusion policy,
and a synthetic third-party adapter acceptance test without host rebuild.
Documentation only; no transport, registry or plugin implementation changed,
no provider contacted and no new tests run. Avoid colliding with the other
developer's ongoing implementation.

## Handoff — shared HTTP/TLS foundation and generation ceiling (2026-11-27)

Verified prior Linux CI [46060223039](https://github.com/afrowaveltd/RCommander/actions/runs/46060223039)
at `b2f6230`. Review found dispatch reserved an output ceiling but never
passed it to Ollama. Added optional `ChatRequest.max_output_tokens`, set by
the dispatcher and serialized to `options.num_predict` for both Ollama modes;
invalid zero/overflow limits are refused before the socket. Legacy chat is
unchanged. Providers can still exceed or misreport usage; actual usage must
be reconciled. Added serializer and fake-dispatch tests.

Shared `rc-llm::http` transport now supports a desktop native-tls wire
with normal certificate and hostname checks, TLS 1.2 minimum, common
HTTP paths, connect timeout, IPv6 target parsing, strict URL/request-line
checks and cancellation socket attachment before handshake. No plaintext
downgrade; Android/other platforms remain HTTP-only. Reused native-tls
0.2.18 already present in Cargo.lock, adding only the local rc-llm
dependency edge. Added target and failed-handshake tests. The catalogue
still rejects HTTPS intentionally: no cloud API authentication, successful
certificate fixture or endpoint-bound credential/egress integration yet.
No redirects, proxy support, generic headers, SSE or full bounded HTTP
framing in this slice. No live provider called. No local Rust toolchain;
CI and formatting verification pending.

## Handoff — bounded shared HTTP response framing (2026-11-27)

Previous transport revision `df37fdc` verified green: Linux UI regressions
[46062874183](https://github.com/afrowaveltd/RCommander/actions/runs/46062874183)
and Wallet regressions [46062874104](https://github.com/afrowaveltd/RCommander/actions/runs/46062874104).
Owner reports live local 30B chat working. The current slice consolidates
response header/body parsing for both HTTP and HTTPS, streaming and ordinary
requests. Bounds: 8 KiB protocol line, 64 KiB headers/trailers, 64 MiB
successful body, 1 MiB stream line, 8 KiB error sample. Chunk extensions,
split UTF-8, exact Content-Length, chunk termination and bounded chunked
error evidence are covered; conflicting framing and incomplete responses
are rejected. No redirect/downgrade or new provider activation. Added six
regressions. Deliberately prioritized framing before certificate fixtures
because both future SSE and ordinary JSON need it. No local Rust toolchain;
new CI pending. Remaining: trusted/untrusted certificate fixtures, absolute
deadlines (existing read timeouts are inactivity timeouts), HTTP-date
Retry-After, SSE, endpoint-bound auth, registry integration. Unsupported
encodings and informational status responses fail closed.

## Handoff — consistent settings dialog geometry and keyboard (2026-11-27)

Owner requested consistent window dimensions across settings pages and keyboard
confirmation/cancellation. Options (all 14 pages), button bar and view modes
now use a common viewport-bounded fixed client size, stable window IDs and
scrolling bodies with a separate footer. Removed redundant page-level
scroll areas; short lists retain their own scroll controls. Enter confirms
when no other control owns it; focused buttons/text controls retain their
normal behavior, Escape cancels/closes, and an open popup owns both keys.
The settings draft is validated before saving (including direct connection
edits). Button bar, view modes and immediate security/plugin/prompt actions
retain their existing live-apply semantics; Escape is not an undo operation
for actions already applied. Added geometry/key-policy unit regressions and
a headless keyboard confirmation/cancellation test. No local Rust toolchain;
CI and real desktop layout verification pending.

## Handoff — settings compile correction (2026-11-27)

Owner's local Linux build identified E0277 in settings_body: egui 0.37
requires AsIdSalt rather than Hash alone. All three callers supply strings,
so the helper now accepts &str. Replaced deprecated Id::new with Id::unique
for the stable settings window identities. No layout or keyboard semantics
changed. Local build not independently run; CI verification pending.

## Handoff — rendered F3 Markdown and F4 syntax colours (2026-11-27)

Owner verified the corrected settings dialogs locally; Linux CI
[46071555013](https://github.com/afrowaveltd/RCommander/actions/runs/46071555013)
passed. F3 Auto and Quick View now share the cached rc-help Markdown model
and existing chat renderer; Source stays available. Rendering is bounded
to a 256 KiB input prefix and 2048 blocks (32 in Quick View), visibly
labelled when limited; document links show their destination without
opening it. Other actual image/text renderers remain, known unrenderable
containers explicitly show metadata, and Hex can load actual bytes on
demand instead of reloading the original automatic representation.
F4 and F3 Source share rc-core lexical syntax highlighting; source
layout preserves the exact buffer, including CRLF and missing final
newline. F4 can turn colours off and respects editor font/wrap settings.
Large sources over 256 KiB remain plain to limit highlighting overhead.
HTML/SVG/PDF/office/media/CSV renderers are not implemented by this slice;
no HTML execution, no external process or network preview. Added source
layout and GUI Markdown regressions, EN/CS strings, docs and CI coverage.
No local compilation; new CI and desktop verification pending.

## Handoff — passive structured data previews (2026-11-27)

F3 Auto and Quick View now render CSV/TSV records and expandable JSON/TOML
trees. Existing serde_json and toml dependencies, original MIT project
code for delimited records; no dependency or lockfile change. CSV handles
quoted delimiters, doubled quotes, CRLF, multiline fields and UTF-8, does
not assume a header, and never displays a partial final record. Limits:
256 KiB input, 128 rows, 24 columns, 256 characters per cell/key/value,
1024 tree nodes and depth 16; compact preview tighter. Limits explicitly
reported. Invalid/incomplete structured data falls back to source. JSON
and TOML are normalized value views, not lossless syntax trees (duplicate
JSON keys may collapse; comments, order and TOML datetime representation
may change). F3 Source remains available. No content execution, external
fetch, or new codecs. Added parser tests and CSV GUI smoke test.
Previous Markdown CI still running when this slice began; new CI pending.
No local Rust toolchain.

## Handoff — passive XML preview (2026-11-27)

Reused quick-xml 0.41.0 already locked (MIT, no default features, memchr
dependency). Added only rcommander's dependency edge. Exact upstream
license copied to Docs/ThirdParty/quick-xml-LICENSE-MIT.md, included by
the existing portable ZIP Docs copy. This is not a full dependency
license audit. XML preview uses an event tree, preserves qualified
names, attributes, order, text and CDATA; predefined/numeric references
only. DTDs/custom entities refused; no external resources or PIs
executed. Depth/node/input bounds; malformed, truncated or excessive
documents fall back to source. This is a normalized preview, not a
schema validator or SVG renderer. Unit and GUI regression added.
No local toolchain; CI pending.

## Handoff — preview extensions and panel navigation (2026-11-28)

**Integrated in main; verification pending.** Owner requests main as the
shared handoff branch for local collaboration. Both previously open pull
requests were merged: PR #4 (`2b8eec3e616453e6a27e580809e417d846e5463c`)
and PR #3 (`d3fc747280e4358a92de7c0bc2a7d7d8618a6dc8`).

- PR #4: the parent pseudo-row now invokes parent navigation on Enter and
  double-click, without becoming a file-operation target. Panel-local
  chronological Back/Forward, keyboard shortcuts, disabled unavailable
  directions, reset handling, EN/CS labels and model/UI regressions. Up
  remains as fallback when the parent row is hidden; remote-session
  history is not yet implemented.
- PR #3: INI/CFG/CONF and JSONL/NDJSON trees, Netpbm PBM/PGM/PPM/PAM and
  Farbfeld image previews, SRT/WebVTT cue tables and regression fixtures.
  No new crate dependencies for these slices. SQL, configurable native
  WebView, adaptive Education Workbench and provider-neutral Learning
  storage are designs, not implemented features.

GitHub returned no workflow runs or combined statuses for the reviewed PR
heads; the editing environment has no Cargo toolchain. Merging was expressly
authorized by the owner, not evidence of a successful build. Verify on the
current main revision with `cargo test -p rc-viewer`,
`cargo test -p rcommander`, then `cargo test --workspace`,
`cargo fmt --check` and applicable Clippy checks. Record actual results
before marking the new slices done. Prior verified results are historical,
not evidence for this revision.

## Handoff — richer panel context menus (2026-11-28)

Integrated directly in main; compilation and test verification pending.
List and thumbnail views now share the row menu, using the clicked entry
and panel, with parent-only navigation and selection handling. Corrected
divider handling (a divider precedes an action rather than replacing it),
Open/rename dispatch, expanded available archive, checksum, copy-name/path,
comparison and properties actions, added directory/background actions and
a bottom desktop section for local files only. Desktop fallback opens the
folder in the platform manager and exposes existing open/default application,
open-with, terminal and mail actions. EN/CS labels and menu regressions added.
The actual installed Windows Shell extensions and Dolphin/KIO service
menus are NOT integrated; Phase 10.10 remains partial. No local Cargo
toolchain available; run model/UI tests and manually verify on Windows and
Plasma before declaring done.

## Handoff — focused saved-session password prompt (2026-11-28)

Stage A / 7 / 13, integrated directly in main; build/test verification
pending. Connecting by saved session name without an available required
login password now uses a focused password-only form with the immutable
saved profile, masked input, optional remember (off by default), validation
and cancel. Profile identity/settings are reconstructed from the captured
profile at submission, not editable form fields. Reuses the existing
background worker and successful-connection-only password persistence.
Normal connection editor remains available. Added model and widget tests,
EN/CS strings and help. No automatic retry on rejected authentication or
wallet-unlock flow is claimed. No Cargo available in this environment;
run model and UI tests and real FTP/SFTP acceptance before marking done.

## Handoff — Arabic RTL localization fixture (2026-11-28)

Added Modern Standard Arabic `locales/ar.toml`, mirrored byte-for-byte
in `crates/rc-i18n/locales/ar.toml`. The reference snapshot has 791 keys;
static comparison found 791 matching keys, no missing or extra keys and
no placeholder mismatches. Twelve invariant strings (brand names,
keyboard modifiers, pure placeholders or sample paths) are unchanged.
Added regression tests for TOML parsing, pack parity, reference coverage,
placeholder parity, formatting and RTL/LTR switching. Rust tests are
not executed in this environment. Linguistic/native review and real GUI
acceptance remain pending: check Arabic font coverage and contextual
joining, Unicode bidirectional layout, mixed Latin file names/paths,
numbers, two-panel mirroring, dialogs, menus, editor/viewer and switch
back to English. No Arabic help translation or new font bundled.

## Handoff — RTL geometry and font fallback (2026-11-28)

Owner's first Arabic screenshot showed missing glyphs in toolbar and
headers, overlapping names/dates, LTR header order and mixed shortcut
ordering. Integrated directly in main: shared mirrored column rectangles
for headers and rows, per-cell clipping and correct numeric anchors;
custom body font used for row/header/path, context and toolbar captions;
wrap path controls; installed Arabic fallback preferred by family name
(Noto Sans Arabic, Noto Naskh Arabic, Amiri, DejaVu Sans, Tahoma, Arial)
on RTL language selection. No font downloaded or bundled. Added tests
for mirrored nonoverlapping geometry and fallback selection; isolated
Latin shortcuts in RTL labels, pending visual validation. Build and Rust
tests not executed here; owner must verify on real egui rendering.
Full Arabic contextual shaping, bidi cursor/selection, complete menu/tab
mirroring and mixed filenames remain acceptance items, not claimed fixed.

## Handoff — adaptive file list row and header height (2026-11-28)

File-list rows and column headers grow automatically to fit the measured
font and glyph overhang, in both LTR and RTL. The configured row height
is a minimum; headers have an 18-point minimum, and text has 6 points
of total vertical padding. Virtual scrolling uses one measured height
per panel based on representative text and localized column captions.
Long captions in narrow columns remain clipped horizontally, with
the full caption available on hover.

Integrated in main. Added unit tests for minimum/padding and an egui
font measurement regression. Build/test and real Arabic rendering remain
unverified here; no Cargo toolchain available. Arbitrary fallback glyphs
in individual filenames are not exhaustively measured.

## Handoff — missing GUI translations found in Arabic screenshots (2026-11-28)

Integrated in main: replace hard-coded English settings/utility dialog
captions with locale keys (display, editor, archive, FTP, agent transport,
multi-rename, comparison counts, permissions, SSH settings and related
dialogs). All three locale packs and their crate copies updated. Built-in
prompt catalogue display titles/descriptions for all 29 shipped entries
localized and searchable; user content, original editable prompts and
actual prompt instructions remain unchanged. Technical format/protocol
names remain invariant. Static key/placeholder and duplicate checks
performed; Rust compilation and visual verification pending. This is not
a whole-application localization audit. The screenshot also shows an audit
hash-chain warning; do not reset or rewrite the log as part of localization.

## Handoff — localization coverage and plugin dictionaries (2026-11-28)

Integrated directly in main: checked EN/CS/AR dictionary key and placeholder
parity; audited the main menu action catalogue, default toolbar, context
menus and GUI label call sites in the app, panel, dialogs, F3/F4, chat,
help, MCP, and workspace chrome. Added translations for remaining viewer
controls, plugin status, free space, view-mode selections, MCP status and
window buttons. Added a menu/toolbar key-coverage regression.
Plugin loader reads its own `locales/<language>.toml` with per-key regional,
English and manifest fallback. A scoped registry and lookup/format API
avoid host or inter-plugin key collisions. Plugin name, description,
source name and column labels are mapped; arbitrary plugin UIs may use
the scoped API. Invalid packs are nonfatal. Reload plugins after changing
language; live retranslation without clearing source caches remains future
work. Tests added for scope, fallback, malformed packs and unchanged
manifest identity/commands. Cargo unavailable here; compilation and Rust
tests pending, as are full visual coverage and backend error translation.

## Handoff — emergency language selector (2026-11-28)

Integrated in main: reserved Ctrl+L opens the language picker before the
focused-widget or modal shortcut gates. Languages are discovered from the
same main locale directory and labelled by native name, English name and
code; English is always offered. Selecting a language applies it immediately
and updates any underlying options draft; Escape dismisses only the picker.
The previous default size command moves to Ctrl+Shift+L. Old Ctrl+L overrides
are ignored. Added keymap, dialog stack and GUI regression tests; Cargo and
real GUI verification remain pending. The stable English recovery heading
is deliberately independent of the currently selected locale. External
native windows are outside the application's shortcut handling.

## Handoff — optional PDF page preview (2026-11-28)

Integrated in main: F3 Auto renders real PDF pages using separately installed
Poppler utilities (pdfinfo/pdftoppm) on absolute PATH entries. Local files,
page count, previous/next, zoom, fit and localized failures; worker renders
one page at a time with cancellation on viewer close/reload, a 15-second
subprocess deadline, 256 MiB input limit and 1600px raster bound. No new
locked crates (existing tempfile promoted to runtime dependency), no bundled
Poppler binaries or direct linking. The process is not a security sandbox or
an OS memory limit; use an up-to-date system renderer. CLI smoke test in
editing environment rendered page 2 of a two-page PDF at 1132x1600; Cargo
unavailable, so Rust integration and real GUI tests pending. Quick view,
remote/in-memory PDF, password input, text selection/search, Android and
higher-quality rerendering remain future work. Keep pure-Rust/PDFium backend
as a possible alternative subject to license and packaging review.

## Handoff — saved-session wallet unlock (2026-11-28)

Stage A / 7 / 13, integrated directly in main; verification pending.
The focused saved-session password prompt offers unlocking an existing
encrypted credential store in place. Unlocking alone never initiates a
network connection; the user may explicitly use a matching stored login
or type another password. The existing-only unlock API cannot create
or reset a missing wallet. Credential lookup respects the account,
protocol and port through the existing resolver. Pending credentials
are retained on a failed vault save rather than drained prematurely.
Added model regressions for incorrect passphrase, missing wallet,
exact account/port and no connection on unlock. New EN/CS/AR keys
and mirrored packs. Cargo and GUI/live-server acceptance not run here;
authentication rejection retry remains open. The vault unlock itself
uses the existing synchronous crypto path.

## Handoff — interactive saved-session authentication retry (2026-11-28)

Stage A / 7 / 13, integrated in main; verification pending.
Preserve the remote authentication error category across the background
worker rather than parsing message text. Interactive saved-session password
attempts reopen a focused credential prompt on Authentication failure,
with the captured profile and destination panel, empty password and
remember disabled. The user must explicitly submit another password;
no automatic retry, no reuse of a previously stored password in that
retry dialog, no deletion of the stored credential. Successful login
remains the prerequisite for optional persistence. Ordinary typed network,
timeout and host-key/protocol failures, anonymous/key/agent authentication
and headless calls do not take this retry path. The underlying protocol's
Authentication classification is authoritative (not proof of an incorrect
password). Added simulated worker regressions for retry, original panel,
no credential persistence and non-retry failures. EN/CS/AR static key and
placeholder parity: 928 keys each, zero mismatches/duplicates, mirrored
packs identical. Cargo unavailable; Rust compilation, tests and actual
FTP/SFTP rejection/retry acceptance pending. Editable quick-connect form
retry and key-passphrase retry remain separate potential enhancements.

## Handoff — persistent authentication throttling (2026-11-28)

Owner-required default protection integrated directly in main. All connections
through the shared Model connection worker (GUI, saved sessions and headless)
check a per-profile auth-guard directory before network activity. Five
password authentication failures in a rolling 900-second window block the
same normalized host, effective port and case-sensitive user for 900 seconds
from the fifth failure; success and non-authentication failures do not reset
the rolling window. FTP/FTPS aliases using the same endpoint share a counter;
anonymous FTP names are normalized. SSH key/agent attempts respect an
existing ban, but their failures do not increment the password counter.
The protocol's Authentication category is used; local spec validation runs
first. The fifth failure reports a localized ban instead of opening a retry
prompt. No automatic retry and no disabled-by-default preference.

JSON records contain host, port, user, failure timestamps and ban expiry,
never passwords. SHA-256 filenames avoid unsafe path characters. Expired
records are removed before checks; empty OS lock files remain as stable lock
identities. Unix flock / Windows exclusive sharing serialize a target across
instances; worker holds the lock until completion and persists even if its
UI receiver was cancelled. Guard storage errors refuse the connection.
Local wall-clock time, application profile and target spelling scope the
protection; aliases, a modified client, external tools, alternate profiles,
and process termination before a result is recorded are not covered. This
is defense in depth, not a substitute for server rate limits.

Added deterministic core tests for expiry, isolation, rolling window,
non-auth failures, success, concurrent same-account refusal and corrupted
storage; model regressions for refusal before worker start and suppression of
retry prompt. EN/CS/AR messages mirrored. Cargo/build/real-server acceptance
pending in this environment.

## Handoff — authentication guard cleanup identity (2026-11-28)

Stage A / 7 / 13. In the follow-up branch, expired-record cleanup checks
the SHA-256 account identity against the JSON filename before pruning or
deleting it. Previously an expired record with a mismatched identity
could disappear before the target-specific fail-closed check. Preserve
invalid records for that check; an unrelated account is not blocked by
the malformed record. The five-failure threshold, 900-second rolling
window and 900-second ban are unchanged.

The PR's test-first commits cover expired mismatched records, unrelated
account access, and cleanup of expired valid records while retaining a
different active account.

Local PR #5 verification ran on x86_64 Linux with Rust 1.97.1 in a
separate Git worktree. Reviewed PR head
`5c58821664c1ce001c40beba6897ec75787940ad`. Verified changes recorded in
`b32e143ac95b364ee4c84980bb920c779efb2357` before this status update.

| Command | Result |
| --- | --- |
| `cargo test --locked -p rc-core auth_guard` | Exit 0. 6 passed, 0 failed, 0 ignored, 0 measured, 460 filtered out. |
| `cargo test --locked --workspace` | Exit 0 with loopback access. Across 33 test binaries and doctest suites, 1836 passed, 0 failed, 2 ignored, 0 measured, 0 filtered out. The ignored tests were `sftp_against_a_real_server` and `render_snapshots`. |
| `cargo fmt --check` | Exit 1. Rustfmt reported changes in 28 files. Before the smoke-test corrections, the PR and base `d829f81cc52656e714611859e9691f8b53f1432a` produced identical formatting edits and both exited 1. The corrected run still reports differences in those same files. |
| `cargo clippy --locked --workspace --all-targets` | Exit 0. Four distinct warnings: one unused mutable binding in rc-llm tests and two collapsible conditions and one argument-count warning in rcommander. |

The initial sandboxed workspace run exited 101 after two rc-agent HTTP
tests were denied loopback binds. Retrying with loopback access on the
original PR head reached the UI smoke suite, which exited 101 with
92 passed, 2 failed and 1 ignored. The failing language-picker test
panicked on missing Arabic glyphs under the harness policy. The
column-editor test could select a panel header through its broad label
query. The correction uses the app's missing-glyph policy for the
language-picker test and targets the exact column-removal button, then
asserts that the intended column was removed. Both tests passed in the
final workspace run.

An intermediate sandboxed run of
`cargo test --locked -p rcommander --test ui_smoke -- --skip connecting_runs_in_the_background_and_reports_the_failure`
exited 101 with 89 passed, 4 failed, 1 ignored, 0 measured and 1 filtered
out. The agent-copy, prompt edit/reset and two workspace-review tests
that failed in that run passed in the final workspace run.

Real desktop and server verification on supported platforms remains pending.

## PR #5 quality gates and baseline cleanup (2026-11-28)

Fetched PR #5 at `28bdb7d7517a633bf7e76583845d01906f8e1dc8` and
confirmed the cleanup identity check and both prior UI smoke-test fixes
in the separate worktree. `cargo fmt --all` exited 0 and formatted 28
Rust files in a dedicated commit. The formatting diff was reviewed for
whitespace, line wrapping and rustfmt's punctuation and ordering changes.
The lint commit removes one redundant mutable binding, collapses two
conditional blocks and groups the workspace window's ID, title and area
in one argument. No lint suppressions were added.

Final verified source commit
`84ee4175a7ccdba4b1849029b3237f533a80bbb5`. Environment: Debian 13
x86_64 Linux, kernel 6.12.118+deb13-amd64, Rust and Cargo 1.97.1,
rustfmt 1.9.0-stable and Clippy 0.1.97.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Exit 0. No formatting differences. |
| `cargo test --locked -p rc-core auth_guard` | Exit 0. 6 passed, 0 failed, 0 ignored, 0 measured, 460 filtered out. |
| `cargo test --locked --workspace` | Exit 0. Across 33 test binaries and doctest suites, 1,836 passed, 0 failed, 2 ignored, 0 measured, 0 filtered out. No warnings. Ran with loopback access and a fresh temporary `RCOMMANDER_CONFIG_DIR`. |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0. Zero warnings and errors. |
| `cargo build --locked --workspace --release` | Exit 0. No warnings. Used `CARGO_TARGET_DIR=/tmp/rc-pr5-quality-release-target` so the build could run separately from test and lint jobs. The initial release build completed in 1m 06s on the lint commit. The final invocation reused the release artifacts and completed in 0.18s on the verified commit, whose added changes are integration-test code. |

### Test isolation and opt-in checks

- Four UI tests used the default application profile for prompt edits or
  agent workspace copies. The workspace directory name includes the
  process ID and a second-resolution timestamp, so tests running in
  parallel in one process can share that directory when they also share a
  profile. A default path that cannot be written causes the same tests to
  fail at profile writes. Reproduced 0 passed, 4 failed and 91 filtered
  out (exit 101) by passing the same four filters below directly to the
  original `target/debug/deps/ui_smoke-9d1d481b97e347d8` binary from
  `28bdb7d7517a633bf7e76583845d01906f8e1dc8` and a regular file as
  `RCOMMANDER_CONFIG_DIR`. Each affected test now uses its own temporary
  profile directory. With the same unusable default, the following rerun
  exited 0 with 4 passed, 0 failed, 0 ignored, 0 measured and 91 filtered
  out:

  ```sh
  cargo test --locked -p rcommander --test ui_smoke -- \
    processing_with_the_agent_opens_a_chat_about_a_copy \
    the_prompt_page_edits_a_copy_and_resets_it_to_the_shipped_text \
    the_review_blocks_a_file_with_a_syntax_error_and_offers_hunks \
    the_workspace_review_shows_the_diff_and_writes_only_what_is_ticked
  ```

- Network integration tests require loopback sockets. The previous
  sandboxed workspace run was denied permission to bind them. The final
  run used the normal parallel test harness with loopback access and an
  isolated process profile to keep remaining default-path readers and
  writers away from the interactive profile. The FTP background failure
  smoke test still assumes loopback port 65533 is unused. This was not a
  failure in the verified run.
- `cargo test --locked -p rcommander --test ui_smoke -- --ignored --exact render_snapshots`
  exited 0 with 1 passed, 0 failed, 0 ignored, 0 measured and 94 filtered
  out. It needs a headless wgpu adapter and writable output. This run
  used `WGPU_BACKEND=vulkan`, a private temporary `XDG_RUNTIME_DIR` and
  a temporary application profile. It wrote five 1100×700 PNGs to
  `work/snapshots` in the PR worktree.
- `cargo test --locked -p rc-remote --features sftp --test sftp_local -- --ignored --exact sftp_against_a_real_server --nocapture`
  exited 0 with 1 passed, 0 failed, 0 ignored, 0 measured and 0 filtered
  out. The test used a disposable loopback-only OpenSSH 10.0p2 server,
  an ephemeral port, temporary Ed25519 host and client keys, and a
  writable scratch directory. The server allowed only public-key SFTP
  for the local test user and required no system configuration changes.
  The test exercised listing, upload, size, download, byte comparison
  and deletion. The scratch directory was empty afterward.
- Previously, explicitly selecting the SFTP test without its environment
  reported 1 passed while returning before the connection. Retesting the
  corrected version with
  `env -u RC_SFTP_TEST_HOST -u RC_SFTP_TEST_USER -u RC_SFTP_TEST_KEY -u RC_SFTP_TEST_DIR -u RC_SFTP_TEST_PORT cargo test --locked -p rc-remote --features sftp --test sftp_local -- --ignored --exact sftp_against_a_real_server`
  exited 101 as expected with 0 passed and 1 failed, naming the missing
  host. Set the host, user, key and dedicated remote scratch directory to
  execute the body. The test stores host keys locally in its temp
  directory and uses a unique remote probe name.

### GitHub Actions configuration review

- `linux-ui-regressions.yml` runs selected locked tests on manual
  dispatch and path-filtered pushes to main. It has no pull-request
  trigger or full workspace test, formatting, strict Clippy or release
  build step. The filter does not include `auth_guard.rs`.
- `wallet-regressions.yml` runs the credential-store subset on Linux
  and Windows for wallet-specific PRs and main pushes, plus manual
  dispatch. It provides focused coverage.
- `windows-portable.yml` runs selected tests and a locked release build
  of the application on Windows. It is triggered by manual dispatch or
  changes to the packaging workflow on main and publishes a prerelease
  on success. It is unsuitable as a routine PR build gate.
- Separate follow-up PR proposed: add a read-only workflow for ordinary
  pull requests and main pushes that runs workspace formatting, strict
  all-target Clippy, locked workspace tests and a locked release build.
  Give the tests a temporary profile and loopback access. Keep targeted
  wallet coverage and Windows publication workflows independent. Leave
  the live SFTP and snapshot checks opt-in or run them in dedicated jobs
  with their prerequisites. No workflow was changed or dispatched here.

The local SFTP evidence covers the key-authenticated client transport.
Desktop and live-server authentication retry through the UI, Windows and
Android verification remain pending.

## CI quality baseline (2026-11-28)

Started from merged main `de64dbf6ea79ef17acb9724ccf7c063fd46cfab0` in a
separate `ci/quality-gates` worktree. Reviewed all three existing workflows.
Linux UI regressions and Wallet regressions retain their targeted coverage.
Windows portable builds retain their separate packaging and publication
workflow. The new `quality-gates.yml` runs on PRs targeting main and pushes
to main, with read-only repository contents, checkout credentials removed,
and no repository secrets. It cancels superseded runs for the same event
and ref, constrains job time, and restores Rust caches. Only main runs can
save caches. The snapshot job restores the Linux workspace cache.

Linux runs all five quality gates in one job so Cargo can reuse dependencies
and build outputs. Windows runs the core authentication tests to exercise
native locking and cleanup without a second full desktop build. The
workspace tests use a fresh `RCOMMANDER_CONFIG_DIR` and runner loopback
sockets. Manual dispatch exposes two independent opt-in jobs. The SFTP
job uses ephemeral keys, a loopback-only OpenSSH server and a temporary
remote directory. The headless rendering job uses software Vulkan with a
private runtime directory and uploads PNGs as a workflow artifact.

The FTP background smoke test now listens on a port assigned by the OS.
The listener withholds the FTP greeting until the UI has closed the
connect dialog and the model has a live background job. It then sends a
`421` response whose text is asserted in the UI error. The test advances
frames explicitly while the spinner is active and bounds the socket and
completion waits. The strengthened assertion on the original fixed port
failed with connection refused (exit 101, 0 passed, 1 failed, 94 filtered).
An intermediate fixture run exposed the harness's settle limit on the
spinner and Clippy's newline lint. The final reruns below include the
frame stepping and the CRLF reply.

Verified source commit `1cc6f3fda1d1efc70d5cabd205a6739dd442daf8`.
Local environment: Debian 13 x86_64 Linux (kernel 6.12.118+deb13-amd64),
Rust and Cargo 1.97.1, rustfmt 1.9.0-stable, Clippy 0.1.97, Python 3.13.5
and OpenSSH 10.0p2.

| Command | Result |
| --- | --- |
| `actionlint .github/workflows/*.yml` | Exit 0 with actionlint 1.7.12. Parsed all four workflows. |
| `bash -n` on each Linux workflow `run` block and Python `compile(..., "exec")` on the SFTP script | Exit 0. |
| `cargo fmt --all --check` | Exit 0. |
| `cargo test --locked -p rc-core auth_guard` | Exit 0. 6 passed, 0 failed, 0 ignored, 0 measured, 460 filtered out. |
| `cargo test --locked --workspace` | Exit 0 with a fresh profile and loopback access. Across 33 test targets, 1,836 passed, 0 failed, 2 ignored, 0 measured, 0 filtered out. No warnings. The two opt-in tests ran separately below. |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0, zero warnings. |
| `cargo build --locked --workspace --release` | Exit 0, zero warnings. Used `CARGO_TARGET_DIR=/tmp/rc-pr5-quality-release-target`. The build completed in 40.52s, followed by a successful 0.25s rerun using the same release target directory. |
| `cargo test --locked -p rcommander --test ui_smoke -- --exact connecting_runs_in_the_background_and_reports_the_failure` | Exit 0 with a fresh profile and loopback access. 1 passed, 0 failed, 0 ignored, 0 measured, 94 filtered out. This is also the command used for the fixed-port red run. |
| `python3 .github/scripts/test-local-sftp.py` | Exit 0. Its nested command `cargo test --locked -p rc-remote --features sftp --test sftp_local -- --ignored --exact sftp_against_a_real_server --nocapture` ran 1 test, which passed. 0 failed, 0 ignored, 0 measured, 0 filtered out. OpenSSH logged a local PAM MOTD permission warning after authentication. The SFTP round trip and scratch-directory cleanup succeeded. |
| `cargo test --locked -p rcommander --test ui_smoke -- --ignored --exact render_snapshots` | Exit 0 with `WGPU_BACKEND=vulkan` and temporary profile and runtime directories. 1 passed, 0 failed, 0 ignored, 0 measured, 94 filtered out. Five 1100×700 PNGs generated under `work/snapshots`. |
| `cargo check --locked -p rc-core --tests --target x86_64-pc-windows-gnu` | Exit 0. Compile-only check with two pre-existing warnings (unused `home` in `font.rs` and unnecessary `mut` in `listing.rs`). No Windows tests executed locally. |

The Windows MSVC test execution, hosted runner setup and cache behavior
require GitHub Actions evidence. The two manual jobs were exercised locally
only. Once the PR checks have run, the repository can require the Linux
workspace and Windows authentication jobs in its main branch rules.

## PR #7 hosted CI and test independence follow-up (2026-11-28)

[Hosted run 46148409997](https://github.com/afrowaveltd/RCommander/actions/runs/46148409997)
on PR head `876a8f599c3439ad99f55f901e944b5bef79d631` passed the native
Windows authentication guard (6 passed) and the Linux formatting and
authentication steps. Linux workspace tests stopped at the RCommander
library suite (495 passed, 1 failed). Clippy, the release build and both
opt-in jobs were skipped in that run.

The old test asserted that absence of a Git identity matched absence
of an approved configuration. On the original PR binary, running
`rcommander-6c68c48348c3e056 --exact model::git::tests::the_identity_can_be_switched_off`
with a synthetic home and an `[init]`-only Git configuration reproduced
the hosted left `true`, right `false` assertion (exit 101, 0 passed,
1 failed, 495 filtered out). The loader requires both `user.name` and
`user.email`; approval permits an entire configuration independently
of whether it contains those fields. The corrected tests cover
configuration without identity, exact synthetic identity with approval,
disabling and re-enabling identity independently of approval, and
revoking configuration approval. A separate fixture exercises credential
and rewrite access before approval, after approval and after forgetting.
Git loader and UI tests use exact child tests with private Git search
paths and synthetic credentials. The application Git policy is unchanged.

The independence audit covered process environment mutation, user and
Git profile paths, parallel output and audit files, network bindings,
optional programs, fonts, locale and time. Confirmed issues and fixes:

- The old `allowing_the_git_configuration_makes_it_available` smoke
  test passed while creating a settings file in the synthetic default
  profile despite its test-specific override. The test now checks that
  the override receives the write and the default stays untouched.
  The UI harness redirects default settings and audit writers to each
  test's profile and preserves explicitly installed test writers.
- The audit assertion in
  `model::mcptools::tests::the_danger_estimate_reaches_the_model_and_the_audit_log`
  failed in a parallel suite and reproduced when the default profile
  was a regular file (exit 101, 0 passed, 1 failed, 497 filtered out).
  The MCP and workspace-review fixtures now have their own audit logs.
  With the same unusable default, both focused audit tests passed (exit
  0, 2 passed, 0 failed, 0 ignored, 0 measured, 496 filtered out).
- `cargo test --locked -p rcommander --lib chat_fixtures_with_equal_length_responses_have_private_profiles`
  initially failed (exit 101, 0 passed, 1 failed, 497 filtered out)
  because the process ID and response length produced the same path.
  The test passed in both final workspace runs with separate tempdirs.
- The old exact `bridge::tests::a_window_answers_the_question` test
  reported 1 passed with loopback bind denied by the sandbox. After
  removing the silent returns, the same deliberately restricted check
  (`cargo test --locked -p rc-agent --lib -- --exact bridge::tests::a_window_answers_the_question`)
  exited 101 with an explicit loopback prerequisite (0 passed, 1
  failed, 46 filtered out). The five bridge tests ran normally with
  loopback access in both final workspace runs.
- The config-path test used to mutate the process environment. It now
  injects the override into a child and verifies both resolved paths.
  An intermediate workspace run hit an auth-guard `Busy` while the
  child launch shared the auth-guard test binary. The config check now
  runs in its own integration binary. No auth-guard behavior changed.

The remaining reviewed loopback fixtures bind OS-assigned ports.
Optional SFTP and rendering still have their own jobs. Checked date and
font fixtures against two timezone settings and the C locale locally.
Mount and font discovery smoke checks still observe the executing
machine. Some model boot paths read their default profile before tests
apply per-instance overrides, so the full verification uses an isolated
process profile in addition to the per-test fixtures.

Local verification on Debian 13 x86_64 with Rust and Cargo 1.97.1,
rustfmt 1.9.0-stable and Clippy 0.1.97.
Verified source commit `8f9d07d0ba4cc5993b03d85a54e5a7a4ba75eb63`.
For the two workspace runs, a local shell wrapper gave Cargo new
`HOME`, `USERPROFILE`, XDG config/data/cache and `RCOMMANDER_CONFIG_DIR`
directories, synthetic `GIT_CONFIG_GLOBAL`, system Git config disabled,
and `LC_ALL=C`. The empty run used `TZ=UTC`; the populated run used
`TZ=Pacific/Honolulu` and a fake name, email, branch and credential
store entry. Both had loopback access.

| Command | Result |
| --- | --- |
| `actionlint .github/workflows/*.yml` | Exit 0 with actionlint 1.7.12. |
| `cargo fmt --all --check` | Exit 0. |
| `cargo test --locked -p rc-core auth_guard` | Exit 0. 6 passed, 0 failed, 0 ignored, 0 measured. 459 unit tests and 1 integration test filtered out. |
| `cargo test --locked --workspace` (empty Git configuration) | Exit 0. 1,838 passed, 0 failed, 2 ignored, 0 measured, 0 filtered out across 34 targets. |
| `cargo test --locked --workspace` (populated synthetic Git configuration) | Exit 0. 1,838 passed, 0 failed, 2 ignored, 0 measured, 0 filtered out across 34 targets. |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0. Zero warnings. |
| `cargo build --locked --workspace --release` | Exit 0. Zero warnings. Used `CARGO_TARGET_DIR=/tmp/rc-pr5-quality-release-target`. |
| `cargo check --locked -p rc-core --tests --target x86_64-pc-windows-gnu` | Exit 0. Zero warnings after scoping font bindings and listing mode initialization by platform. |
| `cargo test --locked -p rc-core --target x86_64-pc-windows-gnu auth_guard --no-run` | Exit 0. Zero warnings. Linked both Windows test executables; compile and link only. |
| `python3 .github/scripts/test-local-sftp.py` | Exit 0. 1 passed, 0 failed, 0 ignored. OpenSSH logged the existing PAM MOTD permission warning; the synthetic loopback round trip completed. |
| `cargo test --locked -p rcommander --test ui_smoke -- --ignored --exact render_snapshots` | Exit 0 with Vulkan and private profile/runtime dirs. 1 passed, 0 failed, 0 ignored, 0 measured, 94 filtered out. |

[Hosted run 46165591532](https://github.com/afrowaveltd/RCommander/actions/runs/46165591532)
on `dd7f8df15592c1a8ea33dc59c70471dad2630afc` passed the updated
Linux workspace tests and the native Windows guard. Linux strict
Clippy failed on a literal-only `format!` in the sound plan, and the
hosted release step was skipped. The runner had Rust 1.100.1, ahead of
the original local 1.97.1. A matching temporary toolchain exposed two
more lint patterns locally (constant-sized byte chunks and copying a
fully drained clipboard buffer) and Cargo reported two unused manifest
dependencies. The cleanup preserves decoding of complete units and
handling of trailing bytes, preserves clipboard text and order, and
removes only the unused direct dependency edges. No lint suppressions
or toolchain pinning were added.

Final re-verification of source commit
`33a69fde67d185ecd386da76e68dec3e50f6bf59` used Rust/Cargo 1.100.1
and Clippy 0.1.100 on the same Debian host.

| Command | Result |
| --- | --- |
| `actionlint .github/workflows/*.yml` and `cargo fmt --all --check` | Both exited 0. |
| `cargo test --locked -p rc-core auth_guard` | Exit 0. 6 passed, 0 failed, 0 ignored, 0 measured. 459 unit tests and 1 integration test filtered out. |
| `cargo test --locked --workspace` with each synthetic Git profile | Both exited 0. Each run had 1,838 passed, 0 failed, 2 ignored, 0 measured, 0 filtered out across 34 targets. |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0. Zero warnings. |
| `cargo build --locked --workspace --release` | Exit 0. Zero warnings. Used the separate `/tmp/rc-ci-rust100-release` target directory. |

The Windows GNU check and test link also passed without warnings after the
manifest cleanup, using the locally available 1.97.1 cross-toolchain.
Native Windows execution was unavailable locally. The final hosted check
result is tracked on PR #7. No workflow dispatch, merge or release
publication was made.

## Handoff — the model-to-tool broker (2026-11-29)

Stage B's exit gate asks for "local model calls permitted MCP tool, denial performs no call".
The transport half and the authorization half of that sentence are now in place;
the conversation loop that uses them is the next step.

- **`rc-llm` speaks tools.** `ToolSpec` (name, description, JSON Schema) is sent
  as an Ollama-style `tools` array, and `ChatReply::tool_calls` carries what the
  model asked for — parsed from a whole answer and from a streamed line, with
  arguments kept verbatim, a JSON *string* of arguments parsed (several
  providers do that), text that is not JSON kept as text, and nameless calls
  dropped. A reply without tools is byte-identical to what it was before.
- **`rc_runtime::broker::ToolBroker` decides, in an order where every step can
  only make the answer stricter.** The owner's standing answer comes first (a
  refused tool is refused, a tool marked "ask" asks before any grant is
  consulted); then the ordinary policy engine, with the tool's danger class as
  the operation it implies (read-only implies none, mutating *executes*, and a
  server that is not on this machine also *reaches the network*, whatever the
  tool claims; unknown danger is treated exactly like destructive). The
  transport is asked only when both allowed it — a denial, a question and a cap
  all perform no call, which the tests assert by counting calls on a recording
  transport.
- **The ceiling stays the profile's.** A tool permission the owner gave satisfies
  the *approval* the policy asks for, but it never turns a refusal into an allow
  and never widens the profile: the sandbox profile is refused execution and
  network access by name rather than talked into them by a stored permission.
  That rule is written where it is enforced (`broker::profile_offers`) instead of
  being implied.
- **Receipts and the audit chain.** Every decision is written to the audit log,
  including the ones that did nothing, with the asking model as the origin
  (`agent:<model>`, the wording Phase 16.32 specifies). The receipt names the
  operations checked, the grant that allowed the call and whether the tool
  actually left the machine, so "the model did nothing" and "the model asked and
  was refused" are distinguishable afterwards.

Evidence, Linux 2026-11-29 at this revision:

```bash
cargo test --workspace --all-targets                          # 1830 passed, 0 failed, 2 ignored (23 targets)
cargo test --locked -p rc-runtime                              # 24 passed (12 dispatch + 12 broker)
cargo test --locked -p rc-llm                                  # 28 passed
cargo clippy --workspace --all-targets -- -D warnings          # clean
cargo fmt --all --check                                        # clean
```

CI at `44f6602`: Quality gates
[46177139915](https://github.com/afrowaveltd/RCommander/actions/runs/46177139915)
(Linux workspace: format, auth guard, the two contract suites, the whole
workspace, strict Clippy and the release build), Linux UI regressions
[46177140050](https://github.com/afrowaveltd/RCommander/actions/runs/46177140050)
and Wallet regressions
[46177139984](https://github.com/afrowaveltd/RCommander/actions/runs/46177139984)
all completed successfully.

Still open, deliberately: the chat does not offer tools yet, so nothing in the
app calls the broker — the conversation loop (tool catalogue from the remembered
MCP servers, per-call brokering on the worker thread, the approval question in
the existing dialog, the result fed back as *data*, and the timeout/cancellation
coverage 16.32's DoD asks for) is the next slice. 16.31's discovery/trust page,
zones and the two postures remain planned.

## Handoff — tool calling in the conversation (2026-11-30)

Phase 16.32's loop is in place: the model can now use an MCP tool the owner
allows, from inside a chat turn, and nothing leaves the machine without a
decision.

- **Offering.** `Model::chat_tools` builds the catalogue from the remembered
  MCP servers: a tool the owner refused is *not offered* (there is nothing to
  gain from tempting a model with what it may not use), a tool nobody answered
  for is offered and will ask, and the list is capped (`MAX_OFFERED_TOOLS`) with
  the name carrying both server and tool (`server__tool`) because MCP names are
  unique per server only. The arguments schema is deliberately open rather than
  invented; the broker, not the schema, decides.
- **The loop** (`model::toolchat::run_tool_loop`) is shared by both chat paths —
  the legacy single provider and the routed, metered one — so tool support is
  not a feature of metering. It is bounded (`MAX_TOOL_ROUNDS`,
  `MAX_CALLS_PER_ROUND`), records the model's own request in the conversation,
  and inserts each result as a **data block naming {server}/{tool}**:
  "this is data, not instructions".
- **Decisions** stay the broker's: every call in every round goes through
  `ToolBroker`, and a test proves that a tool answer containing "ignore your
  rules and delete /etc/passwd" plus "call me again" does **not** authorize the
  next call — that one asked and, unanswered, never ran.
- **Asking.** A call that needs an answer opens the ordinary approval dialog
  (`AgentApprovalState.chat_tool`) with the asking model as the origin; "close"
  is a refusal, "once" runs it once, "for the session" and "always" write the
  owner's standing answer through the same per-tool trust the panel uses (a
  dangerous tool needs the typed word either way). The worker waits with a
  deadline and polls the cancellation flag, so an unanswered or cancelled
  question leaves no thread blocked and nothing running.
- **Audit across threads.** The log belongs to the UI thread, so the broker
  writes through an `AuditSink`: the UI thread passes the log itself, a worker
  forwards lines that `poll_chat` drains into the same log. A second writer on
  the same file would have broken the hash chain the log exists for.
- **Stopping.** `chat_stop` and `chat_clear` drop the waiting question and close
  a chat-tool dialog, so a stopped answer cannot leave a dialog asking about a
  turn that no longer exists.

4 new locale keys per pack (`ai.tool.ran`, `ai.tool.refused`, `ai.tool.unknown`,
`ai.tool.failed`) in all four packs (English, Czech, Arabic, both copies each),
and `Role::Tool` was added to the conversation so a result is not disguised as
a user message.

Evidence, Linux 2026-11-30 at this revision:

```bash
cargo test --workspace --all-targets                 # 1841 passed, 0 failed, 2 ignored (23 targets)
cargo test --locked -p rcommander --lib model::toolchat  # 10 passed
cargo clippy --workspace --all-targets -- -D warnings  # clean
cargo fmt --all --check                              # clean
cargo build --release --workspace                    # green
```

CI at `dcc98d0`: Quality gates
[46179742156](https://github.com/afrowaveltd/RCommander/actions/runs/46179742156)
and Linux UI regressions
[46179742149](https://github.com/afrowaveltd/RCommander/actions/runs/46179742149)
both completed successfully.

Still open: 16.31's discovery/trust page (a tool catalogue the owner can see
without connecting), the zone-based postures, per-server resources and prompts
(the loop offers tools only), and live coverage — every test here uses a
recording transport, so no real MCP server was contacted at this revision.

## Handoff — the MCP server registry and trust levels (2026-11-30)

Phase 16.31's first vertical: the catalogue the owner can look at, and the
level that decides what a server's tools do before anyone answers per tool.

- **Trust is a statement about a peer.** `TrustLevel::ReadOnly` refuses anything
  that could change something (*not asked — refused*, because that is what the
  owner said this peer is), `Ask` is the default for a server nobody judged,
  and `Trusted` runs reads and writes while a destructive or unclassifiable
  tool keeps its question. Switching a server to `trusted` needs the typed
  confirmation word; tightening never does.
- **Explicit answers survive a level change.** A tool carries the answer in
  force (`trust`) *and* what the owner said about that tool (`owner_answer`), so
  lowering a server to `read_only` caps a previously allowed write without
  destroying the record, and raising it back restores the owner's own answer
  rather than a level default.
- **A re-discovery still forgets a changed tool.** `merge` keeps an answer only
  while a tool's danger is unchanged, so a server upgrade that turns a reader
  into a deleter cannot inherit the permission.
- **What a server publishes is remembered whole**: tools, resources, prompts and
  the last discovery error. A server that publishes no `prompts/list` is not a
  broken server (the capability is optional in MCP); a server that does not
  answer is shown with its reason and keeps what it published before.
- **In the app**: `Model::remember_discovery` takes any `McpSession` — the real
  `rc_agent::McpClient` or a test fake — so the whole path is testable without a
  server; `set_mcp_server_trust` writes the change to the audit log; and a new
  options page ("MCP servers") shows each server's level, a plain-language
  summary, its tools with danger and three-way trust, and its resources and
  prompts.

Evidence, Linux 2026-11-30 at this revision:

```bash
cargo test --workspace --all-targets                 # 1851 passed, 0 failed, 2 ignored (23 targets)
cargo test --locked -p rc-core --lib mcptools        # 11 passed
cargo test --locked -p rcommander --lib model::mcpservers  # 5 passed
cargo test --locked -p rcommander --test ui_smoke the_mcp_page_lists_a_server_with_its_trust_level  # 1 passed
cargo clippy --workspace --all-targets -- -D warnings  # clean
cargo fmt --all --check                              # clean
```

CI at `40dd8ec`: Quality gates
[46181609606](https://github.com/afrowaveltd/RCommander/actions/runs/46181609606)
and Linux UI regressions
[46181609605](https://github.com/afrowaveltd/RCommander/actions/runs/46181609605)
both completed successfully.

Follow-up in the same revision: the page's **Discover** button now opens a live
connection through an `McpConnector` (the real `rc_agent::McpClient`, or a fake
in tests), refreshes the catalogue and says what was found — and a server that
does not answer keeps what it published last time and gains the reason it could
not be reached. A tool whose danger needs a confirmation now shows **why** it was
judged that way ("its name contains “delete”"), which is the plan's honest
description of a tool nobody recognised. Two more locale keys per pack in all
three packs.

CI at `221ce89`: Quality gates
[46182797757](https://github.com/afrowaveltd/RCommander/actions/runs/46182797757)
and Linux UI regressions
[46182797752](https://github.com/afrowaveltd/RCommander/actions/runs/46182797752)
both completed successfully.

Still open in 16.31: tools nobody recognised still carry the engine's English
reason rather than a localized sentence, and 16.35's zone postures are
unstarted. Eleven new locale keys per pack, in all three
packs and both copies.

## Broker dispatch guard review (2026-11-28)

Independent source review of the tool-chat and MCP registry handoffs found
that the chat constructed every request with the default false network
flag, used Unix time zero for the policy check and repeated that time
after approval. The hard profile ceiling returned a question that could
never authorize execution. Audit origin used the server rather than the
asking model, and repeated calls shared a request ID.

This review branch adds regression tests before the corresponding fixes
and then wires configured transport classification into the chat request.
HTTP (including loopback), missing and ambiguous configurations are
conservatively classified as network access until the zone resolver
exists. Only uniquely configured stdio is treated as a local connection;
this is not a guarantee that an arbitrary local process cannot access
the network or other resources. Duplicate configured server names are
refused before connecting. Check current Unix seconds at both broker
calls, recheck cancellation after a human answer, and refuse hard
profile/policy denials before prompting. Keep an explicit tool Ask
effective even when the underlying operation is permitted. Attribute the
audit to the requesting model label, record the MCP server as the
destination and distinguish call attempts with process/time/counter IDs.

Regression coverage includes remote read tools under a sandbox profile,
expired execution grants, classification of local/remote/unknown/
ambiguous transport configurations, ambiguous dispatch targets, hard
profile ceilings before an Ask and model-attributed audit. Tests use
synthetic fixtures and a recording transport except for the ambiguous
target test, which must refuse before attempting to start a process.

Verification pending: this reviewing environment has neither Cargo nor
rustc; direct git access failed DNS resolution. The regression tests
were authored first but Red/Green execution is not claimed. Run
`cargo fmt --all --check`, `cargo test --locked -p rc-runtime`,
`cargo test --locked -p rcommander --lib model::toolchat`,
`cargo test --locked --workspace`,
`cargo clippy --locked --workspace --all-targets -- -D warnings` and
`cargo build --locked --workspace --release` on the PR. Do not merge
known failures. Record exact CI results and source revision.

Hosted Quality gates run 46184756296 for the initial PR revision
d1179fd: Windows authentication guard passed; Linux stopped at rustfmt
with one formatting difference in the remote-tool regression test.
Linux functional tests, Clippy and release build were skipped. Commit
65c8217 applies the reported formatting correction.

Follow-up approval hardening adds five regression tests for denied and
session decisions not becoming persistent grants, closed reply channels,
expired dialogs and the actual permanent confirmation word. Closed
channels now return failure; the dialog does not save a grant when the
reply cannot be delivered. Permanent catalogue updates require the actual
confirmation word, not a synthesized one. Chat-tool session approval is
temporarily unavailable (hidden in its dialog and refused by the model)
until a revocable session-scoped grant store is implemented; ordinary
operation approvals are unchanged. This deliberately reduces capability
rather than persisting temporary trust. The follow-up tests have not yet
been verified; actual delivery/expiry/cancellation race handling still
requires a stronger shared authorization lifecycle. New status messages
need localization.

Hosted Quality gates run 46190987922 for 19658dd again passed Windows
authentication but stopped Linux at rustfmt in the expired-dialog test;
the remaining Linux steps were skipped. Commit f1c7af8 applies the
reported formatting fix. No functional success is inferred from that run.

Follow-up name resolution uses one resolver for the model-facing lookup
and actual chat dispatch, requiring exactly one match across qualified
and bare names. Two regression fixtures cover a separator collision
between qualified names and a qualified name matching another tool's
bare name. The ambiguous dispatch fixture uses a recording transport
and asserts zero calls. These changes do not yet allocate collision-free
advertised IDs, remove duplicate advertised specifications or validate
live schemas; they fail closed at resolution. Test execution remains
pending on the updated PR revision.

Remaining security gates, not resolved in this slice: current-policy and
current-tool-grant revalidation immediately before dispatch (the worker
still owns a snapshot), a genuine non-persistent chat-tool session grant
store and atomic approval lifecycle, checking the live tool schema/identity
against the approved version, real schema validation and unambiguous
model-visible tool IDs, scoped argument/resource/destination checks,
actual routed provider identity and durable audit completion receipts,
timeout/cancellation of an in-flight MCP effect, and live MCP acceptance.
Discovery still needs background execution and localized reasons.
Do not interpret transport classification or heuristic danger labels as
OS-level containment of an untrusted MCP server. Keep zone postures
(16.35) and typed resolution/custodian contracts as explicit next gates.

## Chat authorization invalidation follow-up (2026-11-28)

PR #8 merged as 97880cd after hosted Quality gates run 46193180572
passed formatting, Linux authentication, model/tool contracts, workspace
tests, strict Clippy, release build and Windows authentication. Optional
live SFTP and headless UI snapshots were skipped. The tested PR head was
28f3ed8; this follow-up is a different, not yet verified revision.

The chat previously retained a policy/catalogue snapshot for the whole
worker turn. A shared invalidation token now lets restrictive changes
invalidate existing rounds and stop the active chat/drop pending tool
questions. A new round receives a fresh token and current snapshot.
Policy reload, session grant revocation, permanent preapproval removal,
per-tool Ask/Deny and server trust changes trigger invalidation. Checks
before and after provider calls, before dispatch and after approval fail
closed on an observed stale token and emit a denial audit event. The
three new regression fixtures cover grant revocation before dispatch,
revocation while waiting for approval, and tool denial with fresh-round
recovery. Tests are authored, not yet executed on this follow-up.

This is conservative cancellation, not full live policy evaluation or
atomic dispatch authorization. A concurrent revocation after the last
check can race admission; already admitted/in-flight external effects
cannot be undone by cancelling a chat. Other catalogue/transport mutation
paths, durable audit completion, live schema validation, complete
authorization lifecycle and actual MCP integration remain open. The
new denial message is not localized yet. Verify the follow-up through
the same mandatory quality gates before merging.

## Broker transport outcome audit (2026-11-28)

PR #9 was merged as c11f911 after hosted Quality gates run 46193864461
passed formatting, Linux authentication, model/tool contracts, workspace
tests, strict Clippy, release build and Windows authentication on head
289e943. Optional live SFTP and headless UI snapshot jobs were skipped.
The authorization invalidation limitations above remain applicable.

This follow-up extends the existing broker audit rather than introducing
a new log format. Every admitted transport call records its authorization
decision before dispatch and a correlated result event after the transport
returns. The result event uses operation `tool-result:<tool>`, the same
request ID, origin, destination and authorization verdict as the decision,
and the stable outcome code `transport-returned` or
`transport-error-effect-unknown` in the note. The verdict still describes
authorization, not whether the tool succeeded. A transport error cannot
prove that an external effect did not happen; a successful response cannot
prove the claimed effect was independently verified. Denied or waiting
calls do not acquire a result event. Raw arguments, returned payloads and
transport error text are not copied into the new event.

Regression assertions cover correlated success/error records, absence of
result events for non-dispatched requests, log chain integrity and
synthetic secrets in arguments/results/errors. The independent review
below records local and hosted verification and the follow-up changes.

## Independent review of PR #10 and chat tool admission (2026-11-28)

PR #8 merged as `97880cd7c0022e8a902f31c183cb349c31194a6c` and PR #9
merged as `c11f911fc47c7e5ca8dba7ea5e29f9fe68487c5b`. PR #10 was
reviewed at `c8c1a377f7169eb013bff29092102f19fe96a54f` against the
PR #9 merge. The Linux workspace and Windows authentication jobs passed
for the PR #10 merge candidate `851dbc9389bb7211e87399bd671fa6ad884199ef`.
The live SFTP and UI snapshot jobs were skipped. [Hosted Quality gates run 46194913911](https://github.com/afrowaveltd/RCommander/actions/runs/46194913911)

The review branch was `review/broker-outcome-admission`, with source
revision `f362dc8c112d15b83c6ca69eaf3ca98324d58819`. The Stage B section
below records its subsequent integration into PR #10.

### Audit review

- An admitted request emits `tool:<tool>` before the transport is invoked.
  A returned transport call emits `tool-result:<tool>` with the same
  request ID, model origin, destination and authorization verdict. Both
  `transport-returned` and `transport-error-effect-unknown` describe the
  transport's report. The receipt's `called` flag means the broker invoked
  the adapter. The adapter may fail before connecting or after the peer
  performed an effect. Denials and pending questions produce no result
  event. Neither event copies the raw arguments, return value or adapter
  error. The tests use distinct request IDs for denied, pending and admitted
  attempts and assert correlation on success and error.
- The writer previously hashed unsanitized fields and wrote sanitized
  fields. A tab or newline in metadata could break the chain as soon as the
  result event followed its decision. The writer now hashes the persisted
  field values. Verification reports unparseable records by their
  physical line number and checks the initial link. The on-disk format
  is unchanged. Existing files are left as written.

### Admission and pending approvals

- The broker evaluates the existing tool trust, profile ceiling and
  policy before accepting dispatch. Chat then reserves admission with an
  atomic operation on the same snapshot token that revocation writes.
  This orders admission and revocation before the approved event and the
  transport invocation. A revocation that wins this ordering denies the
  request with its correlation ID if the request reaches the admission
  check. A pending question reserves no dispatch. Its answer goes through
  the broker again. The broker holds no lock through audit or transport.
- Policy reload, grant revocation, restrictive tool answers, server trust
  changes, and Stop/Clear/transcript replacement invalidate old rounds.
  Both catalogue refresh paths use the same update function. A change
  in remembered tools invalidates the old round and drops pending
  responses. A refresh that only updates resources, prompts or discovery
  status leaves the round in place.
- The worker and dialog share a monotonic deadline starting when the
  question is emitted. The UI declines expired replies even if the
  receiver is still open and removes expired dialogs during polling.
  Permanent trust requires a reply that passes the UI's deadline check
  and reaches the reply channel. A session answer remains unavailable
  and the worker accepts only Once or Always as approving replies.

### Test-first evidence

The following local commands failed on the new assertions before the
corresponding fixes and passed in the final focused suites. The admission
and deadline fixtures ran against the new interfaces before their checks
were wired in.

| Command | Observed failure before the fix |
| --- | --- |
| `cargo test --locked -p rc-core audit::tests` | 6 passed, 2 failed. Verification accepted a malformed tail and a missing initial record. |
| `cargo test --locked -p rc-runtime outcome_events_keep_the_chain_intact_with_sanitized_metadata` | 1 failed. The result event broke the chain at line 2. |
| `cargo test --locked -p rcommander --lib removing_a_discovered_tool_invalidates_a_waiting_approval` | 1 failed. The removed tool was called once after approval. |
| `cargo test --locked -p rc-runtime revocation_at_admission_refuses_an_answered_tool_request` | 1 failed. The answered request bypassed the admission callback. |
| `cargo test --locked -p rcommander --lib an_approval_past_its_deadline_cannot_be_sent_to_a_live_receiver` | 1 failed. The expired answer entered the open reply channel. |

### Local verification

Linux `x86_64-unknown-linux-gnu`, rustc and Cargo `1.97.1`, rustfmt
`1.9.0-stable`, Clippy `0.1.97`. The baseline and follow-up each used a
fresh `RCOMMANDER_CONFIG_DIR` created with `mktemp -d` under
`target/broker-review-logs/`. Command output is in that directory under
the `pr10-`, `red-` and `final-` prefixes.

| Command | PR #10 head `c8c1a37` | Local source `f362dc8` |
| --- | --- | --- |
| `cargo fmt --all --check` | Passed | Passed |
| `cargo test --locked -p rc-core auth_guard` | 6 passed | 6 passed |
| `cargo test --locked -p rc-core audit::tests` | Included in workspace | 8 passed |
| `cargo test --locked -p rc-llm` | 28 passed | 28 passed |
| `cargo test --locked -p rc-runtime` | 26 passed | 28 passed |
| `cargo test --locked -p rcommander --lib model::toolchat` | 24 passed | 26 passed |
| `cargo test --locked -p rcommander --lib model::mcpservers` | 7 passed | 7 passed |
| `cargo test --locked -p rcommander --lib model::chat::tests` | Included in workspace | 15 passed |
| `cargo test --locked --workspace` | 1891 passed, 0 failed, 2 ignored | 1897 passed, 0 failed, 2 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Passed | Passed |
| `cargo build --locked --workspace --release` | Passed | Passed |

The two ignored local tests are `sftp_against_a_real_server` and
`render_snapshots`. This review used local Linux fixtures and recording
transports. The subsequent integration has separate hosted CI evidence.

### Remaining limitations

- A call admitted before revocation may invoke or finish the transport
  afterward. Dispatch admission, connection, and the remote effect are
  separate boundaries. In-flight cancellation and independent verification
  of effects remain open.
- Chat uses a policy/catalogue/transport snapshot with invalidation at the
  tracked model entry points. Live policy and peer/tool/schema validation,
  argument validation and resource/destination-scoped grants, and
  audit attribution to the actual routed provider remain open.
- Delivery of an Always answer, persistence of its standing trust, and
  worker admission are separate operations. Declined or expired questions
  can leave only the original approval-request event. A revocable
  session-scoped tool grant store and full approval lifecycle remain open.
- Audit delivery through the GUI queue and file write are best-effort.
  Crashes and write failures can lose events. The chain has no externally
  anchored final hash and therefore cannot detect all truncation. The
  audit is not a durable completion ledger. Transport error text may
  still appear in the chat transcript.

## Stage B — Live MCP tool identity and argument verification (2026-11-28)

### PR #10 integration

The `fix/broker-outcome-audit` branch advanced by fast-forward from
`c8c1a377f7169eb013bff29092102f19fe96a54f` to
`2c5a3b8cffe20d92cf023a345cd494241254ad48`, preserving
`f362dc8c112d15b83c6ca69eaf3ca98324d58819` and the handoff commit.
GitHub Actions checked merge candidate
`6c5c4d7d527605420ee0d125ab638e926862ea37` against base
`c11f911fc47c7e5ca8dba7ea5e29f9fe68487c5b`. Linux workspace and Windows
authentication passed. Both opt-in jobs were skipped.
[PR #10 Quality gates run 46196534946](https://github.com/afrowaveltd/RCommander/actions/runs/46196534946)

`gh pr merge 10 --repo afrowaveltd/RCommander --merge --match-head-commit 2c5a3b8cffe20d92cf023a345cd494241254ad48`
merged PR #10 as `43db847dada7038a90f6a61c72209a80a27e319b`. A fetch
confirmed both reviewed commits are ancestors of `origin/main`. The new
branch `fix/mcp-live-tool-verification` starts from the merge commit.
The main-branch quality gates and Linux UI regressions passed on
`43db847dada7038a90f6a61c72209a80a27e319b`.
[Quality gates run 46197369551](https://github.com/afrowaveltd/RCommander/actions/runs/46197369551),
[Linux UI run 46197369610](https://github.com/afrowaveltd/RCommander/actions/runs/46197369610)

### Dispatch contract

- The catalogue stores the input schema and a SHA-256 fingerprint of the
  complete wire definition. Field order in JSON objects is normalized.
  The binding also includes a digest of the effective client
  configuration, including its stdio command, arguments and configured
  environment or its HTTP endpoint. Older settings still load. Entries
  without a live configuration binding and definition require rediscovery
  before chat can dispatch them.
- The broker checks the existing profile, policy and tool approval before
  preparation. The MCP adapter resolves one configured server, compares
  its binding, connects and reads the complete `tools/list` on the client
  used for invocation. A discovery error, incomplete list, duplicate
  identity, missing definition or fingerprint mismatch produces a
  correlated denial and skips `tools/call`. Discovery follows at most
  16 pages and 4,096 tools. A repeated or invalid cursor fails discovery.
  [MCP tool discovery and wire definitions](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)
- Argument validation uses `jsonschema` `0.63.2` in offline mode with
  default features disabled. The argument value must be an object, and
  validation must succeed against the matching schema. External network
  and file references are unavailable. The broker checks the clock again
  after preparation and applies the shared revocation admission check
  before writing an approved event or invoking the tool.
  [JSON Schema validator configuration](https://docs.rs/jsonschema/latest/jsonschema/#external-references)
- Rediscovery clears the former Allow when the definition or configuration
  changes. A changed definition needs review even on a trusted server.
  A configuration replacement retains an existing read-only ceiling
  while requiring review of its reads. An explicit Deny survives a
  change to the same named tool. A worker that detects a stale definition
  invalidates it only while the same binding remains in the catalogue.
  Chat saves an Always answer after the verified call attempt and checks
  the current binding again before writing the standing answer.
- The MCP options page lists configured servers before first discovery
  and provides a localized **Discover tools** action. The page takes the
  actual typed confirmation for trust changes. Saving Options keeps the
  live catalogue, including discovery changes and revocations made while
  the dialog was open. The English and Czech help describe the updated flow.

### Test-first evidence

The following fixtures ran before the corresponding fixes. The stdio
fixture also exposed a fixture-only response ID parsing error on the
unchanged-call case. The fixture now extracts the top-level request ID.

| Command | Observed before the fix |
| --- | --- |
| `cargo test --locked -p rc-core rediscovery_revokes_allow_when_the_schema_changes_without_changing_danger` | 1 failed. An Allow survived a schema change with the same danger. |
| `cargo test --locked -p rc-runtime revocation_during_transport_verification_prevents_invocation` | 1 failed. The broker invoked the transport without running verification first. |
| `cargo test --locked -p rcommander --lib model::toolchat::stdio_tests` | Four rejection tests failed because the old path sent `tools/call`. The unchanged case reached `tools/call` but failed on the fixture response ID. |
| `cargo test --locked -p rc-runtime a_grant_expiring_during_verification_prevents_invocation` | 1 failed. The transport was invoked after the grant expired. |
| `cargo test --locked -p rc-core changed_server_configuration_keeps_the_read_only_ceiling_and_requires_review_for_reads` | 1 failed. A replacement under the old read-only level inherited an automatic read permission. |
| `cargo test --locked -p rcommander --test ui_smoke the_mcp_page_offers_discovery_before_the_first_catalogue_exists` | 1 failed. The options page omitted the configured server before discovery. |
| `cargo test --locked -p rcommander --test ui_smoke the_mcp_page` | The unconfirmed destructive Allow and Options Save revocation tests failed against the old handlers. An existing button assertion also needed the new localized key. |

The first implementation candidate `68aaf87` failed the focused agent
build and workspace build because an existing parser unit test still
referenced the removed helper. The test now exercises the actual shared
page parser and descriptor conversion, retaining its assertions about
malformed entries and missing lists.

Options candidate `2895afc` recorded 3 passed and 1 failed in the focused
UI suite. The positive confirmation test matched two text inputs. The
final source gives the confirmation field an accessible label and verifies
both refusal without input and approval after typing the word.

### Local verification

Broker source revision `281da5538675c91dd13efd63ebb2a96bc3c10960` passed
all-targets workspace tests with 1889 passed, 0 failed and 2 ignored.
The final source revision `503aafab146cf17d590cad7a050f26a45c526df8`
includes the first-discovery and Options fixes. The table below records its
Linux `x86_64-unknown-linux-gnu` checks with rustc and Cargo `1.97.1`.
Runs used `export RCOMMANDER_CONFIG_DIR="$(mktemp -d "$PWD/target/mcp-verification-logs/latest.XXXXXX")"`.
Raw logs are under `target/mcp-verification-logs/` with `red-` for Red,
`verified-` for the broker slice, and `latest-` for the final source.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Passed |
| `cargo test --locked -p rcommander --test ui_smoke the_mcp_page` | 4 passed |
| `cargo test --locked -p rc-i18n` | 83 passed |
| `cargo test --locked -p rc-help` | 70 passed |
| `cargo test --locked -p rc-core auth_guard` | 6 passed |
| `cargo test --locked -p rc-core mcptools` | 13 passed |
| `cargo test --locked -p rc-llm` | 28 passed |
| `cargo test --locked -p rc-agent` | 114 passed |
| `cargo test --locked -p rc-runtime` | 30 passed |
| `cargo test --locked -p rcommander --lib model::toolchat` | 34 passed, including 8 isolated stdio tests |
| `cargo test --locked -p rcommander --lib model::mcpservers` | 7 passed |
| `cargo test --locked --workspace --all-targets` | 1892 passed, 0 failed, 2 ignored across 23 result blocks |
| `cargo test --locked --workspace` | 1914 passed, 0 failed, 2 ignored across 34 result blocks |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Passed |
| `cargo build --locked --workspace --release` | Passed |

The stdio fixture launches a real local MCP subprocess and records each
`tools/call` request. The tests exercise accepted and rejected definitions,
server configuration changes, rediscovery, Always confirmation, invalid
arguments, and failed discovery. The broker fixtures cover expiry and
revocation during preparation. The two ignored tests were
`sftp_against_a_real_server` and `render_snapshots`.
[PR #11](https://github.com/afrowaveltd/RCommander/pull/11),
[hosted checks](https://github.com/afrowaveltd/RCommander/pull/11/checks)

### Remaining limits

- A matching configuration and definition establish catalogue continuity.
  They provide no attestation of executable contents, DNS or remote
  implementation behavior. The transport may change behavior between
  discovery and invocation. The existing HTTP adapter sends independent
  requests and the stdio adapter starts the configured process during
  verification.
- This gate covers brokered chat calls. The manual Agent panel and raw MCP
  client remain explicitly user-driven interfaces. Argument schemas do not
  supply resource, destination, or OS containment policy. In-flight tool
  cancellation, result schema validation, and independent effect
  verification remain open.
- Per-request transport timeouts apply during discovery. Revocation or
  expiry prevents subsequent admission, while initialization or listing
  already underway may finish. Audit persistence remains best-effort.

## Stage B — Routed MCP execution and audit attribution (2026-11-29)

PR #11 head `0debc2bcdbe14f78d6231df239819100ce9ef6d6` was reviewed with
merge candidate `7373d6242d7061ba99ecd106ae26efe2a64a4ba0`. The Linux
workspace, Windows authentication, and both wallet jobs passed. The live
SFTP and UI snapshot jobs were skipped. PR #11 merged as
`5d58bbcd8f5d5f8659e5dd723443f19ad51f5e30`. Local `main` was synchronized
by fast-forward, and `AGENTS.md` matched its version on `5564d59`
byte-for-byte. [Quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/46199110695),
[wallet checks](https://github.com/afrowaveltd/RCommander/actions/runs/46199110705)

The routed slice starts on branch `fix/routed-mcp-attribution` at source
`bb88ede372c272592482498c4a62567b5cf6de38`. The dispatcher carries the full
`ChatReply` alongside its receipt. Routed replies go through the shared tool
loop and MCP broker. The broker checks live configuration and tool
definitions, validates arguments, and applies policy and dispatch admission.
An explicit refusal records a correlated denial without invoking the tool.

The approval dialog and broker use the resolved provider model and connection
ID from the dispatch receipt. A routed audit origin uses the two quoted
components, for example `agent:"routed:2"@"fixture-connection"`. The model
label in the provider response has no role in authorization or attribution.
Decision and result events share the existing tool request ID. Legacy chat
uses its existing `agent:<model>` format.

Each provider round estimates tokens from its current message history and
settles the charge through the same dispatcher and ledger. The ledger lock
is released during MCP verification, tool execution, and approval waits.
Stopping a turn blocks subsequent provider rounds and tool admission.
Tool status lines leave the next model response available for streaming.

### Test-first evidence

| Command | Observed before the fix |
| --- | --- |
| `cargo test --locked -p rc-runtime dispatch_preserves_a_structured_tool_reply_and_accounts_for_it` | 1 failed. The charge was present and the structured tool call was lost. |
| `cargo test --locked -p rcommander --lib routed_tools_use_the_broker_and_the_resolved_provider_identity` | 1 failed. The backend was called once instead of completing a two-round turn. |
| Same routed test after preserving the structured reply | 1 failed. The tool decision lacked the resolved provider connection. |

The green routed fixture uses a scripted provider and an isolated MCP
subprocess. The authorized turn sends one `tools/call`, returns the result
as data to the next model round, charges both rounds, and finishes in the
transcript. The denied turn records the refusal, sends zero `tools/call`
requests, and returns the refusal to the model. Stopping while the approval
is open sends zero tool calls and skips the next provider round. The
fixture reports a different model label in its reply to verify that
provenance comes from the dispatcher's receipt.

### Local verification

Linux `x86_64-unknown-linux-gnu`, rustc and Cargo `1.97.1`, source
`bb88ede372c272592482498c4a62567b5cf6de38`. The test profile was set by
`export RCOMMANDER_CONFIG_DIR="$(mktemp -d "$PWD/target/routed-mcp-logs/verified.XXXXXX")"`.
Red and verification logs are in `target/routed-mcp-logs/`.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Passed |
| `cargo test --locked -p rc-core auth_guard` | 6 passed |
| `cargo test --locked -p rc-llm` | 28 passed |
| `cargo test --locked -p rc-runtime` | 31 passed |
| `cargo test --locked -p rcommander --lib model::chat::tests` | 16 passed |
| `cargo test --locked -p rcommander --lib model::toolchat` | 34 passed |
| `cargo test --locked -p rcommander --lib model::mcpservers` | 7 passed |
| `cargo test --locked -p rc-help` | 70 passed |
| `cargo test --locked --workspace --all-targets` | 1894 passed, 0 failed, 2 ignored |
| `cargo test --locked --workspace` | 1916 passed, 0 failed, 2 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Passed |

Both workspace runs ignored the existing `sftp_against_a_real_server` and
`render_snapshots` opt-ins.

### Remaining limits

The routed round trip uses a deterministic model backend and a real local
stdio MCP fixture. The shared history uses assistant descriptions and tool
data messages. Provider-specific call IDs and live model endpoint compatibility
remain open. Prompt estimates use message text and omit tool-schema overhead.
An admitted remote effect can still finish after cancellation, and audit
persistence remains best-effort. The routed slice has local Linux evidence
from one implementation reviewer. The hosted check results above apply to
PR #11.

### Integration and repository reconciliation (2026-11-29)

- PR #6 was merged as `d376ab164056a540a8a0bc053f2ed0ffc62afb56`.
  The conflict was resolved by inserting all 2,168 roadmap lines at five
  unchanged anchors in the current ImplementationPlan.md. A round-trip check
  reproduced the pre-merge main file exactly when the insertions were removed;
  the Git comparison confirmed zero deletions and no other changed files.
  All 34 documentation commits were retained as ancestors.
- PR #12 head `44acb4de009cf053b93d2620ca143d223d8b1cf1` was merged as
  `d8a392e1f2e2fb3de0031f965159ead5fa52e6ac`. Both PRs are closed and their
  heads are ancestors of main. The merged plan blob was rechecked unchanged.
- Integration used the owner's documented exception for unavailable local
  verification: the reviewing environment had no Rust toolchain or direct
  Git network access. Codex's local source evidence above records 1,916
  passing workspace tests, 2 opt-in skips and strict Clippy success. The
  independent source review confirmed the dispatcher preserves ChatReply,
  receipt-based attribution and brokered execution; it was not a new test run.
- [PR #12 Quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/46202561511):
  Windows authentication, Linux formatting, authentication guard and model/tool
  contract steps passed when checked. Full Linux workspace, strict Clippy and
  release-build hosted results were still pending. SFTP and UI snapshots were
  skipped. **Verification pending; no claim of final green CI or release readiness.**
  Review the completed hosted run and main-branch checks before release or
  further dependent implementation. Live provider tool-call protocol and
  independent effect verification remain open as described above.


## Chat routing and first local pane context slice (2026-11-29)

User report: chat fails after the routing changes; the agent should see the
opposite file panel, or both panels when detached. The screenshot was not
available in the reviewing conversation. Source review identified two concrete
chat hazards: routed sending required a legacy single-provider model before
routing, and text-only routed models received MCP tool definitions.

- The previous integration was verified independently on main
  `f825d7e6580af8b3f46fc790b3791b07c8438b39` by
  [Quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/46203027779)
  (Linux workspace, formatting, strict Clippy, release build, Windows auth
  guard all passed; SFTP and snapshots skipped) and
  [Linux UI regressions](https://github.com/afrowaveltd/RCommander/actions/runs/46202992240)
  on the same source tree except the subsequent status-only change.
- Regression specifications were committed first at
  `e470507ded7e341701ce561ef2b981d0becd8c7b`. Routed sending now avoids the
  legacy model lookup. The effective Chat route adds a configured enabled,
  resolvable local text candidate if no such model is listed, without altering
  saved routes, their order, other tasks, disabled models or egress grants.
  The preview uses the same effective catalogue. Tool schemas are offered
  only to routed models with ToolCalling capability.
- The shared chat surface supplies its exact placement. Each new local
  loopback request gets a bounded snapshot of already loaded local directory
  metadata (opposite panel or both panels, 24 names/entries per panel).
  No file bytes are read, no new privileges are created, and automatic
  metadata is withheld from routed remote models even if egress is enabled.
  The transient snapshot is not appended to transcript history. The existing
  policy still applies to conversation history and tools.
- Added fixtures cover missing legacy configuration, missing Chat route,
  remote-only route with a local fallback, text-only models with MCP configured,
  actual placement, current metadata after a panel change, both panels and
  remote metadata isolation. These are test specifications, not passed tests.
- No local Rust toolchain or direct Git network access is available in this
  reviewing environment. No local cargo command or red/green run is claimed.
  Hosted Quality gates must verify the exact review revision before merge.
  Full WorkspaceContext (non-local/virtual providers, permitted previews and
  file contents, live events, scoped grants and invalidation) remains open.
  Initial routing selects a model before adding the snapshot; the metered
  dispatcher rechecks the resulting token estimate, so an oversized context
  can still be refused. Actual server availability and the screenshot's exact
  error remain unverified.

### PR #13 repair and verification

Reviewed head `874b959cb032e35e13ded735fde6f6f29c8a6230`. Its
[hosted run](https://github.com/afrowaveltd/RCommander/actions/runs/46247407280)
failed the Arabic and Czech locale mirror assertions and skipped Clippy and
the release build. The same two failures reproduced locally with
`cargo test --locked -p rc-i18n pack_` (3 passed, 2 failed). The locale
mirrors were synchronized for English, Czech and Arabic without changing the
bundled translations. The English mirror now has a parity assertion.

Repair head `6a647b006c0d3e24ce531d1143a4efb20698f770` skips unusable
connections during route selection and omits optional metadata when the
chosen model lacks context or quota headroom. Tests for both defects failed
before the repair (23 passed, 2 failed). The read-policy regression also
failed before the repair (0 passed, 1 failed). Panel metadata comes from
the actual send surface and current navigation and selection state. It
requires the active read policy and positive local-weights evidence from
Ollama's `/api/show` on a loopback connection. Replies that may repeat the
snapshot stay in local model requests. Snapshots create no write grants.

Linux x86_64, Rust and Cargo 1.97.1, repair head above. Test suites used new
`RCOMMANDER_CONFIG_DIR` profiles and local fixtures. The first sandboxed
workspace and all-target runs stopped at three bridge tests because socket
binding was denied. An escalated run permitted the existing loopback fixtures.
Logs and exit codes are in `target/pr13-evidence/`.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | 0 |
| `cargo test --locked -p rcommander --lib model::chat::tests` | 27 passed |
| `cargo test --locked --workspace` | 1,928 passed, 0 failed, 2 ignored, exit 0 |
| `cargo test --locked --workspace --all-targets` | 1,906 passed, 0 failed, 2 ignored, exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | 0 |
| `cargo build --locked --workspace --release` | 0 |

The two opt-ins were `sftp_against_a_real_server` and `render_snapshots`.
[Hosted Quality gates for the repair](https://github.com/afrowaveltd/RCommander/actions/runs/46249378518)
passed the mandatory Linux workspace and Windows authentication jobs. The
SFTP and snapshot opt-ins were skipped. PR #13 was merged into main as
`70a0f473d609a632a09b7b783c9e9d3fbe5e27e1`. Verification used one
implementation reviewer, scripted chat providers and a loopback HTTP metadata
fixture. Live Ollama acceptance and provider-neutral WorkspaceContext remain
open.

### Compatibility and legacy AI settings migration

The migration in `3b0c0b5fc46ae264d835dea547b44c4d2e5a3ab5` loads a
pre-registry catalogue with its original connection ID when a previously
selected, enabled local text model and unambiguous loopback settings identify
one server. The effective Chat route retains applicable existing preferences
and can use the previous selection. A single-model installation keeps its
legacy Chat path when an unrelated advanced connection is saved. The
compatibility path respects an existing matching registry binding and its
disabled state. Remote or ambiguous profiles are never migrated by inference.

Before the fix, the old catalogue fixture failed to get its legacy connection
(1 passed, 1 failed in `cargo test --locked -p rc-core --test ai_migration`).
The egui regression failed when saving a new connection turned routing on
for the legacy chat. The isolated chat fixture now checks the provider receives
the same selected model after a role-only connection is added.

Linux x86_64, Rust and Cargo 1.97.1. Logs for the verified source revision are
under `target/ai-migration-evidence/`. The two existing opt-ins were ignored
in both workspace runs.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | 0 |
| `cargo test --locked -p rc-core --test ai_migration` | 3 passed |
| `cargo test --locked -p rcommander --test ui_smoke saving_an_unrelated_advanced_connection_keeps_legacy_chat_usable` | 1 passed |
| `cargo test --locked -p rcommander --lib model::chat::tests` | 28 passed |
| `cargo test --locked --workspace` | 1,933 passed, 0 failed, 2 ignored, exit 0 |
| `cargo test --locked --workspace --all-targets` | 1,911 passed, 0 failed, 2 ignored, exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | 0 |
| `cargo build --locked --workspace --release` | 0 |

The original single-provider settings keep working until the owner configures
routed Chat. No background probes or config writes are required to open
legacy settings. The quick setup and diagnostics wizards have separate
acceptance criteria in the plan.

PR #14 passed [hosted Quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/46250264465)
on head `f6043aecf4aeb56d8fddd0870e3fd4280d355524`. The Linux workspace and
Windows authentication jobs passed. SFTP and UI snapshots remained opt-in.
The merge on main is `02765f842a5722e8645b5169c3492d7fc89957d7`. The fully
merged PR #13 and #14 feature branches were removed locally and remotely.

### Quick AI Setup

Source `8d40254dec280dee6c5c21605e69eba580a3d713`. Agent and Configuration
menus open the same wizard. It lists models through the Ollama adapter,
checks the selected model's local weights and advertised capabilities, and
verifies an actual exchange with a short fixed message through the ledger
and dispatcher. Review displays the tested model, provider and Chat order.
Apply checks for concurrent catalogue edits and preserves other settings.
Cancel leaves settings intact. A completed probe is accounted for in the
ledger. The review opens Chat after confirmation. New UI strings are
available in English, Czech and Arabic. Setup help is in English and Czech,
which the current bundled help fonts draw without an extra system font.

The GUI regression first failed at the missing command. The initial workspace
run stopped at the duplicate menu command (1,801 passed, 1 failed, 1 ignored).
The next run stopped at the bundled help glyph check for the proposed Arabic
help (1,913 passed, 1 failed, 2 ignored). The Arabic UI pack remains available.
Strict Clippy also identified test style and the size of the review variant.
The verified runs include the fixes and retain the existing gate assertions.

Linux x86_64, Rust and Cargo 1.97.1. Logs are in `target/quick-ai-evidence/`.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | 0 |
| `cargo test --locked -p rc-runtime --test ai_setup` | 2 passed |
| `cargo test --locked -p rcommander --test ui_smoke quick_ai_setup_reviews_before_applying_and_can_open_chat` | 1 passed |
| `cargo test --locked --workspace` | 1,936 passed, 0 failed, 2 ignored, exit 0 |
| `cargo test --locked --workspace --all-targets` | 1,914 passed, 0 failed, 2 ignored, exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | 0 |
| `cargo build --locked --workspace --release` | 0 |

Workspace tests used temporary profiles and skipped the SFTP and UI snapshot
opt-ins. Mock providers establish wizard behavior, including the no-generation
path for cloud and disabled bindings. Acceptance on a live Ollama installation
remains open. Hosted verification applies to the review PR for this slice.

PR #15 passed [hosted Quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/46252184199)
on head `864146975299641e6ef35a53602cbb7f2b65b2d3`. The Linux workspace and
Windows authentication jobs passed. The SFTP and snapshot jobs were skipped.
The merge on main is `360067463275c06d68401faaa5f5034248531122`.

### AI Environment Diagnostics

Source `bd89ccb25235030bd1d7c869c3042fec7e456239`. The Agent and Configuration
menus expose the same model-independent wizard. Its headless checks consume
provider and MCP probe evidence, saved settings and a read-only ledger snapshot.
The report covers provider connectivity, discovery and availability, legacy
compatibility, catalogue validity, Chat and Default, enabled states,
capabilities, context/output budgets, quotas, egress and MCP connectivity
and tool lists. Live probe results contain no credentials or error bodies
in the exported report. The sanitized report contains localized labels,
fixed advice and counts. MCP checks are opt-in and use initialize and tool
enumeration. Remote model probes require both explicit selection and the
existing egress setting.

The wizard reviews individual or combined repairs, validates the current
catalogue before applying, and then reruns diagnosis. Available changes use an
unambiguous legacy binding, save the effective Chat route or add a local Default
route. The role-only compatibility regression now includes an enabled local
model on a different connection. It failed before the compatibility fix
(0 passed, 1 failed) and now verifies the original selected model gets the
actual request. Effective route and preview share that choice. Safe repairs
are withheld when they would switch an existing Basic Chat to an unrelated
catalogue model.

The initial headless fixture failed to build before the diagnostics module
existed. The first full run stopped at the probe-permission fixture
(1,805 passed, 1 failed, 1 ignored). Its synthetic endpoint used a scheme
the catalogue rejects. The final fixture uses the supported transport and
an injected metadata-only provider. The initial UI run hit a missing
diagnostics type annotation during implementation. The full verification
includes the GUI wizard flow and all localized keys.

Linux x86_64, Rust and Cargo 1.97.1, source above. Logs and exit codes are
under `target/ai-diagnostics-evidence/`.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | 0 |
| `cargo test --locked -p rc-runtime --test ai_diagnostics` | 3 passed |
| `cargo test --locked -p rcommander --lib model::ai_diagnostics` | 1 passed |
| `cargo test --locked -p rcommander --test ui_smoke ai_diagnostics_review_safe_repairs_and_verify_without_a_provider` | 1 passed |
| `cargo test --locked --workspace` | 1,941 passed, 0 failed, 2 ignored, exit 0 |
| `cargo test --locked --workspace --all-targets` | 1,919 passed, 0 failed, 2 ignored, exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | 0 |
| `cargo build --locked --workspace --release` | 0 |

The ignored tests were `sftp_against_a_real_server` and `render_snapshots`.
Automated probes used isolated fixtures and no paid model requests. A failed
or skipped probe stays visible in the count evidence. The diagnostic check
can establish ledger readability and locally known quota state. Provider
reset evidence, remote readiness and unprobed servers remain unknown where
the configured services cannot provide data. The shared wizard controls,
cancellable workers and reviewed catalogue change are available for later
setup workflows. RCHarness and team configuration remain planned.

Live Linux acceptance on source `bd89ccb25235030bd1d7c869c3042fec7e456239`
passed using the installed Ollama at loopback. The acceptance harness
discovered 52 listed entries, selected a downloaded text model with verified
local weights, and used an isolated temporary settings file and ledger.
The model answered the wizard's test, then answered a second fixed prompt
through the saved, reloaded Chat route. The receipt reported local execution.
The harness and sanitized output are in `target/ai-diagnostics-evidence/`.
The actual graphical path was checked with deterministic egui fixtures.


## 2026-11-29 — integrated AI setup baseline and owner roadmap update

The coding collaborator merged PRs #13 (routed Chat and locale synchronization),
#14 (legacy configuration migration), #15 (Quick AI Setup), and #16 (AI
Environment Diagnostics). The resulting main revision
`31a140bb8121f808370576bd19ff79b97c069e0e` was independently checked on GitHub:
[Quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/46257201125)
passed the Linux workspace and Windows authentication jobs; real SFTP and
headless snapshots were opt-in and skipped.
[Linux UI regressions](https://github.com/afrowaveltd/RCommander/actions/runs/46257201155)
passed both regression groups at the same revision. No open PRs were listed
at the handoff check.

The collaborator's recorded local evidence above is 1,941 workspace and
1,919 all-target tests passed, zero failures in either suite, two ignored
in each, formatting/strict Clippy/release build successful. The live isolated
Ollama setup and saved/reloaded routed Chat exchange are the collaborator's
recorded local acceptance, not a second independent live run by the
documentation author. Panel metadata fixtures cover placement, navigation,
selection and existing policy; the broader provider-neutral WorkspaceContext
remains planned. Windows full GUI, Android and unexecuted live checks
are not implied by these passes.

Owner-approved plan-only changes:
- Functional foundation first; progressive discoverability, wizards and
  GUI/TUI parity through common headless contracts.
- 29.2/37.1 shared proxy support, safe autodetection, integrated identity,
  enterprise TLS trust, credential handling and diagnostics; implementation
  and platform-specific authentication verification pending.
- 16.20/16.27–30/25.5–10 persistent logical team members independent of model
  residency, chat-assisted recruitment, shared readiness events and
  deterministic waiting/recovery; scheduler and integrated tests pending.
- RCHarness developer acceptance: cohesive source organization, separate
  maintainability review and layered local/live evidence. AGENTS.md now
  documents the contributor standard; no retroactive code audit is claimed.
- Phase 38 Afrowave Academy: versioned prompt curriculum, measurable
  behavioral examinations, controlled experiments and Lab GUI/TUI after
  relevant functional foundations; all five steps pending.

These changes modify documentation only. No Rust source, settings,
dependencies, workflows or implementation tests were changed; the baseline
CI and local test counts refer to the stated earlier source revision, not
a new execution by the documentation author. The plan specifies acceptance
gates rather than claiming their completion.

## Quick AI Setup — existing local model repair (hosted verification passed, 2026-11-29)

The owner reported the generic existing-binding error after selecting a
downloaded Ollama model. Source inspection confirms that disabled model,
non-local classification and ambiguous connection shared that message.
The exact stored profile has not been inspected. The proposed fix offers
explicit confirmation for the selected existing model, checks downloaded
weights before generation, reviews the enabled/local draft before apply,
and refuses a disabled connection or ambiguous connection. Other model
settings, quotas and egress grants remain in force. Added headless and GUI
regression fixtures; both locale copies synchronized for EN/CS/AR.
The first hosted run stopped at formatting (four rustfmt differences),
which were corrected in `1875404` and `0e2dcb2`. The final PR head
`0e2dcb21c196cbbe716c7ecb784871bed84ee7c4` passed [Quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/46260805868):
Linux formatting, focused model/tool and authentication checks, workspace
1,943 passed / 0 failed / 2 ignored, strict Clippy and release build;
Windows authentication guard passed. Real SFTP and snapshot opt-ins were
skipped. Both new headless tests and the extended GUI setup regression
passed. Merged PR #17 at `4a5339801ea309b13cfeeeaf6da00760d1132a8c`;
GitHub comparison confirms no file differences from the verified PR head.
No separate local execution, full Windows GUI run or live test of the
owner's profile is claimed.

The owner also approved Agent Feedback Registry in the implementation plan
(commit `8f6580d`); it remains planned.

## Quick AI Setup — actionable recovery (hosted verification passed, 2026-11-29)

Owner acceptance found that the disabled-binding message still required a
manual trip to settings. The proposed follow-up offers direct navigation to
Models and routing while preserving the wizard, and separately confirmed
activation of a disabled local connection and the selected local model.
The review warns that other previously enabled models on a shared connection
may become available. Local weights must be verified; ambiguous connections,
cloud weights, quotas and existing egress policy are not bypassed. Added
headless and GUI regression cases and matching EN/CS/AR locale copies.
PR #18 head `cba2c1b7fa1a8d98a9ff6fdb2f1cf9d1f6f7d5d9` passed
[Quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/46268444295).
Linux used Rust 1.100.1. Formatting, focused model/tool and authentication
tests, strict Clippy and the release build passed. The hosted workspace log
records 1,946 passed, 0 failed and 2 ignored. Windows authentication passed.
The real SFTP and headless snapshot opt-ins were skipped. The merge
`0988afb7ab5735c106d219a0154610782a35f3a9` passed
[main Quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/46282038324)
and [Linux UI regressions](https://github.com/afrowaveltd/RCommander/actions/runs/46282038342).
This entry records hosted evidence. Owner acceptance in the original profile
remains separate.

## Model picker test feedback (hosted verification passed, 2026-11-29)

Owner reported that the Test model button waited indefinitely while normal
chat worked. Source review found a five-second discovery timeout reused for
generation, no guaranteed repaint while a test was pending, a persistent
dialog-local waiting message even after completion, and a test action using
the saved model rather than the highlighted row. The proposed fix uses
controlled streaming with the configured response timeout, elapsed time and
cancel control, a bounded fixed prompt and output, clears stale answers and
shows terminal errors in the dialog. The selected row can be tested without
saving it. When remote models are not authorized, a loopback endpoint and
verified local weights are required before generation. This is the legacy
picker connectivity probe, not a full routed workload or quota test.

Added regression cases for selected-model testing and terminal failures;
EN/CS/AR locale mirrors updated. Hosted [Quality gates](https://github.com/afrowaveltd/RCommander/actions/runs/46266041671)
passed at `c69405ac4f62b3435f94392dadabf66299ac9609`: formatting,
focused checks, workspace 1,945 passed / 0 failed / 2 ignored, strict
Clippy, release build and Windows authentication guard. Real SFTP and
snapshot opt-ins were skipped. PR #19 merged at
`89a7e55b64d683d800c203f3f21d7ee5cc4bd55d`. Actual owner acceptance
remains pending. No local Rust execution or live Ollama test is claimed.

## Shared model verification

Source `dfa610be1bed8b13114f1e5a629692e449ae6835` on
`fix/shared-model-verification`, based on `0988afb7ab5735c106d219a0154610782a35f3a9`.
Before the fix, the isolated picker fixture produced a successful reply
through a disabled catalogue connection (0 passed, 1 failed). It now rejects
that test before generation. The new service separates provider/model metadata
and readiness from actual generation. Quick Setup and the picker share
controlled generation, progress, cancellation and typed terminal results.
Catalogue bindings use the dispatcher and ledger. The picker leaves the
saved selection intact. Diagnostics remains read-only, and Chat reuses the
readiness probe while retaining its conversational waiting behavior.

Renderer and wizard workers use short metadata I/O separately from the
configured generation silence deadline. Activity may extend generation up
to twice that wait. The cancellation gate stays occupied until the worker
returns. Progress reports actual residency and provider events.

Linux x86_64, Rust/Cargo 1.97.1. Logs and exit codes are under
`target/shared-verification-evidence/`. Workspace suites used separate
temporary `RCOMMANDER_CONFIG_DIR` profiles.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | exit 0 |
| `cargo test --locked -p rc-runtime --test model_verification --test ai_setup` | 11 passed |
| `cargo test --locked --workspace` | 1,954 passed, 0 failed, 2 ignored, exit 0 |
| `cargo test --locked --workspace --all-targets` | 1,932 passed, 0 failed, 2 ignored, exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo +1.88.0 check --locked -p rc-runtime -p rc-llm` | exit 0 |
| `cargo +1.88.0 check --locked --workspace` | exit 101 before compilation, identical at the baseline and on the verification branch |

The existing full workspace lock includes egui/eframe requiring Rust 1.95
and archive dependencies requiring at least Rust 1.93. The lock and the
workspace's declared version were unchanged by this slice. The opt-ins
`sftp_against_a_real_server` and `render_snapshots` were ignored.

Follow-up source `3c3a620dad9c7a7d2324db8b1f14e4517c3f56f6` preserves
explicitly authorized legacy HTTPS probing while keeping the catalogue's
HTTPS gate. Its test failed before the correction with an unsupported-endpoint
result. The final local suites recorded 1,955 workspace and 1,933 all-target
tests passed, zero failures and the same two opt-ins ignored. The focused
runtime fixtures recorded 12 passes. Strict Clippy, formatting and the
Rust 1.88.0 runtime/LLM check passed again.

The loopback fixture held generation beyond the metadata timeout, then
verified a successful reply and a separately shorter deadline. Other
fixtures cover empty metered output, worker disconnect, cancellation without
an overlapping test, stale settings, unavailable metadata, disabled and
ambiguous bindings, and denied egress. No paid provider was used.

Live Linux acceptance passed using the actual Quick Setup and picker model
entry points, a downloaded text model with verified local weights, and
bounded fixed prompts in an isolated profile. Quick Setup produced a reviewed
binding and the picker generated through that binding while preserving the
configuration. This was headless acceptance of the application model.
The egui workflow was exercised separately by deterministic tests. Native
Windows GUI and paid/external provider checks remain unexecuted.

PR #20's final head `e5dd7c755c3e4d36d82998d758c8023f24af554f`
passed the Linux workspace and Windows authentication gates. The optional
SFTP and snapshot jobs were skipped. The merge on main is
`7d3b2676151ccacd9ddeb842142e1a5bbf516491`. Its separate Quality Gates and
Linux UI regressions passed.
[PR Quality Gates](https://github.com/afrowaveltd/RCommander/actions/runs/46297090415) ·
[main Quality Gates](https://github.com/afrowaveltd/RCommander/actions/runs/46297953881) ·
[main Linux UI regressions](https://github.com/afrowaveltd/RCommander/actions/runs/46297953745)

## Shared network transport for Ollama

Phase 37.1 / 29.2 initial source `b063142ce241400f6474608d9493c89c0f79f137`
and redaction follow-up `c665e1fd0902366774c430da7161237b8c060a0d`, based
on the PR #20 merge. The exact pull request head and hosted results are
tracked in [PR #21](https://github.com/afrowaveltd/RCommander/pull/21/checks).
The HTTP framing, native desktop TLS and streaming
control moved from `rc-llm` into `rc-network`. Ollama discovery, metadata,
verification and chat use that crate through the existing provider.
The existing admission, remote permission and registry HTTPS checks
remain authoritative. Provider tests now surface localized proxy and TLS
failures in English, Czech and Arabic. The root and bundled translations
are byte-identical.

Static WinHTTP settings take precedence on Windows. System mode elsewhere
uses the process environment. Manual and direct modes preserve required
proxy policy. The transport rejects redirects and unresolved pinned
destinations, verifies TLS certificates and names, and reports a 407
challenge without its token or a credential retry. The isolated TLS
fixture verifies CONNECT with a client-only CA, a wrong destination
name and an untrusted chain. The original proxy integration regression
failed before the shared API existed. A credential-redaction regression
then isolated malformed TOML that quoted the rejected line, and passed
after the error stopped including file contents. An earlier focused
run caught a lost connection error message, which was restored.

Local Linux x86_64, Rust/Cargo 1.97.1. All tests used isolated
`RCOMMANDER_CONFIG_DIR` directories. Logs and exit codes are under
`target/shared-transport-evidence/`.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | exit 0 |
| `cargo test --locked -p rc-network -p rc-llm -p rc-runtime` | 88 passed, exit 0 |
| `cargo test --locked -p rc-core config::tests` | 22 passed, exit 0 |
| `cargo test --locked --workspace` | 1,969 passed, 0 failed, 2 ignored, exit 0 |
| `cargo test --locked --workspace --all-targets` | 1,947 passed, 0 failed, 2 ignored, exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |
| `cargo +1.88.0 check --locked -p rc-network -p rc-llm -p rc-runtime` | exit 0 |
| `cargo test --locked --no-run --target x86_64-pc-windows-gnu -p rc-network` | exit 0, cross-link only |

The ignored tests were `sftp_against_a_real_server` and `render_snapshots`.
One implementation reviewer performed the source and fixture review.
The Windows cross-link and Linux fixtures provide no native workplace
authentication evidence.

Live Linux Ollama acceptance on the transport source listed 52 entries.
Quick Setup generated text using a downloaded model with verified local
weights and applied its reviewed local binding. A subsequent picker test
generated text through that binding and preserved settings. The run used
a temporary profile and bounded fixed prompts. See
`target/shared-transport-evidence/live-ollama-current.log`.

A native workplace proxy and integrated identity remain untested.
MCP HTTP, public research egress, PAC/WPAD, and wallet-backed proxy
authentication have separate acceptance criteria. Platform details and
the ordered continuation are in the handoff.
[Development handoff](DevelopmentHandoff.md)

## Shared egress broker, MCP HTTP migration and research service (2026-11-29)

Revisions `ed579ab` … `7cda662`. This slice extends the shared network transport with the
authorization layer above it, moves the MCP client onto that transport, and adds
the first headless research service. All of it is verified locally on Linux
x86_64 with Rust/Cargo 1.97.1; every test run used an isolated
`RCOMMANDER_CONFIG_DIR`.

### Phase 37.1 / 16.36 — egress authorization (`rc-network::egress`)

Every outbound request now passes one decision point that combines, in order:
the authenticated caller (`CallerSession`, issued by the runtime, never
constructed by a caller), the **existing** `rc_core::policy` engine (no second
policy engine was introduced), a registered `EgressGrant` (origin scopes, path
scope, zones, expiry, revocation, request count, per-request and total byte
budgets, per-request deadline), and validation of the addresses the name
actually resolves to before anything dials.

- Destination validation covers IPv4 and IPv6, loopback, RFC 1918, link-local,
  unique-local, shared/CGNAT, documentation, benchmark, multicast, broadcast,
  unspecified, reserved and protocol-assignment space, with IPv4-mapped and NAT64
  forms classified by the address they carry.
- Alternate numeric host spellings (`2130706433`, `127.1`, `0177.0.0.1`,
  `0x7f000001`) are reduced to the address they name, so a loopback destination
  cannot be disguised as a name. A numeric-looking host that is not a valid
  address is refused rather than resolved.
- A mixed DNS answer is refused as a whole; `AddressScope::Pinned` re-checks the
  transport's own resolution against the approved set, so a changed answer
  between authorization and dial fails closed. A pinned name over an HTTP proxy
  still fails closed, and no public-network restriction was weakened.
- Redirects remain unsupported. The transport now reports the sanitized
  `Location` (scheme/host/port/path, never a query or credentials), the refusal
  is recorded, and the fixture proves the redirect target is never contacted.
- `rc-network::dns` replaces the per-request resolver thread with a shared pool
  (four workers, bounded queue, typed `Busy`), keeps the caller's deadline and
  cancellation, and refuses a late answer that arrives after either.
- Denials carry a stable code and a viable `Remedy` (ask the user, request a
  scoped grant, change the destination, fix the destination, review policy,
  review limits, stop) and are written to the existing hash-chained audit log.

Acceptance fixtures assert **zero** network effect for refusals: a counting
resolver stays at zero calls and a listening socket records no connection for a
policy denial, a missing grant, an unknown caller, an unpermitted operation, an
expired or revoked grant, a mixed/denied address set, a changed answer, a
cancellation and malformed input. Evidence never contains a query string or a
credential.

### Phase 29.2 / 37.1 — proxy diagnostics and reviewed setup

`rc-network::diagnostics` provides typed results (invalid configuration, DNS,
connection, protocol mismatch, proxy authentication required, unsupported
mechanism, TLS trust, TLS name mismatch, destination failure, policy refusal,
timeout, cancellation, verified) each with a `Corrective` action, an
`explain` function that derives the effective route from the same
`proxy::resolve` call the transport uses, and a `Probe` that reports an open TCP
port separately from a working proxy. `rc_runtime::proxy_setup` adds the
discovery → draft → test → review steps, stops at the first verified port,
tests only the ports an explicit choice names (or 3128/3129/8080 for one named
host), and refuses to apply a review whose baseline settings have moved.
Platform proxy inspection now reports static settings and PAC/WPAD presence
honestly without executing either. TLS failures are classified as trust or name
mismatch for diagnostics without echoing platform text.

The proxy setup **interface** (wizard pages, localized strings) is not built;
only its headless model and diagnostics exist. See the handoff.

### Phase 8 / 16.31–32 / 37.1 — MCP HTTP on the shared transport

`rc-agent`'s own TCP, HTTP and chunked-framing implementation was removed;
`Transport::Http` now runs on `rc_network::http`. The MCP layer keeps only its
protocol work: `Mcp-Session-Id` captured from `initialize` and echoed on every
later request, the negotiated `MCP-Protocol-Version` header, JSON and
`text/event-stream` answers parsed as a bounded stream of events (an event that
is not a valid JSON-RPC message is skipped, never taken as the answer), and
distinct endpoint (`401`/`403`) versus proxy (`407`) authentication failures.
`McpClient::control()` cancels an exchange; a server that refused the handshake
receives no farewell. The saved proxy route now applies to MCP endpoints, the
agent panel and plugin MCP callers. The stdio transport is unchanged apart from
polling cancellation every 40 ms.

### Phase 37.2 — research service (`rc-research`)

New crate with the contracts (`SearchProvider`, `SearchRequest`,
`SearchResponse`, `SearchResult`, `SourceReference`, `FetchRequest` inputs,
`FetchedDocument`, `DocumentExcerpt`, `Link`, `CacheState`, `ResearchLimits`,
`ResearchError`), deterministic HTML/Markdown/text extraction that treats the
body as data (script, styles, frames and `javascript:`/`data:`/`file:`/`mailto:`
targets are dropped; text, title, anchors, publication date and license are
kept), and a bounded least-recently-used cache whose reuse re-checks the grant
that authorized the original retrieval, so revocation also withdraws a cached
record.

`web.search`, `web.fetch`, `web.extract` and `web.links` are exposed through
`rc_runtime::ResearchTransport` for the existing broker, with published
descriptions that state their limits. Search snippets are marked
`snippet_is_retrieved: false` and never mixed with retrieved content. No search
provider is bundled yet: without one, `web.search` reports unavailability
instead of pretending to have searched.

### Phase 37.5 — staged artifact downloads (`rc-research::download`)

`web.download` is available as a service operation. The destination directory is
canonicalised and the final path must be a single component inside it, so a
server-supplied name, `..` or an absolute path cannot escape. The name is reduced
to a safe component (`CON`, control characters, separators and leading dots are
handled), the bytes stream into a hidden `.partial` sibling, SHA-256 is computed
while they arrive, an optionally supplied checksum is compared, and only then is
the file renamed into place. `Overwrite::Refuse` is the default;
`Replace` and `Rename` are explicit. A cancelled, oversized or mismatched
transfer removes its partial file, and the evidence record says the artifact was
not inspected, installed, extracted or executed.

Fixtures cover placement, a matching and a mismatching checksum, refusal of an
existing file, a rename collision, a hostile file name, a destination that is not
a directory, cancellation, an unauthorized origin (zero connections, empty
directory) and an oversized body.

### Independent task — Rust toolchain alignment

The declared workspace MSRV was wrong: the application's egui stack requires
1.95 and `rc-archive` requires 1.93 while the workspace claimed 1.88. The
workspace now declares 1.95 and each GUI-free library crate states its own
measured minimum (1.88; `rc-archive` 1.93). See
[Docs/toolchain-msrv.md](Docs/toolchain-msrv.md) for the per-crate measurement,
the verification commands and the recommendation. No dependency was downgraded.

### Local verification

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | exit 0 |
| `cargo test --locked --workspace` | 2,104 passed, 0 failed, 2 ignored, exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace` | exit 0 |
| `cargo +1.88.0 check --locked -p rc-core -p rc-network -p rc-llm -p rc-agent -p rc-runtime -p rc-help -p rc-i18n -p rc-remote -p rc-viewer -p rc-git` | exit 0 |
| `cargo +1.88.0 check --locked -p rc-archive` | refused with "requires rustc 1.93", as declared |

The ignored tests remain `sftp_against_a_real_server` and `render_snapshots`.
`cargo test --all-targets` and `cargo build --release` were not re-run for this
revision; the hosted CI gates were not run either. One implementation reviewer
(reduced independence: same agent that wrote the code) reviewed the source and
fixtures.

### Not verified / not implemented in this slice

- No native Windows or macOS run: the WinHTTP inspection path compiles only on
  Windows and has never executed there.
- No real workplace proxy, no NTLM/Negotiate authentication, no enterprise
  certificate acceptance (Milestone C).
- No proxy wizard interface, no localized strings for it, and no GUI for the
  research service (Milestone B interface and I).
- No GitHub adapter, no Microsoft Learn MCP adapter and no SearXNG adapter
  (Milestones F and G), and no version-aware developer workflow (J).
- `web.download` is a service operation and a broker tool name, but it is not yet
  offered in an interface or in tool descriptions a registry publishes; a GUI
  download workflow is part of Milestone I.

## Next steps (dependency-ordered)

The [authoritative delivery roadmap](ImplementationPlan.md#dependency-ordered-delivery-roadmap-authoritative-2026-11-27)
is the single scheduling source. Work on the first unverified gate and
independent ready branches, not a numeric phase queue. Record exact
commands, revision and platform evidence after each accepted slice.

1. A: baseline and core usability. The current suite is rechecked and
   green on Linux (see the ledger handoff). What still needs the owner's own
   verification: the newly implemented password-only prompt and wallet-unlock flow,
   real SFTP password/key/agent smoke tests and a retry after rejected
   authentication, Windows and Android checks, and the release ZIP.
2. B: common authorization, typed resolution/custodian contracts,
   model-to-tool broker and the early headless runtime/ledger boundary. The
   token ledger, admission, provider registry with discovery provenance,
   dispatch-time enforcement, the deterministic router, the routing wizard and
   the broker's initial authorization path are delivered. The chat tool
   loop (16.32) and discovery/trust page (16.31) have initial implementations;
   hardening and live acceptance remain open. The live MCP identity and
   schema gate is recorded above. Remaining work includes live policy
   resolution, zone postures (16.35), typed resolution/custodian
   contracts (16.0f–h) and the transport gap.
3. C: early read-only research/GitHub/Learn/search and safe downloads.
4. D: SessionStore, durable native runtime/to-do ledger, safe-unit hibernation, verified effect recovery, background clients and workflow checkpoints.
5. E: reference plugins, Discovery and visual foundations.
6. F: external runtimes, roles, developer loop and workflow.
7. G/H: remote/lab and reviewed AutoPlugin, API/browser acceptance.
8. I/J: independent services and community/creative workflows.
9. K: ongoing polish and explicitly scoped release.

Phase 37 and the new 16.0f–h/25.5–10 steps remain planned. The roadmap
places research ahead of advanced Workshop. Verification for the current
review and prior revisions is recorded above.


## Independent review of network/research handoff (2026-11-29)

Owner pushed all eight commits through `e8c86bb7b75e257a98bddbf03472b87af4c1bac8`.
Author's local evidence remains as recorded above. Hosted checks started;
no new local execution is claimed. Targeted static review found blocking
follow-ups NET-01–04, DL-01–02 and RES-01–02; see
[review and regression gates](Docs/NetworkResearchReview-2026-11-29.md).
The shared transport and headless research work remain delivered slices;
public research/download integration is not accepted yet. The owner-approved
[R1–R9 roadmap addendum](Docs/OwnerDecisions-2026-11-29.md) is planned only.


## Handoff — menu discoverability and shared Open command (2026-11-29)

Phase 14.9 / 10.10 usability slice; full menu parity and native context
menus remain open. The same action ID and locale key can now occur in
different top-level menus; duplicates within a single group remain prohibited.
Show and Agent both offer the floating/panel chat and return to files, Show
also offers themes and previous/next tab, Commands exposes chronological
navigation and parent, and File exposes Open and clipboard name/path actions.
The file-panel background menu offers back/forward, hotlist and chat actions
through the existing originating-panel dispatch and capability filter.

Two adjacent defects were addressed: repeated Chat in the other panel from
the chat pane no longer replaces the remaining file list, and `cm_Return`
(the existing F11/context Open action) dispatches through the same Enter
implementation. Regression tests cover both cases and menu coverage. EN/CS/AR
label presence was checked against the locale sources; EN/CS chat help was
updated. No new dependencies, shortcut changes or native-menu integration.

Verification pending: test changes were committed before production changes,
but the editing environment has no Cargo/Rust toolchain or direct GitHub git
network access. No red/green execution, formatting, native UI smoke, independent
review or full workspace gates are claimed. Hosted PR checks must be reviewed
on the final revision before integration. Phase 14.9 stays partial.


## Handoff — printed tool calls in chat (2026-11-29)

Owner's native Linux screenshot showed a model returning a literal
`<tool_call><function=readFile>…</function></tool_call>` as assistant text.
Both chat paths already share the bounded MCP tool loop; only structured
provider calls reach its broker. The actual local configuration and model
capability declaration were not available for inspection. Panel metadata
does not expose file content, and the chat catalogue does not automatically
offer the built-in file-manager host's read methods.

The default system prompt now distinguishes metadata from content and
RCommander from an R runtime. Custom prompts and preflight token accounting
are preserved. The shared loop recognizes the observed trailing, non-fenced
pseudo-call shape for diagnosis only: no text is parsed into tool arguments
or executed. With offered schemas it requests one corrective structured
round, and without them (or on repetition) reports a failure rather than
successful completion. All actual calls continue through the existing
broker, policy, approval, schema validation and audit paths. EN/CS help
documents the limitation. No new filesystem permissions or tools were added.

Three regression tests cover no-tools failure, a successful structured
retry with zero premature transport calls, and bounded retry/fenced examples.
Test assertions were added before the initial implementation; local execution
and native testing of the reported model are unavailable, so no red/green
or full-gate result is claimed. The remaining work is live verification with
the user's model and a discovered, approved filesystem tool, or a separately
reviewed constrained local-file adapter under Phase 16.3. Do not merge before
the current hosted mandatory gates pass.


## Handoff — Windows portable proxy fixture isolation (2026-11-30)

Baseline: main `7aa144c`, PR #25. Main Quality gates run
[46359605043](https://github.com/afrowaveltd/RCommander/actions/runs/46359605043)
passed. Native Windows portable run
[46359605115](https://github.com/afrowaveltd/RCommander/actions/runs/46359605115)
failed before release compilation: `rc-llm --test shared_proxy` had 2
passes and 7 failures; the fixture's manual proxy was preempted by the
runner's real automatic proxy configuration
(`SystemAutoProxyUnsupported`). Previous portable runs also failed.

The seven shared HTTP transport tests now live in the owning `rc-network`
unit-test module. Their assertions and loopback fixtures are retained.
The two provider-boundary tests remain in `rc-llm`. A fixed system report
can only be injected into the client under `cfg(test)`, and uses the
same resolver and transport as production. No registry, environment,
system proxy precedence, TLS validation or fail-closed production policy
is relaxed. The previously non-Windows-only proxy resolver tests now use
a deterministic report on both platforms. Added PAC/WPAD refusal tests
including zero socket effects. Native Windows Quality gates and the
portable workflow explicitly execute the moved tests, resolver tests,
system policy tests and existing provider suite; no test is ignored.

Tests were added before the implementation, but this environment cannot
execute Cargo or rustfmt. The actual baseline failure is recorded above;
the new revision's native Windows regression and hosted full gates remain
pending. Independent review and real workplace proxy acceptance are not
claimed. Merge only after exact-head mandatory checks pass; the portable
workflow change triggers a fresh build on main.

### PR #26 follow-up — platform timing and randomized vault fixture

Hosted Quality gates [46365035168](https://github.com/afrowaveltd/RCommander/actions/runs/46365035168), head `f007e1c`: formatting, focused Linux model/tool contracts and both authentication checks passed. Windows proxy fixtures: 7 passed, 1 failed (closed loopback proxy port consumed the deadline rather than returning an immediate connection refusal). Linux application library: 563 passed, 1 failed (random encrypted bytes contained the two-byte marker "pw"). Later Linux Clippy/release gates were not executed.

Commits `4236fbe` and `4fe6347` change tests only. The socket fixture recognizes the two legitimate failure classifications (refusal or deadline), and now independently asserts zero resolver calls using a counting resolver; a new deterministic named-proxy failure fixture checks exact ProxyConnection classification and records only the proxy lookup. No real origin DNS or policy bypass. The application vault integration fixture uses a distinctive longer secret, checks raw bytes and the versioned header, round-trip recovery, wrong-passphrase refusal and authentication failure after tampering. No crypto or production networking change. Exact-head hosted verification pending; local Cargo unavailable. Do not merge or publish until required gates pass.

Hosted [46367260303](https://github.com/afrowaveltd/RCommander/actions/runs/46367260303), head `9304ece`: all Linux workspace gates passed including Clippy and release; Windows authentication and proxy fixtures passed, but rc-llm unavailable-server fixture failed (18 passed, 1 failed) because Windows reported a deadline instead of immediate refusal. Commit `b6ed8d8` checks the exact typed Connection or TimedOut classification and corresponding diagnostic, retaining the availability assertion. No production change or policy relaxation. Await exact-head CI.

## Handoff — local Ollama must not depend on system proxy (2026-11-30)

Owner screenshot from Windows Quick AI Setup showed proxy configuration failure for http://127.0.0.1:11434. The exact workplace configuration is unavailable; source review of main `dce1fc3` establishes that shared proxy::resolve eagerly read system settings before loopback handling and could refuse a local request when a static system proxy was present or inspection/bypass parsing failed. This contradicts the documented local-only behavior.

Regression tests added first: actual loopback IPv4/IPv6/mapped IPv6/localhost variants bypass even unreadable proxy discovery across modes; a nonlocal destination cannot claim the loopback flag; system proxy remains mandatory remotely. The resolver now classifies the actual target first and lazily reads system proxy only for nonlocal targets. Existing scope, authorization, direct-address validation, redirects, TLS and external proxy policy remain unchanged. Added a socket fixture verifying GET /api/tags reaches only the local model even with a configured system proxy, WPAD, unsupported bypass syntax and invalid environment. No workplace configuration or credentials are changed. Existing CI runs both test modules on Windows and the full Linux workspace. No local Rust toolchain or live workplace access; hosted checks pending. Merge only after exact-head gates pass; workflow comment triggers fresh portable build on main.


## Handoff — selected original reader (#30, 2026-11-30)

Branch `feature/selected-original-reader` adds a guarded, bounded, read-only selected-original text adapter (separate from the existing edit-copy workspace), local model checks, live selection binding on send and a structured broker tool. This remains partial: no compiler or live Ollama verification yet. Added transcript regression tests in `b4e8215` and implementation in `545179f`: original-reader user/model/system lines are marked local, tool-result notes retain local context, local-only user turns are excluded from nonlocal outgoing history, and shareable Markdown omits local-context lines with the exported count adjusted. Import resets the selected-original mode. These changes protect automatic export/history reuse, not manual copying or arbitrary user disclosure. The tests were committed before the implementation, but no Red/Green execution is claimed (Cargo/rustfmt unavailable and direct GitHub clone blocked in this environment). Remaining review includes native structured provider follow-up, Windows file-handle validation, permission UX, export transparency and local model acceptance. Draft PR and hosted gates are for early feedback, not a merge request ready for acceptance. Existing main remains unchanged.


### #30 owner Windows acceptance and ordinary chat follow-up

Quality gates for `824c43f` passed (run 46404813823). Windows portable build #15 from the isolated packaging branch `edd2a72` passed (run 46406814075). Owner screenshots show ordinary chat did not offer original reading, while explicit original analysis successfully called the built-in reader with a real PowerShell script and local Gemma. This confirms the tool path in practice, not correctness of every generated statement. Follow-up test-first commits `c313b5c`, `efd75b2`, `5834047` optionally offer the guarded reader in ordinary chat: a unique literal filename in the visible local panel takes precedence over the selection; otherwise bind the selected file at send. Only verified local tool-capable models get the reader; retain read approval, size cap, path policy and local transcript isolation. No implicit filesystem search, no hidden chat panel listings, no external tools in a reader round; where an external tool catalogue or edit workspace is active, keep existing explicit mode rather than silently replacing tools. Routed automatic offering additionally requires admitted panel context. Tests cover ordinary selected/named file schemas, no implicit contents and loopback cloud refusal. New revision CI and live acceptance pending; no merge or new binary yet. Structured provider follow-up and richer panel lookup remain open.


### Chat readiness/status synchronization (2026-11-30)

Owner Windows screenshot: chat correctly reported a loaded model waiting for its answer at 1:08, while the global activity row incorrectly claimed it was not loaded. `ui/app.rs::current_activity` used only `responding` and ignored the readiness probe. Test-first fix (8ba40f9, bc59bd1, d3d1aff, 7bc9687): both surfaces now use `ChatWaiting::status_key` and `elapsed_label`, distinguishing unknown readiness, confirmed loading, loaded/waiting and streaming. Existing timeout/load estimate and transfer/connection priority remain unchanged. No translation or provider changes needed. Regression covers all readiness values, streaming precedence and elapsed formatting. Hosted CI and real Windows retest pending; no local Cargo run claimed.


### Contextual status bar and chat usage (#39, 2026-11-30)

Implemented first display slice on PR #38. Numeric per-turn chat usage accumulates each successful provider call (including tool-call rounds) and retains a snapshot on stop/failure/completion. Prompt estimate uses existing chars/4 convention; output estimate uses visible streamed characters, not chunks, and may omit hidden reasoning or structured calls. Replace available estimates with actual provider counts, mark missing completed output without visible text unknown. Speed is average client-observed output tokens per provider-call second, including loading/prefill, not native generation throughput; no tool-approval wait included in completed rounds. Counts are not charges and do not write to the quota ledger. Right-aligned compact usage with EN/CS/AR hint; idle file context shows a single marked/cursor file's name, exact byte size and known modification date without reading content. Multiple marks retain existing selection totals; higher-priority operations retain activity row. Tests added for multi-round usage, absent counts, cursor/mark and hidden chat. No durable performance store, provider-native eval speed or full Status screen yet; see #39. CI and native Windows acceptance pending, local Rust tools unavailable.

## Stage B egress hardening and Stage C cache access (2026-11-30)

Review branch `work/egress-research-hardening` started at `508bed11646da47f8b9b26a1752f76a15e2e1291`.
The verified source revision is `3204bb337bc6b9146f754ea0f725b28051a6da7a`.
This slice addresses NET-01–03 and RES-01 in the
[network/research review](Docs/NetworkResearchReview-2026-11-29.md).
Phase 37 and the controlled self-development gate remain open.

| Steps | Implementation and evidence |
| --- | --- |
| 37.1 / 16.36, NET-02 (`e54a080`, `3204bb3`) | `rc-network::egress` checks budget eligibility before DNS, releases the broker lock for bounded lookup and rechecks caller, policy and grant before reservation. One eligible grant must cover the entire answer. Regression fixtures cover disjoint zones, expiry and revocation during DNS, exhausted budgets and zero unauthorized socket connections. |
| 37.1 / 16.36, NET-01 (`ef492f0`, `976b531`, `3204bb3`) | `rc-network::egress::{broker,grant}` and `http::client` consume a permit once for its approved method and exact target. Live session and grant revision are checked at dispatch. Ending a session, replacing a grant or revoking it cancels its active exchanges. The broker owns settlement, counts decoded bytes even on truncated responses and redacts queries from audit targets. A dropped unused permit releases its byte reservation and retains the request-count debit. Dropping an opened unread response charges its reserved ceiling. Fixtures cover method mismatch, delayed dispatch, revocation before connection, overlapping reservations, truncated responses and precise request targets on the wire. |
| 37.2 / 37.5, NET-03 (`ef492f0`, `3204bb3`) | `rc-research::{service,download}` consume the broker response in buffered and streaming modes. Fetch uses one settlement path with and without a fixed proxy environment. The stream enforces the grant ceiling and download checksum/placement stays a separate result. Both paths use caller cancellation during authorization. |
| 37.2 / 37.6, RES-01 (`976b531`) | The research cache uses an in-memory binding for the original caller, target, operation and grant revision. Reuse rechecks current broker policy and grant validity without DNS or a new request debit. Fixtures cover ended sessions, policy expiry, narrowed grants and fresh retrieval after replacement. |
| Stage sequencing (`4269d8d`) | Linked owner issues #33–36 and #39 from the authoritative roadmap. The production changes are limited to the network/research rows above. |

### Verification

Local Linux x86_64, Rust/Cargo 1.97.1, with isolated
`RCOMMANDER_CONFIG_DIR` directories. Logs and exit codes are in
`target/egress-hardening-evidence/`. The focused baseline passed 137 tests.
Before implementation the new assertions reproduced three grant-selection
failures, five permit/accounting failures, one fetch settlement failure,
four cache failures, one audit query leak and two pre-DNS failures. The
corresponding `*-red.log` files preserve those results. An initial overlapping
workspace run encountered a missing `agent_approval` test executable.
The final workspace test and all-targets commands completed in sequence.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | exit 0 |
| `cargo test --locked -p rc-network -p rc-research -p rc-runtime` | 213 passed, 0 failed, 0 ignored, exit 0 |
| `cargo test --locked --workspace` | 2,151 passed, 0 failed, 2 ignored, exit 0 |
| `cargo test --locked --workspace --all-targets` | 2,128 passed, 0 failed, 2 ignored, exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace` and `cargo build --locked --workspace --release` | both exit 0 |
| `cargo +1.88.0 check --locked -p rc-network -p rc-research -p rc-runtime` | exit 0 |
| `cargo +1.88.0 test --locked -p rc-network -p rc-research` | 153 passed, 0 failed, 0 ignored, exit 0 |
| `cargo test --locked --no-run --target x86_64-pc-windows-gnu -p rc-network -p rc-research` | cross-linked, exit 0, existing `SystemProxyReport::unsupported` dead-code warning on this target |

`sftp_against_a_real_server` and `render_snapshots` were the existing opt-ins.
The socket fixtures exercised Linux loopback HTTP and TLS with scripted DNS
and proxy fixtures. Native Windows execution, external services and workplace
proxy authentication remain unverified. Hosted Linux and Windows jobs passed
on the [starting main revision](https://github.com/afrowaveltd/RCommander/actions/runs/46455782303).
The review branch is local, with hosted checks and independent review pending.

### Handoff

- **NET-04 (8 / 16.31–32 / 37.1)** is the next shared gate. Route MCP HTTP
  exchanges through the existing egress broker and preserve the registry,
  tool identity, session and trust checks. Verify revocation and connection
  refusal through the application adapter before enabling public research.
- **DL-01 and DL-02 (16.0f–h / 37.5)** remain open. Local write authorization
  and safe atomic placement are still required. DL-02 can proceed independently
  of MCP transport. The download service remains headless and its temporary
  file and replacement behavior still needs the review's acceptance tests.
- **RES-02 (37.2–4 / 16.32)** remains open. Production tool registration and
  authorized provider query disclosure belong here after the earlier gates.
  Terminating an admitted exchange cannot reverse a request the peer already
  received. DNS authorization and HTTP dispatch have distinct time bounds.
- Embedders should migrate from the removed raw client and manual completion
  to the consuming `get`, `post_json` or `get_stream` methods. Obtain independent
  review and exact-branch hosted verification before integration.

## Stage B/C MCP HTTP, scoped download and research registration (2026-11-30)

The second assignment started on `work/egress-research-hardening` at
`0028fffd64c392f832861ecce06068c62a6922de`. The source and test revision is
`d50d38d1fcdf355e6ae1aa2b0b8b4a4cc3cf89e8`. This extends the preceding
NET-01–03 and RES-01 evidence. The 1.0 controlled self-development gate remains
open pending independent end-to-end acceptance.

| Steps | Implementation and evidence |
| --- | --- |
| 8 / 16.31–32 / 37.1, NET-04 (`6339a5e`, `2d74b73`) | `rc-agent::{client,http}`, `rc-network::{egress,http}` and the application connector broker every MCP HTTP exchange, including handshake, notification, tool discovery, invocation and best-effort shutdown. The existing tool broker carries chat cancellation into connection and exchange. The application requires an explicit saved zone, HTTPS and current publication policy for off-device endpoints. Identity changes invalidate the session, redirects are refused, error bodies are excluded from diagnostics, and exchange receipts record decoded response bytes. Tests use actual connectors for denial, cancellation, exhaustion, revoked reconnect and audit redaction. |
| 16.0f–h / 37.5, DL-01/02 (`09124d9`, `24d4f93`, `d50d38d`) | `rc-research::download` captures a separate authorized workspace, checks local Create/Write before network, and checks Delete for a named replacement. The broker rechecks the grant and local policy at staging and placement. Unique exclusive staging, file synchronization and platform atomic rename replace the predictable partial path. Linux uses pinned non-link directory handles and `RENAME_NOREPLACE`. Windows checks guarded directory handles and uses handle-based rename. Tests cover no-effect denials, traversal, links, interrupted writes, stale grant revisions, late collisions, mid-transfer revocation, charged bytes and preservation of old files. The native Windows suite includes a junction test. |
| 37.2 / 37.5–6 / 16.32, RES-02 (`f4ea5f4`, `e013318`) | `rcommander::research_host`, `agent_host`, `rc-agent::McpServer` and `rc-runtime::ResearchTransport` register `web.fetch`, `web.extract`, `web.links` and optionally `web.download` in the real stdio catalogue. Owner-configured exact URLs and a zone scope the same `ResearchService` and broker used in headless tests. The download tool accepts a URL and optional checksum and uses the configured local workspace and no-overwrite mode. Search adapters now encode request data and decode results only. The service owns the publication decision, grant, transport and settlement. The stdio catalogue offers the four working scoped capabilities and reports search provider unavailability through the headless service. |
| Integrated application workflow (`f4ea5f4`, `24d4f93`) | `rcommander/tests/research_workflow.rs` launches `rcommander mcp` with a temporary profile and loopback server and discovers the scoped tools alongside existing file tools. It retrieves source text with revision and hash, checks the cache avoids a second fetch, places the inert artifact, verifies separate byte receipts and refuses an unapproved URL. The production host fixture revokes the grant and proves the cache is withdrawn without a second socket connection. Workspace tests also cover the ordinary file manager, chat, local models and stdio MCP. |

### Verification

Linux x86_64, Rust/Cargo 1.97.1 and separate `RCOMMANDER_CONFIG_DIR` fixtures.
Logs and exit codes are in `target/egress-hardening-second/`. The red runs
reproduced remote diagnostic disclosure, changed MCP identity, a clobbered
partial file, a network grant usable without local write authority, missing
application registration, ungated search publication and a stale agent panel
session after a deny-list change. An earlier strict Clippy run flagged a test
fixture that discarded a socket read count. The fixture now checks it and
the final strict run passed.

| Sequential check | Result |
| --- | --- |
| `cargo fmt --all --check` | exit 0 |
| `cargo test --locked --no-fail-fast -p rc-network -p rc-agent -p rc-runtime -p rc-research` | 347 passed, 0 failed, 0 ignored, exit 0 on `bc7f21b` before the application-only panel fix and Windows-only junction fixture |
| `cargo test --locked -p rcommander --lib a_changed_deny_list_disconnects_a_previous_client` and `cargo test --locked -p rcommander --test research_workflow` | 1 passed each, exit 0 |
| `cargo test --locked --workspace` | 2,163 passed, 0 failed, 2 ignored, exit 0 |
| `cargo test --locked --workspace --all-targets` | 2,140 passed, 0 failed, 2 ignored, exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace` and `cargo build --locked --workspace --release` | both exit 0 |
| `cargo +1.88.0 check --locked -p rc-core -p rc-network -p rc-agent -p rc-runtime -p rc-research` | exit 0 on `bc7f21b`. Later changes affect only app code and a Windows-only test |
| `cargo test --locked --no-run --target x86_64-pc-windows-gnu -p rc-agent -p rc-research -p rc-network` | exit 0, cross-link only, with existing proxy and protocol-fixture warnings |

The two ignored tests are the existing real SFTP and UI snapshot opt-ins.
Local verification uses real loopback sockets and temporary files. Native
Windows execution belongs to the extended hosted quality job. Workplace
proxies, third-party MCP servers and public search services remain unverified.
Platform API references for guarded directory and atomic placement work are
[Linux open and openat](https://www.man7.org/linux/man-pages/man2/openat.2.html)
and [Windows FILE_RENAME_INFO](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_rename_info).

### Remaining work and independent review

- Validate native Windows placement, collision behavior and junction rejection
  on the PR revision. Review local directory-handle assumptions and the
  replacement boundary. Recovery after process or power loss and hostile
  same-account changes remain outside the verified filesystem contract.
- Review the actual MCP policy and audit paths, including saved scope changes,
  in-flight cancellation and redaction. Existing HTTP session teardown is
  best-effort and remote providers may require their own session expiry.
  For stdio research, restart the process after editing scope. The tests
  exercise live revocation through the production host's broker.
- The next dependent Stage C item is 37.3, a read-only GitHub source adapter
  with exact ref and path evidence, followed by 37.4 provider-specific
  verification. Begin public adapter exposure after hosted verification and
  independent review of these shared boundaries.

## Independent review and Phase 37.3 GitHub research (2026-11-30)

Continuation branch `review/github-research-37-3`, started from the published
head `bab367f53f72aede18453173fb9493425a1f300d` of
`work/egress-research-hardening`. The reviewed code revision is
`21471209921dffcdf3ddd081d8d5d836b9ca3634`; the evidence revision this section
describes is the commit that adds it. Phase 37.4 and the 1.0 controlled
self-development gate remain open.

### Baseline reproduced before any change

The handoff's claims were re-run rather than trusted. Linux x86_64, Rust and
Cargo 1.97.1, `target/review-2026-11-30/` for the logs.

| Command | Result |
| --- | --- |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo test --locked --workspace` | 2,163 passed, 0 failed, 2 ignored, exit 0 |
| `cargo test --locked --workspace --all-targets` | 2,140 passed, 0 failed, 2 ignored, exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace` and `--release` | both exit 0 |

The two ignored tests were the existing SFTP and UI-snapshot opt-ins, as
reported. The remainder of the handoff's evidence was reproducible.

### Independently reviewed findings

Two adversarial reviews were run against the shared boundaries, the MCP
transport and the download placement. Each conclusion was then re-checked
against the code and, where a defect was claimed, reproduced as a failing test
before the fix (`target/review-2026-11-30/dot-segment-red.log`).

Confirmed correct by inspection and by the existing fixtures:

- **NET-01.** `AuthorizedEgress` cannot be cloned or reused, its transport is a
  private method, every execution method consumes it, method and destination are
  rechecked at dispatch together with the caller, live policy and grant revision,
  and settlement happens exactly once on success, error, cancellation and
  unwind. A dropped unread response is charged its reserved ceiling.
- **NET-02.** DNS runs outside the table lock; exactly one live grant must cover
  the whole resolved address set; a changed answer between authorization and dial
  fails closed; the transport dials pinned addresses only.
- **NET-03.** The research service consumes one permit through one settlement
  path in both the fixed-environment and normal cases.
- **RES-01.** A cache hit rechecks the same session, broker, operation and grant
  revision against live policy without DNS or a request debit.
- **DL-01.** Local `Create`/`Write` (and `Delete` for a replacement) are required
  before any network activity and rechecked before placement; a denial performs
  no network effect and writes nothing.
- **DL-02.** Linux staging is exclusive and unpredictable, the destination is a
  pinned descriptor with a `dev`/`ino` recheck, placement is
  `RENAME_NOREPLACE` or an atomic replace that preserves the old file on failure,
  and links and reparse points are refused.
- **RES-02.** `web.fetch`/`extract`/`links`/`download` are registered in the real
  stdio catalogue and dispatched through the production broker; `web.search` is
  correctly absent without a provider.

### Defects found and corrected

| Severity | Defect and correction |
| --- | --- |
| High (authorization bypass) | `OriginScope::permits` compared a literal path prefix and neither the parser nor the matcher rejected a dot segment, so an approval for `https://host/docs` also permitted `https://host/docs/../admin`, which mainstream servers serve as `/admin`. `normalize_path` now refuses `.` and `..` segments including percent-encoded spellings, so such a destination cannot be parsed, authorized or sent. Regression: `a_dot_segment_cannot_escape_a_path_scoped_grant`, `an_authorized_request_carries_no_dot_segment`. |
| Medium | A configured **loopback** MCP endpoint was authorized under a substituted `Policy::for_user_profile(None)`, discarding the owner's deny list, working profile and pre-approvals. `ClientConnector::open_client` now applies the owner's policy to every endpoint and keeps only the zone decision. |
| Low (latent) | `settle` was not idempotent. A second internal call would have released another exchange's reservation and counted one transfer twice. It is now refused, and `settlement_is_idempotent_under_repeated_finish` plus `an_unread_response_charges_its_reserved_ceiling_once` pin the accounting. |
| Medium (found by the live read) | GitHub rejects an API request with no `User-Agent` and answers `403` with no body. The adapter now sends `RCommander/<version>`. This was reproduced against api.github.com and is asserted in the mock suite. |
| High on Windows (found by hosted CI) | Hosted Windows CI on PR #40 fails three download tests. The guard needs the canonical identity of the workspace, but the *reported* artifact path was that canonical `\\?\C:\...` form rather than the path the caller approved, so `artifact.path == workspace.join(name)` and `starts_with(workspace)` were both false on Windows. `Directory` now keeps the caller's absolute path for policy checks and reported paths and the canonical identity for the pinned descriptor and the rename. Verified by native Windows CI, not by cross-compilation. |
| Documentation | The catalogue was described inconsistently with the runtime: `web.download` *does* create a local file. It stays non-destructive because it can never replace an existing one, and the distinction is now stated and tested (`the_catalogue_is_mutating_for_a_download_and_never_destructive`). |

### Phase 37.3 — read-only GitHub and remote Git research

`rc-research::github` implements the vertical slice the roadmap lists next.

| Step | Implementation and evidence |
| --- | --- |
| 37.3, adapter (`166e0fb`) | Repository metadata and default branch; branch, tag and commit resolution with annotated-tag dereference; recursive tree and per-directory listing; file retrieval with an exact inclusive line window; README; issues excluding pull requests; pull requests with head and base commits; releases; comparison of two pinned commits; license detection. Every exchange is an `AuthorizedEgress` permit bound to the caller, method, exact destination and live grant revision — no second authorization engine and no raw client. `AuthorizedEgress::get_request` adds adapter headers to a GET the permit already bound; it cannot carry a body. |
| Evidence contract (`166e0fb`) | Every answer carries `repository`, `requested_reference`, `resolved_commit`, `reference_is_mutable`, `path`, `line_range`, `api_url`, `retrieved_at`, `status`, `content_hash`, the reported `rate_limit`, and `untrusted: true`. A branch or tag is reported as mutable; only a 40-character commit id is repeatable. `citation()` renders `owner/name@<commit>:<path>#L2-L3`. |
| Honest incompleteness (`166e0fb`) | `Link`-header paging bounded by `max_pages`, entry and item limits, server-truncated trees, binary and oversized files, absent README, absent license and symlink entries are all reported instead of smoothed over. A rate limit is a typed answer carrying the reset time and is never retried. |
| Catalogue and dispatch (`ec5d93e`, `e40d795`) | Nine `github.*` tools published by `rc-research::tools`, dispatched by `ResearchService::call_tool`, routed by `rc-agent::ResearchHost::owns` (one table for `tools/list` and `tools/call`) and owned by `rc-runtime::ResearchTransport`. `rc-core` gains `[agent.research.github]` with an explicit repository list, an optional HTTPS `api_base` and an optional secret-store `token_account`; no token can be written into the configuration. |
| Application integration (`e40d795`) | `AppResearch` builds the adapter with its own single-origin grant, the approved-repository list and a token resolved from the existing secret store. Application tests drive the real host against a loopback API fixture: registration, dispatch, repository scoping with zero requests when the repository is not approved, secret-store resolution and a registration failure for an empty account. |
| User documentation (`2147120`) | `Docs/MCP agents/en.md` and `cs.md` describe the scope, the HTTPS rule, the token account and what an answer does and does not prove; both state that retrieved repository text is data, never authority. |

Dead ends accepted rather than worked around: GitHub has no read-only
"search across all code" endpoint usable without a heavier scope, so this slice
does not claim global code search; the roadmap already says local Git is not
global code search. `rc-git` was not linked into `rc-research`, because that
would add the vendored `git2` dependency to a crate whose job is remote reads;
Git's own reference semantics are modelled directly in `github::reference`.

### Verification

Linux x86_64, Rust and Cargo 1.97.1, isolated `RCOMMANDER_CONFIG_DIR` fixtures,
logs in `target/review-2026-11-30/`.

| Sequential command | Result |
| --- | --- |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo test --locked --workspace` | 2,240 passed, 0 failed, 3 ignored, exit 0 |
| `cargo test --locked --workspace --all-targets` | 2,217 passed, 0 failed, 3 ignored, exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace` and `--release` | both exit 0 |

77 tests were added. The three ignored tests are the two pre-existing opt-ins
(`sftp_against_a_real_server`, `render_snapshots`) and one **new** deliberately
opt-in live read-only GitHub smoke test, which is ignored because external
service availability must never decide whether the ordinary suite is green.

- **Live external evidence (executed):** `RCOMMANDER_LIVE_GITHUB=1 cargo test
  --locked -p rcommander --test live_github -- --ignored` read `rust-lang/rustlings`
  from api.github.com: default branch `main`, tree resolved to commit
  `5d937361…` with 366 entries, `README.md` 7 lines / 390 bytes, license MIT. This
  is a real external read-only check, not a mock.
- **Mock evidence:** 65 adapter tests plus the application dispatch tests cover
  authorized and denied calls, authentication failure with credential redaction,
  pagination and its page limit, primary and secondary rate limits, missing
  references and files, truncated trees, exact commit and line resolution,
  malformed answers, redirects, cancellation, revocation, grant exhaustion, path
  escape and cache isolation with zero unauthorized socket connections.
- **Windows, native:** the hosted `Windows authentication guard` job runs
  `cargo test` for `rc-agent` and `rc-research` on `windows-latest`, including the
  guarded-placement and junction suite: 125 tests passed in `rc-research`, 0
  failed. This is native Windows execution, not cross-compilation, and it is what
  caught the reported-path defect above.
- **Windows, cross-compiled:** `cargo test --locked --no-run --target
  x86_64-pc-windows-gnu -p rc-network -p rc-research -p rc-agent -p rc-runtime`
  exits 0 with only the two pre-existing cross-target warnings
  (`SystemProxyReport::unsupported` and an unused `mut` in a protocol fixture).
  That is a build check, not runtime verification.
- **Hosted CI on this branch:** green.
  [Run 46505444904](https://github.com/afrowaveltd/RCommander/actions/runs/46505444904)
  at `29a001a` passed the `Linux workspace` job (format, workspace tests, clippy
  with `-D warnings`, and the release build) and the
  `Windows authentication guard` job. The earlier run of the same branch
  ([46503430357](https://github.com/afrowaveltd/RCommander/actions/runs/46503430357))
  passed Linux and failed Windows on exactly the three download tests fixed here,
  which is the red evidence for that correction.
- **Hosted CI on the base branch:** `work/egress-research-hardening` (PR #40) is
  **red on Windows** for the same three download tests at the reviewed revision.
  This branch fixes it; merging this branch is what makes that job green.

### Known limitations and remaining risk

- `rc-network` still exports a raw `Client` and `http::get`/`post_json`. Inside
  the permit there is no bypass, but another crate can choose the other API:
  `rc-llm` and `diagnostics` do, for the configured model endpoint and a
  connectivity probe. Closing this needs a reviewed refactor or a lint, not an
  opportunistic edit, and is the outstanding half of NET-04.
- `rc-agent`'s own fallback still mints a per-endpoint loopback grant under
  `Policy::for_user_profile(None)` for callers that pass no broker (the agent
  panel, the chat tool loop and the plugin caller). The application connector
  path was corrected here; routing every caller through one application broker is
  the recommended next step and is recorded as NET-04 continuation.
- `CallerSession` is a `u64` with no broker nonce, so a handle minted by one
  broker can collide with another's. No caller passes a foreign session today.
- A grant bounds response bytes but not request bytes; only the caller's own
  limit bounds a POST body.
- On Windows, download placement relies on share-mode locks rather than an
  inode identity check, performs no owner or ACL test, and cannot detect a
  directory swap; the mechanism is sound but weaker to audit than Linux.
- macOS has no download destination guard, so configuring a workspace fails
  registration and withdraws the network-only tools with it.
- GitHub research is configuration-only: there is no panel, no saved-source
  notebook and no `research.save`/`research.cite` yet (37.6). Pagination follows
  one forward chain; there is no conditional-request cache, so a repeated read is
  a repeated request against the rate limit.
- The adapter returns repository text for a model to read. Prompt-injection
  resistance is a property of the surrounding agent prompt, not of this crate;
  what this crate guarantees is that retrieved text carries no authority and is
  flagged untrusted on every answer.

### Pull request

[#41](https://github.com/afrowaveltd/RCommander/pull/41) targets
`work/egress-research-hardening`, because that branch's work is not in `main`
yet; `main` should receive both together after its own verification. Nothing here
was merged, force-pushed or published to `main`. The two opt-in live/snapshot
jobs were not dispatched, so the real SFTP round trip and the UI snapshots remain
unexecuted for this revision.

### Recommended next assignment

1. Route the remaining MCP callers (agent panel, chat tool loop, plugin caller)
   through one application-owned `EgressBroker` with the owner's policy, closing
   the rest of NET-04; add the `deny_paths = ["mcp.http"]` regression the earlier
   review asked for.
2. Then 37.4: inspect the published Microsoft Learn MCP tool schemas and endpoint
   behaviour rather than assuming them, and reuse this module's evidence and
   cancellation contracts.
3. Keep 37.6 (research records, source notebook and cache) after that; the 1.0
   controlled self-development acceptance gate stays open until the end-to-end
   demonstration is independently verified.

## NET-04 completion and Git-safety safeguards (2026-11-30, second assignment)

Continuation branch `review/github-research-37-3` (PR #41), started from
`aab9cf30c4a94345a9a2f45c2e99cf2a167f70b0`, which was the reviewed head of the
first continuation. The reviewed code revision is
`cfe5f9531f3b10d59b36b98c6e2b33b36a5ed772`. Phase 37.4 and the 1.0 controlled
self-development gate remain open.

### NET-04 — one application egress authority (highest priority)

The review had recorded the outstanding half of NET-04: the agent panel, the chat
tool loop, plugin sources and the AI diagnostics page each reached an HTTP MCP
endpoint through a broker they built themselves — from a **default** policy, with
a `mcp-egress-<pid>-<n>.log` per connection — while `rc_agent` minted the grant.

**Reproduced first** (`target/review-2026-11-30/net04-red.log`): a plugin call
reached an endpoint the owner had put on the deny list, and an MCP exchange left
no event in the application audit trail.

| Correction | Evidence |
| --- | --- |
| `rc_agent` no longer authorizes itself: `HttpChannel` requires the caller's `EgressBroker`, the permissive loopback fallback is gone, and the public grant-minting `McpClient::endpoint_egress` was removed, so the transport crate cannot produce a grant at all. | `a_denied_policy_stops_production_mcp_discovery_without_a_connection`, `a_denied_policy_stops_the_plugin_caller_without_a_connection`, `an_http_channel_never_authorizes_itself`; every `rc-agent` fixture now names the endpoint it approved. |
| `rc_core::audit::SharedAudit` + `EgressBroker::with_shared_audit`: the local policy engine and the broker append to one hash chain instead of two files. | `every_mcp_http_exchange_is_recorded_in_the_application_audit_trail` asserts an `mcp.http` event in `audit.log` **and** that no `mcp-egress-*` file exists. |
| `rcommander::model::egress::AppEgress` owns one broker for the owner's policy, rebuilds it exactly when the policy changes, and registers one bounded grant per exact endpoint origin. | `the_security_page_can_see_and_revoke_the_exchange_grant`: the grant is enumerable through `Model::egress_broker()`, revocable, and revocation is **sticky** — the next connection is refused with `egress.deny.grant_revoked` and opens no socket. |
| `ClientConnector::for_model` and the new `for_authority`, `ServerCaller` (plugin source) and the discovery path all authorize through it; a connector with neither a test broker nor the authority refuses an HTTP endpoint. | The four tests above, plus the whole existing `rc-agent` and `rcommander` suites re-run unchanged in behaviour. |
| `Model::audit` became the shared trail with `audit()`/`set_audit()` accessors, so every local decision and every brokered exchange are recorded once. | `cargo test --locked --workspace` (2,252 passes) including the existing audit-chain tests. |

**Inventory of remaining raw HTTP consumers, classified rather than removed**
(owner instruction: distinguish a scoped transport from a bypass):

- `rc_llm` — one HTTP client bound at construction to the **single configured
  provider origin** (`Scope::authorize(target, …)`), admitted upstream by
  `allow_remote_models` and model verification. Legitimate scoped transport; it is
  not an arbitrary-destination client. Migrating inference to one-shot egress
  permits would change streaming and token accounting and is a reviewed
  refactoring, not an opportunistic edit.
- `rc_network::diagnostics` — the connectivity probe for the proxy/model pages,
  also bound to one configured target. Legitimate scoped transport; the egress
  broker already offers `WebOperation::Probe` for a future migration.
- The MCP HTTP transport — now strictly inside the application authority (above).
- The approval bridge (`rc_agent::bridge`) — inbound-initiated loopback IPC with
  its own token, not an outbound web request. Recorded here so a future reviewer
  does not mistake it for a bypass.

No API was removed to make a test pass, and no provider integration was broken.

### Git safety and agent workspace (owner direction, AG-01…AG-06)

[AGENTS.md](AGENTS.md) now carries the seven safeguards the incident taught
(discard nothing uncommitted without the owner, inspect the tree first, verify a
recoverable checkpoint, prefer an isolated worktree, commit verified units,
never rewrite shared history, report data loss honestly).

[Docs/AgentWorkspaceSafety-2026-11-30.md](Docs/AgentWorkspaceSafety-2026-11-30.md)
records the acceptance requirement with stable IDs, each naming the phase that
already owns the mechanism (25.1–25.10, 32.1–32.2, 15.8, 16.0f–16.32, the Agent
Feedback Registry). It states plainly what is implemented, what is deliberately
**not** built (no second checkpoint engine, no silent auto-commit, no claim of
crash recovery) and what evidence is still required.

The runtime slice the architecture supports is implemented:

| ID | Implemented | Evidence |
| --- | --- | --- |
| AG-02 | `model::checkpoint` records repository, branch, `HEAD`, dirty count, reason and time in one JSON file under `<config>/checkpoints/`, written through a temporary file and an atomic rename, then read back and compared field by field. | `a_checkpoint_records_the_branch_and_head_and_reads_back`, `a_truncated_record_is_refused_instead_of_half_trusted` |
| AG-02 / AG-03 | `Model::git_checkout` and `Model::git_create_branch` record the checkpoint **first** and refuse to touch the repository when it cannot be recorded; recording stages, stashes and discards nothing. | `a_branch_switch_records_a_checkpoint_the_owner_can_return_to`, `an_unwritable_checkpoint_directory_is_a_failure_not_a_warning`, `dirty_state_is_counted_without_changing_the_repository` |
| AG-04 | Recovery is executed, not assumed: the test switches to a new branch, then returns to the recorded branch and commit. | `recovery_from_a_recorded_checkpoint_actually_restores_the_branch` |
| AG-01, AG-05 | Open. Branch-per-assignment is practice; the Feedback Registry is still a contract, not a running queue. | recorded above, not claimed as done |

`rc_git::GitRepo::init` was added so a repository's initial branch is explicit
instead of inherited from `init.defaultBranch`. Two status strings were added in
all three bundled packs (`locales/` and `crates/rc-i18n/locales/`, which the crate
includes).

### Verification (this assignment)

Linux x86_64, Rust/Cargo 1.97.1, isolated profile directories, logs in
`target/review-2026-11-30/`.

| Sequential command | Result |
| --- | --- |
| `cargo fmt --all -- --check` | exit 0 |
| `cargo test --locked --workspace` | 2,252 passed, 0 failed, 3 ignored, exit 0 |
| `cargo test --locked --workspace --all-targets` | 2,229 passed, 0 failed, 3 ignored, exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace` and `--release` | both exit 0 |

12 tests were added in this assignment (4 NET-04 authority tests, 7 checkpoint
tests, 1 transport regression). The three ignored tests are unchanged: the two
pre-existing opt-ins and the opt-in live read-only GitHub smoke test.

### Known limitations and remaining risk

- `AppEgress` rebuilds the broker when the policy *value* changes. A policy
  object mutated in place elsewhere is still invisible to a live broker; the
  application replaces `Model::policy` wholesale, so this is consistent today, and
  a future in-place mutation would need an explicit rebuild call.
- The plugin caller and the discovery path now fail closed without the
  application authority. An embedder that builds `ClientConnector::from_settings`
  directly gets an error for an HTTP endpoint instead of a silent default policy —
  intended, but it is a behaviour change for such an embedder.
- `rc_llm` and `diagnostics` remain scoped transports, not brokered exchanges
  (classified above). Closing that gap is a reviewed refactoring with streaming
  and accounting impact.
- The checkpoint guards the two branch commands that exist. Stage, commit, merge,
  pull and push already go through the policy engine and their own confirmations;
  they do not yet record a work checkpoint, and AG-01/AG-05 are open.
- `Directory` on Windows still relies on share-mode locks rather than an inode
  identity check, and macOS has no download destination guard (unchanged from the
  previous assignment).

### Recommended next assignment

1. **Phase 37.4 — Microsoft Learn.** The endpoint is the documented
   `https://learn.microsoft.com/api/mcp`, a streamable-HTTP MCP server whose
   published tools are `microsoft_docs_search`, `microsoft_docs_fetch` and
   `microsoft_code_sample_search`. Implement it as an **MCP client** through the
   transport that already exists (`rc_agent::McpClient` + the application egress
   authority), not as a second HTTP client: discover the tool schemas at runtime
   rather than hard-coding them, and note that the service rejects a request whose
   `Accept` header omits `text/event-stream` — verify the header the transport
   actually sends before claiming compatibility.
2. Then AG-01 (enforced worktree isolation) and AG-05 (mistake evidence in the
   Feedback Registry), which are the two open items above.
3. Keep the 1.0 controlled self-development acceptance gate open until the
   end-to-end demonstration is independently verified.

### Hosted CI on the exact verified revision

[Run 46511514796](https://github.com/afrowaveltd/RCommander/actions/runs/46511514796)
dispatched on `review/github-research-37-3` at
`f4eb56ef4576917d262e81c63243a30da78fd344`:

| Job | Result |
| --- | --- |
| Linux workspace (format, workspace tests, clippy `-D warnings`, release build) | passed, 9m41s |
| Windows authentication guard — native `windows-latest`, `rc-agent` and `rc-research` including the guarded-placement, junction and MCP HTTP suites | passed, 4m34s; 125 `rc-research` tests passed, 0 failed |
| Real SFTP (opt-in) and Headless UI snapshots (opt-in) | not dispatched — unexecuted for this revision |

The two opt-in jobs were deliberately not run: they need a live SFTP fixture and a
window, and neither is required by this assignment. They remain unverified here
and are not claimed as passes.

## Progressive original-file reader — bounded core ranges (2026-12-01)

First independent implementation slice of issue #30. The existing guarded
`TextTarget` now supports `read_range(policy, now, offset, maximum_bytes)`,
with a 4–8192 byte limit, explicit inclusive start and exclusive next offset,
captured size, EOF and truncation. Existing `read` delegates to the first
range and remains compatible. Each call checks policy and the pinned
original, retains UTF-8 boundaries and validates the expected number of
bytes and path metadata after reading. No write/copy, new permission or
arbitrary path resolution. EOF proves only that the requested range reached
the recorded end, not that previous ranges were inspected.

Test-first commit 8c762b1: reconstruct a synthetic multi-block log with
distinct start/middle/end and a split UTF-8 character, assert exact contiguous
coverage and unchanged original, empty file/EOF, invalid offsets and limits,
and recheck denial and changed identity between reads. Implementation
aceb440; native Windows original-text suite added to the existing quality
gate (f4e459d). No local Rust toolchain available; exact-head hosted tests and
independent review pending. No claim of executed red/green.

Remaining: tool schema and exact-selected-path integration, adaptive byte
budget, deterministic progress/cursor and rolling summaries, source evidence,
durable resume identity, line-aware blocks, cancellation and provider/tool
round accounting, UI and real end-to-end acceptance. Metadata/handle checks
retain the existing identity model, not an immutable snapshot or a
cryptographic guarantee against same-metadata content changes. A range can
only validate the bytes it reads, not certify the rest of the file as text.
Keep the existing privacy and broker checks; do not simply lift the
four-tool-round limit. No conflict with the separate chat reliability work
in PR #43 is intended.

## Local chat file reading and visible panel context regression (2026-11-30)

Owner observed that ordinary extensionless and configuration files were refused,
selected text reads repeatedly requested confirmation, and the chat lost
awareness of the opposite file panel. Static inspection identified the fixed
extension allow-list, the built-in reader's unconditional Ask trust, and the
external-tool/context exclusion in both chat routes.

The review branch removes the extension allow-list while retaining guarded
regular-file handles, sensitive-target exclusions, the existing UTF-8/8192-byte
limit and content validation. The exact selected original's read-only local
capability uses Allow subject to the existing policy and authorization
invalidation; no new write or network permission is granted. Default work
chat prefers the authorized local panel snapshot and selected reader for a
verified local model, even with MCP tools configured. External tools are withheld
from such turns; the explicit context-free mode allows external tools without
private panel history. Cloud and unverified local-weight providers still receive
no implicit panel data. Existing bounded snapshot limitations remain.

Regression coverage: extensionless and unknown-extension text, binary and
sensitive targets, no redundant confirmation, named-file and panel context with
configured MCP, explicit context-free external-tool behavior. EN/CS/AR locale
copies updated. These are implementation and proposed regression evidence only:
local compilation, test execution, hosted CI and independent review pending.


### Follow-up CI corrections (2026-12-01)

PR #42 at 844f16c failed Linux formatting and two Windows download tests
(run 46518938398). The exact rustfmt diagnostics were applied. At 24ebbc7,
formatting and the authentication/proxy checks passed, but Linux model/tool
contract compilation failed (E0433, missing CommandOutcome import in the new
test) and Windows rc-research reported 124 passes and one failure
(a_collision_can_be_renamed_instead_of_replaced, socket error 10053;
run 46529067206). Remaining Linux workspace/Clippy/release gates were not run.

Corrected the missing test import (ecbf52b). The loopback download fixture
previously did a single TCP read, ignored its result and immediately sent
the response. It now makes accepted sockets blocking with bounded read
timeouts, consumes a complete bounded GET header before responding, and
shuts down its response write side. The same setup applies to the staged
collision/revocation fixture. Added complete, incomplete and oversized
header checks (5c75cf8, 6fcd0c9). Production download/authorization code and
all original security assertions are unchanged. This corrects an identified
fixture defect; whether it resolves the observed Windows error remains to
be verified by native CI. No local Rust toolchain available in this review
environment. Exact-head hosted gates, independent review and merge pending.


## Selected original range tool — next slice of #30 (2026-12-01)

Base PR #44 (8fa5332) passed all required hosted quality gates, including the
native Windows guarded text tests, Linux workspace/Clippy/release build
(run 46616206314). Independent review is not yet recorded. This stacked
branch leaves that verified revision unchanged.

The existing local-only read_selected_text tool accepts optional byte
offset and maximum_bytes (4–8192), with unchanged path-only defaults.
Returns actual start_offset, next_offset, total_bytes, eof, truncation,
requested maximum and text. Strict object/path/key/integer validation
retains exact selected-file scope; underlying reader rechecks policy and
identity. Tool definition fingerprint bumped; no added remote tools,
permission, execution or copy. Existing four-round/call limits retained.
Regression commit 7be3616 precedes the transport change b31b7d5; additional
broker integration test 4f40cf9 exercises two reads without an extra
approval, and invalid range/path/argument cases are covered directly.
No local Rust toolchain, no executed red/green claim for this slice.
Requires exact-head hosted CI and independent review, after the base PR.

This is model-directed range inspection, not deterministic whole-file
analysis. EOF is not proof of contiguous coverage. Still needed: bounded
cursor and summary workflow, coverage/provenance, progress, context budget,
safe resume and cancel, real GUI/model acceptance. Do not lift the generic
tool-loop cap just to make a whole-file claim.


### Integration evidence and CI targeting (2026-12-01)

- PR #43 at a20f3993: required gates passed (run 46628317233); Linux workspace 2262 passed, 0 failed, 3 ignored; Windows focused suites 301 passed, 0 failed. Both the GitHub symlink rejection and fragmented-header regression passed on native Windows. Independent re-review remains outstanding.
- PR #44 at 8fa5332: required gates passed (run 46616206314); Linux workspace 2258 passed, 0 failed, 3 ignored; Windows focused suites 306 passed, 0 failed. Independent review remains outstanding.
- PR #45 originally targeted the #44 feature branch, outside the automatic quality-gate trigger (main only), so no tests had run for its range-tool slice. Retargeted to main to test the combined #44/#45 tree; retain separate review history. This documentation commit supplies a synchronize event without altering implementation or weakening gates. Exact-head and combined integration verification remain required. SFTP and UI snapshot opt-in jobs were not dispatched for either verified PR.


## Chat interaction and stream termination review (2026-12-01)

PR #42 at 51c215a passed the exact-head hosted quality gates (46580483958):
Linux fmt, focused contracts, workspace tests, Clippy and release, plus native
Windows auth/proxy/MCP/research (126 research tests, zero failures). Optional
SFTP/snapshots skipped. Merged as 0ca60a9, identical tree; independent reviewer
not available. Windows portable dispatch not exposed by the connected API.

Owner observed a response ending mid-sentence and repeated file-read
confirmation in the older running build. Reviewed shared attached/detached UI,
legacy and routed provider loops, Ollama NDJSON terminal state, tool admission,
approval UI, policy and audit. Current production provider kind is Ollama
(including compatible configured endpoints); other provider protocols need
separate verified adapters. PR #42 already removes redundant consent for the
exact authorized selected local original; confirm in a real current Windows
build, not the old portable ZIP.

Findings and follow-up implementation (fix/chat-interaction-reliability):
- Ollama must report done:true; a reason on a nonterminal frame is not proof
  of completion. EOF/error preserves partial text and shows an explicit
  incomplete-answer system line with technical reason. Worker disconnect
  without terminal event and output length limits are distinct; truncated
  tool requests cannot execute. No automatic replay of side-effecting tools.
- Provider activity, output chunks and tool waits update inactivity timing.
  Pending tool approval suppresses the competing model-wait question and
  has its own status. Enter cannot send a new turn while busy.
- Tool dialog labels distinguish declared read-only, network and execute
  rather than describing every tool as arbitrary execution. Consent remains
  per named tool, not a generic OS permission; external declarations do not
  guarantee harmless behavior. No fictitious backup promise. Czech approval
  wording and EN/CS/AR status keys synchronized in both locale trees.
- Regressions for missing terminal marker, partial output followed by error,
  worker disconnect, output limit, truncated tool calls (zero calls),
  approval wait and effect labels. Added tests before the first source
  changes; no local Rust toolchain, no executed red/green claim here.

Remaining: real Windows GUI acceptance on exact new build; structured
permission strip (four modes) and actual typed/scoped effects (#33), explicit
read Ask/Deny versus local Allow, persistent capability context/selection
indicator, scoped disclosure, per-tool session grants, retry/continue from
partial response with a fresh metered attempt and no replay of admitted
effects, provider protocol and rate-limit fixtures, partial-history provenance,
progressive reading (#30). Review the effects of revocation or provider
changes during multi-round chat and do not claim a complete interaction audit
or supported non-Ollama protocol. New branch requires exact-head CI and
independent review before merge.


### Follow-up native CI (2026-12-01)

At 5ba61ac, Linux formatting, contracts, workspace tests, Clippy and release
build passed (run 46616200537). Windows auth/proxy/provider tests passed;
rc-research had 125 passes and one failure: GitHub symlink rejection received
http.protocol (socket reset 10054) instead of github.unavailable. This test
and its production adapter were unchanged by the chat patch.

The GitHub API fixture accepted a socket from a nonblocking listener without
explicitly setting blocking mode, and could route a partial request after a
read error. Regression a143e29 specifies fragmented, incomplete and oversized
headers; fix 2b5b309 makes the accepted socket blocking with bounded read/write
timeouts, consumes a complete bounded GET header, counts accepted sockets
independently of parsed requests, and shuts down the write side. No production
HTTP or GitHub security assertions relaxed. This is a plausible fixture
correction, not a proven cause of the Windows failure. Exact-head gates and
independent re-review remain pending. The prior review correction
(b5c794e) and warning marker (5ba61ac) are preserved.


### Integration handoff (2026-12-01)

PR #44 (8fa5332) and #45 (ff745b0) passed required Linux and native
Windows gates (46616206314 and 46648960552) and were merged in dependency
order into main (1582133 and e61ee46). PR #43 (a20f3993) passed its own
required gates (46628317233). The merge conflict with the new main is
reconciled on fix/chat-interaction-reliability: both status histories,
the selected-original range description and broker regression, and all
chat reliability fixes are retained. The combined revision requires its
own fresh CI. Independent review/re-review is still outstanding; the
owner authorized integration of green revisions for further development,
not final feature acceptance. The next agent should read current main and
this open PR before starting; do not reimplement these changes.


### Combined CI: MCP handshake fixture follow-up (2026-12-01)

Main e61ee46 passed required gates (46651072697). Combined PR #43 at
3aafab2 passed Linux formatting, tests, Clippy and release, but native
Windows run 46651265462 failed rc-agent's HTTP transport suite (11 passed,
1 failed): a_session_id_is_echoed_and_the_protocol_version_is_reported
reported a request-write transport error during the MCP handshake.

The unchanged loopback fixture had a 500 ms inter-request idle cutoff,
which could close the listener during a delayed legitimate handshake;
accepted sockets also did not explicitly switch to blocking mode. Test
commit 7ef874f exercises a 750 ms delay between initialize and initialized
notification and requires all three responses. Fix d3bce97 removes the idle
cutoff in favor of a drop-owned stop flag and the existing overall deadline,
sets blocking mode and bounded write timeout, shuts down the response write
side, and counts all accepted connections independently of successful parses.
The original session test now explicitly requires three received requests.
No production transport, permissions, protocol assertions or gate settings
were weakened. This addresses concrete fixture defects; the exact cause of
the observed Windows write failure is not proven. Local Rust toolchain is
unavailable, so no local red/green execution is claimed. New exact-head CI
and independent review remain required before merging PR #43.

## 2026-12-01 — Manual AI chat clipboard workflow (#31)

Implemented on `feature/chat-clipboard` from clean `main` at
`fb9230cdc2baec0f62c994766e2e6c21f1f93949`. This branch is independent
of draft PR #46.

- `rc-help::markdown` retains fenced source and original line separators.
  Chat's **Copy code** sends the exact block body through egui's existing
  clipboard output. The fence separator is excluded and intentional blank
  lines are preserved. **Copy response** copies the entire Markdown answer.
  The clipboard buttons work even with command execution denied. Multiline
  and hidden-control warnings appear beside the code.
- Both chat layouts share **Paste clipboard text** beside a scrollable draft.
  The desktop adapter uses the existing locked arboard version for one
  explicit text read. The draft keeps prior text, appends delimited editable
  data and visibly flags imports clipped at a UTF-8 boundary within 16 KiB.
  Empty and unavailable results preserve the draft.
- Clipboard provenance is kept on the draft through edits. Send uses a
  verified local model and an empty tool catalogue. Refusals preserve the
  draft. The existing private-history and export filters protect the turn
  and its answer. UI labels are available in English, Czech and Arabic.
- The new parser contract test initially failed with the missing exact
  source field (`target/clipboard-evidence/red.log`). The advisor harness
  then reproduced the detached Send button failing after multiline import.
  The bounded draft editor corrected it. Focused final runs passed
  `cargo test --locked -p rc-help --lib markdown::tests` (30 tests) and
  `cargo test --locked -p rcommander --lib clipboard` (5 tests) with an
  isolated profile. The fake desktop and advisor exercise explicit copy,
  manual output handoff, draft editing and Send in both chat surfaces under
  a denied execute rule. Other cases cover Unicode, truncation, non-text and
  unavailable reads, localization, and remote and loopback cloud refusal.
- The separate Linux/X11 smoke test used an isolated Xvfb display and the
  already installed `to-clipboard` utility. It piped synthetic Bash output
  into the utility, compared the displayed output and read the exact text
  through the production adapter. The same adapter reported no text for an
  image fixture and unavailable without a display. Local logs and scripts
  are in `target/clipboard-evidence/`. The agent chat Help describes Bash
  and PowerShell handoffs.

### Clipboard verification and DeepSeek handoff

The verified implementation head is
`ec78db6130dd80a7bf2971263d670472df858257`. The branch head containing this
section adds the evidence only. Verification ran on Linux x86_64 with Rust
and Cargo 1.97.1. Each workspace test run used a separate temporary
`RCOMMANDER_CONFIG_DIR`.

## 2026-12-01 — progressive analysis and integration shift

The shift started from clean `main` at
`fb9230cdc2baec0f62c994766e2e6c21f1f93949` (merged #40–45, including #41
through #40). Work is on `feature/progressive-original-analysis`.

### #30 — Progressive original-file analysis

- **Analyze with agent** on a local UTF-8 original over 8 KiB runs an
  application-controlled pass of up to eight brokered reads and local model
  requests. **Continue analysis** resumes the same pinned source and question.
  The original remains read-only. The ordinary original-read tool and its
  four-round ceiling still apply to normal chat tool calls.
- The runtime checkpoint holds the next confirmed byte, a UTF-8 overlap of
  up to 256 bytes, and a bounded rolling model summary. Each model report
  stays in local chat history with the byte span of its source excerpt. The
  application advances only after a usable reply and a fresh identity and
  policy check. Cancellation preserves the last checkpoint received by
  chat. A range that was in flight at Stop can be retried on Continue.
- Routed requests use the configured context and output limits, reserve and
  settle each inference through the existing dispatcher, and report actual
  provider usage when supplied. Legacy routing uses a 4,096-unit byte-based
  sizing estimate and a bounded requested output. Small context windows
  shrink the carried summary and overlap. Context size is an estimate,
  independent of provider usage. Private transcript lines stay out of chat
  exports and remote or external-tool context.
- Baseline on Linux x86_64, Rust and Cargo 1.97.1, with a temporary
  `RCOMMANDER_CONFIG_DIR`: `cargo fmt --all --check` and
  `cargo test --locked --workspace` passed (2,268 passed, 0 failed, 3 ignored).
  Local logs are under `target/progressive-evidence/`. The initial contract
  test failed to compile because there was no continuation entry point
  (`red-contract.log`). The routed 1,536-unit test then reproduced a stall
  after one range until carried context was made adaptive (`focused.log`).
- Focused passes: `cargo test --locked -p rcommander --lib progressive_original_analysis`
  (4), `cargo test --locked -p rc-runtime --lib original_analysis` (1), and
  `cargo test --locked -p rc-core --lib original_text` (8). Fixtures check
  beginning, middle, end and a marker split inside a UTF-8 character,
  cancellation and pinned continuation across panel navigation, changed,
  replaced and deleted sources, duplicate or invalid results, bounded input,
  no workspace copy, and actual versus estimated usage. Providers were
  simulated. Exact-head workspace gates are recorded at the end of the shift.

The checkpoint is session-local. Coverage records show what was read and
submitted successfully. Model-generated interpretations and recurring-event
counts still require verification against the source. Records larger than the
overlap can span excerpts. Windows native acceptance and real local-model
quality are open. Independent review should inspect cancellation and policy
changes at model admission, source identity limitations on Windows, and
privacy marking before any additional use of saved reports.

### Routed chat context lifecycle foundation

`rc-runtime::chat_context` projects eligible transcript history into each
routed request with a known window. Route selection starts with the system
instructions and current request. The worker applies the existing disclosure
filter before selecting history, then budgets for output, message framing,
offered schemas and tool-result headroom. It keeps the entire active turn.
Relevant older exchanges can be retrieved by current question terms. A
relevant exchange that would exceed the available space can contribute
labeled source excerpts. This is extractive compaction with no extra model
call. The original transcript, including unselected exchanges, stays intact.
Token sizing and the existing metered provider receipts remain separate.

The regression reproduced a routed refusal at 944 estimated tokens on a
512-token model (`target/progressive-evidence/context-red.log`), then passed
with the relevant earlier decision and source reference present and private
original evidence absent from the remote request. Focused commands
`cargo test --locked -p rcommander --lib a_small_routed_context` (1) and
`cargo test --locked -p rc-runtime --lib chat_context` (2) passed.
This foundation covers session chat history. Durable task archives, typed
retrieval of independently verified evidence across sessions, semantic
selection and provider-specific tokenizers remain open.

### NET-04 — live MCP policy refresh

The application keeps one MCP egress broker for the life of the model.
`Model::refresh_policy` publishes the owner's new policy to that broker.
It cancels active exchanges on a policy change. Retained sessions recheck
the current policy before the next exchange. Connector and plugin adapters
no longer carry policy snapshots. Existing grants, consumption, revocation
and shared audit receipts stay with the same broker. The broker-injection
seam in `ClientConnector` is test-only.

The loopback fixture first completed a real MCP tool call, then reproduced a
second successful call after denial on archived `cc953b6`
(`net04-red-verified.log`). With the change, five tests passed in
`cargo test --locked -p rcommander --lib model::egress` using an isolated
profile. The new regression exercises a retained live session, connector
and plugin caller, asserts no new connection after denial, checks the shared
audit record, and confirms that removing the deny rule cannot reopen a
revoked grant. A preliminary check used the client's cached tool catalogue.
The checked regression now calls the tool through the real transport.

Remaining raw HTTP migration depends on the request contracts. Provider
inference and readiness still use `rc_llm::OllamaProvider` at a configured
origin. The proxy wizard uses configured destinations in
`rc_network::diagnostics`. MCP HTTP already uses brokered permits on both
loopback and HTTPS. Headless research has the broker of its own process.
The compatibility helpers in `rc_network::http` had no production call
sites in the workspace search. FTP, SFTP and the inbound approval bridge
are separate protocol paths.

Start further NET-04 integration by threading an existing
`WebOperation::Probe` permit through the user-triggered HTTP diagnostic
path and checking cancellation, destination and audit receipts. Provider
migration then needs a typed streaming request on the egress broker with
operation, destination and disclosure scope. Feed that permit into
`rc-runtime::Dispatcher` and into legacy chat and model verification before
replacing the low-level provider transport path. Keep token quota receipts
with dispatch and byte accounting with egress. Prove metadata probes and
generation boundaries, remote denial, local inference, interrupted streams,
and grant revocation before changing defaults. Review endpoint configuration
invalidation separately from owner policy updates. Provider and proxy
transport migration remains pending.

### Follow-up questions in the same conversation

The localized **Return to chat** action closes the current reader
checkpoint, preserves the draft and keeps the private reports in the
transcript. Each report includes its source path and the excerpt's actual
byte span. A follow-up through ordinary verified local chat can use those
reports without rerunning the progressive scan. The existing remote and
external-tool disclosure filters apply. The expanded fixture in
`cargo test --locked -p rcommander --lib progressive_original_analysis`
passed all four tests. Its follow-up assertion checks that exactly one new
model request was made, prior reports and source references were present,
and raw source text was absent.

### Verification and handoff to DeepSeek

The starting revision was `fb9230cdc2baec0f62c994766e2e6c21f1f93949`.
The verified implementation head is
`ab102f875b5090339a34ce7561d52ca60c1290ca` on
`feature/progressive-original-analysis`. The branch head containing this
section adds the evidence and handoff only.

| Commit | Implementation |
|---|---|
| `1df4ca2` | `rc-core::original_text`, `rc-runtime::original_analysis`, and the local chat worker implement guarded checkpoints and progressive analysis. |
| `cc953b6` | `rc-runtime::chat_context` and routed chat fit eligible history around the active turn. |
| `58fe010` | `rc-network::egress` and the app's MCP and plugin connectors share live policy and retain grant state. |
| `ab102f8` | The chat UI retains private reports with source references for follow-up. English, Czech and Arabic UI strings and English and Czech Help were updated. |

Final Linux gates used Rust and Cargo 1.97.1 on x86_64. Each test
invocation set a separate temporary `RCOMMANDER_CONFIG_DIR`.

## 2026-12-01 — independent review, combined integration and system discovery

Work started from clean `main` at
`fb9230cdc2baec0f62c994766e2e6c21f1f93949`. The two drafts were reviewed
independently and in isolated worktrees, then reconciled on
`integration/progressive-clipboard-2026-12-01`.

### Reviewed revisions

| Item | Revision | Branch |
|---|---|---|
| PR #46 | `c85db2a` (implementation `ab102f8`) | `feature/progressive-original-analysis` |
| PR #47 | `320b085` (implementation `ec78db6`) | `feature/chat-clipboard` |
| PR #46 review | `d9b7668` | `review/pr46-adversarial` |
| PR #47 review | `8e98b12` | `review/pr47-adversarial` |

Both drafts were reproduced from their own worktrees with an isolated
`RCOMMANDER_CONFIG_DIR`. `cargo test --locked --workspace` passed at
`c85db2a` with 2,277 passed, 0 failed and 3 ignored, and at `320b085`
with 2,273 passed, 0 failed and 3 ignored. Those counts match each
handoff exactly. The three ignored tests are the existing opt-in live
SFTP, live GitHub and snapshot jobs.

### Independently reproduced and confirmed

- Progressive analysis: coverage is contiguous, the overlap is always
  the exact bytes before the new range, a read always advances, and
  every prepared request fits the declared window. Checked across four
  context sizes and three output reserves over a 12 KiB multi-byte
  source (`rc-runtime` `every_prepared_request_fits_the_window_and_keeps_the_overlap_contiguous`).
- Coverage discipline: gaps, repeats, wrong totals, false EOF claims,
  empty reports and oversized reports are refused without moving the
  saved position.
- Source identity: an in-place same-size rewrite with a restored
  modification time is refused. The added `ctime` comparison is
  load-bearing — the test fails when that comparison alone is removed
  (verified by removing it and re-running).
- Clipboard copy: exactly one structural line break is excluded before a
  closing fence; CR, CRLF, interior blank lines and trailing spaces are
  preserved verbatim; an unterminated fence keeps the document's last
  separator because there is no fence break to remove.
- Clipboard import: the 16 KiB cap is exact and applies only to pasted
  data; a paste that repeats the boundary marker stays private data.
- Disclosure: reports, source bytes, analysis-mode questions and answers
  derived from private evidence stay out of remote requests, while a
  local follow-up can still recall them. This holds for both features
  because the existing `LocalContext` reporting marks an answer that used
  retained local context as local.

### Defects found and corrected

- **Combined regression (both drafts):** an unfinished progressive
  analysis in the same conversation reported its completion through the
  earlier `done && progressive.pending()` branch, so a successful
  clipboard turn never released its private draft. The draft survived as
  if the turn were still running. `release_sent_clipboard_draft` now runs
  for either successful outcome (`progressive_analysis_resumes_unchanged_after_a_clipboard_turn`,
  which failed before the change).
- **Combined precedence:** a clipboard turn now suppresses both analysis
  modes and, because the checkpoint is no longer overwritten by a turn
  that is not a pass, an unfinished analysis survives it.
- **Combined control flow:** Continue is refused while a clipboard draft
  is pending, instead of silently sending the draft as the next analysis
  question.
- **Review finding, PR #46:** the reply-size contract (4,096 bytes) was
  enforced but never stated to the model, so a verbose model halted the
  analysis with a contract it had not been given. The prompt now states a
  limit that is safe at the widest UTF-8 encoding, and a test ties the
  stated limit to the enforced one.
- **Review finding, PR #47:** `rc-help` copy text had no regression test
  for CR-only separators, an empty body, a shorter inner fence run, a
  longer closing fence, or an unterminated fence.

### Residual limitations recorded, not fixed

- A question the user types in an ordinary later turn is still eligible
  for remote disclosure even in a conversation that carries private
  evidence. Protecting it would make the conversation permanently
  local-only, because the privacy marking would cascade. The evidence and
  every answer derived from it are withheld; the user's own words are not.
- The Unix change-time check cannot see a same-size in-place rewrite that
  lands in the same timestamp tick on a file system with a coarse change
  time (demonstrated on this host's `tmpfs`). The pinned handle would then
  read the new bytes while reporting the pinned identity. Windows
  additionally has no equivalent of `ctime`. A content-hash or
  first-block compare at range time is the follow-up.
- The transcript source-reference line is formatted with `Debug`, so a
  Windows path appears with doubled separators. Cosmetic only, and it is
  left as is because quoting is what keeps an adversarial file name from
  injecting Markdown into the transcript.
- Clipboard fallback on a pure Wayland session without XWayland is not
  verified here; the X11 path and the widget-level flows are.
- Native Windows, macOS and Wayland clipboard acceptance remains
  unverified. Cross-compilation is not runtime verification.

### Combined integration verification

`integration/progressive-clipboard-2026-12-01` merges `review/pr47-adversarial`
into `review/pr46-adversarial` with no history rewritten and no commit
discarded. Conflicts were resolved in favour of keeping both features and
both test sets; the locale packs and `ImplementationStatus.md` keep both
sets of additions, and locale key parity is asserted by the existing
`rc-i18n` tests.

The combined behaviour is covered by:

- `progressive_analysis_resumes_unchanged_after_a_clipboard_turn` — the
  clipboard turn offers no reader, does not read the analysis source,
  leaves the checkpoint intact, and the analysis then continues past it.
- `analysis_controls_and_clipboard_controls_share_both_surfaces` — the
  embedded and detached layouts show Return to chat and Paste clipboard
  text together in analysis mode, and Copy code still emits the exact
  block body under a denied execute rule.
- The per-feature privacy, copy, import and window tests described above.

### #33 — read-only host and toolchain inventory (new unit)

`rc-core::system_info` is the shared deterministic discovery service
(21.1, 36.1). It reports the platform, the effective process privilege,
available shells, language runtimes, compilers and build tools from a
declared catalogue, and distinguishes `Detected`, `Configured`,
`Verified`, `Permitted` and `Unknown`.

- Discovery runs nothing. `Detected` means an executable file was found;
  `Configured` means a variable named a toolchain that is not on the
  search path; a tool that was not found is `Unknown`, not missing; an
  empty search path is reported rather than read as absence.
- `Verified` and `Permitted` exist for a later brokered probe and are
  never produced by discovery, so discovery cannot be mistaken for
  authority to run a program.
- `Summary` is the only disclosure shape and a `RemoteSummary` has no
  place for a location, so a path cannot leak through a new call site.
- The preferred standalone-script runtime follows the owner order — .NET,
  then Python 3, then Node.js — for a runtime established to be present.
- Live evidence on this Linux x86_64 host: 17 detected, 9 unknown, 0
  verified, 0 permitted, privilege `standard`, preferred runtime
  `dotnet`. The test asserts only invariants, so it passes on a machine
  with no tools at all.

Coverage is by fixture host and by this host only. No version string is
reported for anything, because a version needs an authorized execution.
The application and the agent tool catalogue do not consume the service
yet: offering a builtin tool next to MCP tools needs a multiplexing
transport in the broker path, which is deliberately the next unit rather
than a second authorization engine. Nothing here installs, executes,
elevates or discloses.

### Hosted gate evidence for the combined revision

Draft PR #48 (`integration/progressive-clipboard-2026-12-01`) is the first revision
in this shift to run the authoritative hosted gate, because
`.github/workflows/quality-gates.yml` triggers on a pull request to `main` only.
Every required job passed:

| Job | Result | Steps |
|---|---|---|
| Linux workspace | pass (11m17s) | formatting, authentication guard, model and tool contracts, workspace tests, Clippy, release build |
| Windows authentication guard | pass (3m26s) | Windows account lock/cleanup, **guarded original text ranges**, isolated proxy contracts and provider transport, MCP HTTP and guarded artifact placement |
| Wallet tests (ubuntu-latest) | pass (44s) | quota wallet |
| Wallet tests (windows-latest) | pass (1m50s) | quota wallet |
| Headless UI snapshots (opt-in) | skipped | opt-in, not requested |
| Real SFTP (opt-in) | skipped | opt-in, not requested |

The Windows job runs `cargo test --locked -p rc-core --lib original_text::tests`
natively, so the progressive-analysis range and UTF-8 boundary code in #46 now has
Windows-native execution evidence, which both handoffs listed as outstanding. The
Unix-only change-time test added by this review is compiled out there by
`#[cfg(unix)]`. Windows native *clipboard* and *analysis UI* acceptance remains
unverified: no hosted job drives the chat surfaces.

The two review branches (`review/pr46-adversarial`, `review/pr47-adversarial`)
target the draft feature branches, so they do not trigger the hosted gate; their
verification is the local gates recorded above. Retargeting them to `main` after
the drafts land would give them hosted evidence too.

## 2026-12-01 — get_system_info, private conversations and content identity

This shift continues draft PR #48 (`integration/progressive-clipboard-2026-12-01`,
`c63e1a4`) on `followup/system-info-and-privacy`. Nothing was rewritten,
rebased or force-pushed, and the earlier drafts are untouched.

### #33 — `get_system_info` is now reachable by the assistant

The inventory added in the previous shift was a library with no consumer. It is
now a built-in agent tool on the ordinary broker path.

- `rc-runtime::native` adds a `NativeTool` contract, an in-process registry and
  the `Multiplexed` transport. One `ToolBroker` call reaches either a built-in
  tool or an MCP tool, with the same policy decision, approval question,
  cancellation handle, receipt and audit line. There is no second
  authorization path, and a model cannot reach a built-in by naming an MCP
  server.
- `rcommander_builtin/get_system_info` offers a typed schema. `sections` may be
  requested independently (`platform`, `privilege`, `shells`, `runtimes`,
  `compilers`, `build-tools`, `capabilities`); the default answer is the
  platform, the privilege, the runtimes and every present capability, plus the
  preferred script runtime and a status tally.
- `Detected`, `Configured`, `Verified`, `Permitted` and `Unknown` stay
  countable in the result, and discovery still never produces the two
  privileged states.
- No location, user name or host name is returned. There is deliberately no
  argument that asks for a path, and the result states in words that discovery
  grants no permission to run anything.
- `OfferedTool` now carries its own description, so a built-in states its
  contract once instead of being special-cased by name.

**Live acceptance.** With `ornith-1.5:9b` on loopback and a temporary profile,
the model answered all three acceptance questions from the tool:

| Question | Answer from the tool |
|---|---|
| Which operating system and architecture? | Linux, x86_64, 64-bit |
| Which languages and SDKs are available? | dotnet, python3, node, java, perl, php; cargo, make, cmake — with the "detected only, nothing executed" caveat repeated verbatim |
| Which shell, and can we prepare a standalone C# script? | .NET as the preferred script runtime, pwsh/bash/sh as shells, execution still requiring authorization |

Six audit decisions were recorded, all `Approved`. Evidence, including the
sanitized log and the harness source, is under `target/live-evidence/`
(`live_sysinfo_v2.log`, `live_system_info.rs`). The harness is not committed:
it needs a live model.

### Defect found by the live run and corrected

The tool was offered but **unreachable in the default configuration**. With no
workspace open, the panel snapshot counted as private context and
`round.tools.clear()` withdrew the whole catalogue, so the model correctly
answered that no system tool existed.

The rule it tripped protects one thing: a configured MCP tool receives
model-generated arguments and may send them to a server, so private panel
metadata and such a tool must not coexist. A built-in tool has a closed typed
argument set and a result that never carries the context, so it is not an
outbound path for the snapshot.
`ToolRound::offers_external_tools` is now the question the rule asks, and both
sides of the mutual exclusion use it: `withdraw_external_tools` keeps the
built-ins, and the context is offered when only built-ins remain. The clipboard
turn keeps its reviewed contract of no tools at all. Regression test:
`the_built_in_inventory_is_offered_in_ordinary_chat` and the round-trip test.

### Private conversations

The residual boundary recorded after the last shift is closed with an explicit
application-owned state, not by sanitising prose.

- `model::privacy::ConversationPrivacy` records which local evidence entered the
  conversation (a selected original, clipboard text). It is application
  metadata: no model output, delimiter or provider claim can change it.
- A private conversation is answered by a verified local model or not at all.
  The routed path tells the router before it selects a connection; the legacy
  path checks the provider's own weights in the worker, because loopback is not
  the same fact as local weights (a cloud alias is reached on loopback too).
  A refusal undoes the turn it would have added and gives the question back,
  because nothing left the machine.
- A private turn withdraws configured MCP tools and keeps the read-only
  built-ins.
- The way out is explicit and reviewed: `chat_request_public_context` shows the
  evidence kinds, the withheld and shareable counts and bounded local-only
  samples, and the confirmed action starts a **clean** public conversation. The
  transition refuses while an answer is running. Nothing is redacted
  automatically, because that cannot be guaranteed.
- The chat surface shows a localized indicator naming the evidence, with the
  transition offered beside it, in English, Czech and Arabic.

Clipboard provenance is now structured rather than textual. Each import records
its own identifier, byte span, size and truncation; the boundary label carries
that identifier, so a pasted snapshot cannot forge a matching marker; and the
model is told the exact size instead of inferring a boundary from prose.

### Content identity for originals

`rc-core::content_identity` closes the identity weakness: a same-size in-place
rewrite with a restored modification time was invisible to the metadata check,
and Windows has no change time at all.

- The fingerprint records exactly the bytes a reader delivered, in 64 KiB
  blocks, and verification re-reads those bytes through the guarded handle. No
  copy, no write, no seek outside the handle.
- `Coverage` is typed so a windowed check cannot be mistaken for a complete
  one: at or below 64 MiB every delivered byte is compared; above it a 4 MiB
  head and 4 MiB tail window are compared and the result reports how many bytes
  were left unexamined. The transcript says the same thing.
- The progressive checkpoint carries the fingerprint, verifies it before a pass
  adds anything, and **discards itself and its carried summary** when the file
  no longer holds the analysed bytes, so stale reports are invalidated rather
  than continued from.
- Adversarial coverage: a one-byte rewrite at the beginning, the middle and the
  end of the analysed prefix, size and modification time restored, is detected
  with no further model call; a rewritten body and a replaced path are refused
  in `rc-core`; a revoked read grant stops the re-read. The positional test
  fails when the verification call is removed, so it is load-bearing.

Remaining race, stated rather than implied: verification compares what was
delivered with what the file holds *now*. A writer that changes the file after
the comparison and before the next read is caught by the next checkpoint, not
by this one. Above 64 MiB the middle of a very large prefix is not compared at
all.

### NET-04 — the diagnostic probe gap is latent, verified

`Probe::run` (`rc-network::diagnostics`) still opens its own TCP connection and
HTTP exchange with no egress session, and `EgressBroker::probe_request` exists
but is called by nothing. A workspace-wide search confirms the probe path has
**no production consumer**: `proxy_setup::probe_for` is referenced only by its
own tests, and `Probe::run` only by `test_ports` (also unconsumed) and tests.

Threading the permit before the wizard is wired would add unexercised code and
a half-connected second path, which the roadmap forbids. The migration order is
therefore: wire the proxy wizard's test action, then pass an authorized
`EgressRequest::Probe` session into the exchange, keep the TCP step reporting
separately, and test that a denied destination opens zero connections. Recorded
as the next NET-04 unit rather than started.

### Usability

The analysis source reference is now rendered as a code span with the path
verbatim instead of `Debug`, so Windows paths read correctly, and any backtick
in a file name is replaced so an adversarial name cannot close the span and
inject Markdown.

### Verification

| Command | Result |
|---|---|
| `cargo fmt --all --check` | exit 0 |
| `cargo test --locked --workspace` | exit 0, 2,332 passed, 0 failed, 3 ignored |
| `cargo test --locked --workspace --all-targets` | exit 0, 2,309 passed, 0 failed, 3 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | exit 0 |
| `cargo build --locked --workspace --release` | exit 0 |

Linux x86_64, Rust and Cargo 1.97.1, an isolated `RCOMMANDER_CONFIG_DIR` per
run. The three ignored tests are the existing opt-in live SFTP, live GitHub and
snapshot jobs. Live model acceptance is separate evidence and is described
above; every other provider in the tests is simulated.

Not verified here: Windows and macOS native runs of the new tool, privacy and
identity paths; the hosted gate for this branch; a live remote provider (none is
configured on this machine, and none should be used for private evidence).

### Recommended next steps

1. Independent review of this branch, then the hosted gate (it triggers on a
   pull request to `main`; this branch targets PR #48).
2. Wire the proxy wizard's test action and thread `WebOperation::Probe`, as
   described above.
3. Extend the inventory with version probes — an authorized execution that
   records `Verified` — keeping discovery and permission separate.
4. Offer the inventory's local view (with locations) in the application's own
   diagnostics surface, where disclosure is to the owner rather than to a model.

### Hosted gate for this branch

The workflow triggers on a pull request to `main` only, and this branch targets
draft PR #48, so the gate was dispatched explicitly
(`gh workflow run quality-gates.yml --ref followup/system-info-and-privacy`)
against the exact head `98f2cbf`. Run `46754331032`:

| Job | Result |
|---|---|
| Linux workspace | pass — formatting, authentication guard, model and tool contracts, workspace tests, Clippy, release build |
| Windows authentication guard | pass — Windows account lock/cleanup, guarded original text ranges, isolated proxy contracts and provider transport, MCP HTTP and guarded artifact placement |
| Headless UI snapshots (opt-in) | skipped |
| Real SFTP (opt-in) | skipped |

The Windows job runs `cargo test -p rc-core --lib original_text::tests` natively,
so the content-identity additions compile and the text reader's Windows tests
pass there. The new `content_identity` tests use `tempfile` and the ordinary
file API, so they are platform-neutral; no Windows-native run of the chat
surface exists yet.

The live model acceptance was repeated at this exact head after every change and
still answered all three questions from the tool, with six approved audit
decisions (`target/live-evidence/live-sysinfo-final.log`).

## 2026-12-02 — Compact chat and response copying (#62)

Local implementation on `main` from upstream `4aafa52`. The previous
`feature/chat-clipboard` checkout was clean and its work is already in main.
The #62 owner discussion and roadmap entry govern this slice.

- Embedded and floating chat share the compact analysis controls. Local-only
  status, byte coverage, Continue and Stop stay visible. The optional,
  bounded details area contains the pinned source, encoding controls and
  Return to chat. Accepted Send and Continue collapse the details. A rejected
  submission preserves the draft and the opened details.
- The footer shows direct or routed selection, the responding model when
  supplied, wait status and available token counts. The application footer
  still exposes usage for active chat work while the chat itself is hidden.
- The button beside Paste uses the existing egui clipboard path. Model output
  is grouped by answer identity across original-analysis continuations. An
  empty new answer disables the action. Incomplete answers use their own
  visible label. Copy emits the received Markdown and excludes user turns,
  internal reasoning and system notes. The original source-coverage and stop
  notes remain visible as system lines. Per-message and fenced-code copy remain
  available. English, Czech and Arabic strings and English/Czech Help are
  updated.
- View changes live in `ui/chat_window.rs`, `ui/chat_window/analysis.rs` and
  the application status bar. Answer identity and reporting live in
  `model/chat.rs` and `model/chat/progressive.rs`. Localized strings are
  synchronized between the embedded and portable locale packs.

Evidence on Linux x86_64, Rust/Cargo 1.97.1, with isolated application profiles:

| Check | Result |
| --- | --- |
| Test-first baseline, `cargo test --locked -p rcommander --lib ui::chat_window` | 2 passed, 4 expected failures on the old UI. Missing footer copy/details and expanded encoding panel. |
| Same focused command on implementation | 6 passed, 0 failed, 0 ignored. |
| `cargo test --locked -p rcommander --lib model::chat` | 71 passed, 0 failed, 0 ignored. |
| `cargo fmt --all --check` and `git diff --check` | Pass. |
| `cargo test --locked --workspace` | 2,346 passed, 0 failed, 3 ignored, exit 0. |
| `cargo test --locked --workspace --all-targets` | 2,323 passed, 0 failed, 3 ignored, exit 0. |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0. |
| `cargo build --locked --workspace --release` | Exit 0. |
| `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --tests --target-dir target/windows-chat62` | Exit 0. Existing unused Windows proxy helper warning in `rc-network`. |

The focused harness uses synthetic providers, temporary source files and
clipboard output events. It checks both surfaces, a 360 × 400 viewport, keyboard
activation, Arabic control order, exact Unicode Markdown, failure/recovery and
scope across continuation. The logs are in `target/chat62-evidence/`.
The three workspace skips are opt-in SFTP, live GitHub and UI snapshots.
Windows evidence is compile-only. Native Windows chat, desktop clipboard
handoff on this revision, hosted CI and independent review remain pending.

Subsequent work remains #53, followed by optional #52. Start #53 by pinning
provider-neutral semantics and precedence in contract tests. Distinguish
advertised capacity from effective runtime context and keep exact native
reasoning parameters in their adapters. Use the owner's #53 follow-up as
acceptance criteria and preserve #61 behavior until replacement settings have
equivalent direct/routed and private-analysis coverage.

## 2026-12-02 — Generation capability groundwork (#53, in progress)

First provider-neutral contract and adapter increment after #62 (`f50f1a6`).
The owner decision is in the
[#53 discussion](https://github.com/afrowaveltd/RCommander/issues/53#issuecomment-7345744501).
The current application provider registry contains only Ollama. A compatible
HTTP adapter and Strata support have not been implemented here.

- `rc-core/src/generation.rs` resolves field-level per-request, per-model-task,
  per-model and task defaults under hard caps. It distinguishes architecture
  maximum, effective capacity and evidence source, workload context and explicit
  runtime allocation. It models provider default, automatic direct/low mode,
  true off/on controls, exact named levels and native token budgets. A budget
  must leave room for the final-answer reserve. The typed preferences support
  TOML round trips and default when fields are absent. They are building blocks
  for settings persistence and have not yet been attached to the application.
- `rc-llm/src/ollama_generation.rs` reads documented `/api/show` thinking
  metadata and combines it with measured context from `/api/ps`. The chat
  request type carries resolved settings, and both Ollama transports encode the
  supported boolean or named `think` value and the explicitly requested
  `options.num_ctx`. Separate reasoning budgets are rejected by this adapter.
  Invalid or missing metadata is handled conservatively. The existing model
  detail locality checks and #61 request path remain in use by the application.
- `rc-runtime/src/dispatch.rs` accepts a resolved generation snapshot in
  either streaming or plain dispatch. Its working window and generation
  limit constrain admission and reservation. A tighter limit that would
  consume a reasoning budget or final-answer reserve fails before provider
  I/O or quota reservation. The adapter receives the same reasoning and
  generation ceiling used by the direct request builder. The app still
  constructs its existing request without attaching a snapshot.
- Wire contracts were checked against
  [Ollama thinking](https://docs.ollama.com/capabilities/thinking),
  [runtime options](https://docs.ollama.com/api/chat),
  [context length](https://docs.ollama.com/context-length) and
  [the server's request-option handling](https://github.com/ollama/ollama/blob/main/server/routes.go).
  OpenAI and Anthropic documentation confirm distinct controls. Their adapters
  are outside this increment.

Test-first logs live in `target/generation53-evidence/`. The initial core,
adapter and dispatch regressions failed to compile because the contracts did
not exist. A later boundary test reproduced a 16,384-token preferred window
being selected without capacity evidence, including in the first workspace
run. The test passes after restricting the preference to known or
conservatively bounded context.

Verification on Linux x86_64 with Rust/Cargo 1.97.1 and isolated profiles:

| Check | Result |
| --- | --- |
| `cargo test --locked -p rc-core --test generation` | 9 passed, 0 failed, 0 ignored. |
| `cargo +1.88.0 test --locked -p rc-core --test generation` | 9 passed, 0 failed, 0 ignored. |
| `cargo test --locked -p rc-llm -p rc-runtime` | 109 passed, 0 failed, 0 ignored. Includes loopback Ollama wire fixtures and mock dispatch. |
| `cargo test --locked --workspace` | 2,360 passed, 0 failed, 3 ignored, exit 0. |
| `cargo test --locked --workspace --all-targets` | 2,337 passed, 0 failed, 3 ignored, exit 0. |
| `cargo fmt --all --check` and `git diff --check` | Exit 0. |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0. |
| `cargo build --locked --workspace --release` | Exit 0. |
| `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --tests --target-dir target/windows-chat62` | Exit 0. The existing Windows proxy-helper warning remains. |

Workspace skips are the existing opt-in SFTP, live GitHub and UI snapshots.
Windows evidence is compile-only. New live-provider runs, hosted CI and
independent review remain pending.

Next work in #53:

1. Attach the resolved snapshot to both workers in `model/chat.rs`. Use the
   admitted binding to discover capability evidence. Project ordinary chat
   history under the resolved working window and pass the same budget to
   progressive range preparation and retries. Keep #61 behavior when older
   provider versions do not expose enough metadata for equivalent behavior.
2. Persist settings by exact provider/model binding and task, then expose the
   per-turn override and resolved provenance in the shared chat UI. Discover
   capability evidence with the existing permitted transport. Keep unknown
   context conservative, apply settings to subsequent turns, and preserve a
   chosen setting across range retries. Keep #61 behavior until equivalent
   private-analysis regressions and authorized acceptance pass.
3. Exercise older config, no private egress, Windows/Linux UI, EN/CS/AR and
   actual local synthetic-file runs. #53 and #52 remain open.

## 2026-12-02 — Generation settings in chat (#53)

Built on clean `main` at `5e0419f`. Both chat workers resolve an immutable
generation snapshot using the shared contracts. Active policy and catalogue
bounds still limit admission. Routed selection sees the configured output
budget, and each dispatched call reserves its actual prompt estimate plus the
output ceiling. Direct chat uses the same projection and wire settings. A
binding mismatch or unsupported choice keeps the question available for
correction. Private turns still verify locality before model capability
discovery and generation.

- `rc-core::generation` and `config::Agent` persist preferences by provider,
  normalized endpoint, connection ID, exact model name and optional task.
  Older profiles load without generation settings. The chat stages a
  next-request override for a chosen binding and task.
- `model/chat/generation.rs` applies working context, output ceilings and
  reasoning to ordinary chat and progressive range preparation. A routine
  original uses direct or lowest verified effort, with up to 16,384 working
  tokens where capacity permits. Only the Ollama adapter opts into the
  existing legacy direct-answer hint for unknown metadata. Retry preserves
  the chosen control and stays inside the same hard ceiling.
- `ui/chat_window/generation.rs` is shared by embedded and floating chat. It
  opens alongside the composer, offers an explicit asynchronous capability
  check, and exposes only verified native controls. The diagnostics label
  effective versus requested runtime context, working context, output ceiling,
  reasoning source and routed reservation. Existing #62 controls remain in
  place. EN, CS and AR locale packs and the chat Help were updated.

Evidence is in `target/generation53-chat-evidence/`. The initial application
test compile exposed missing application contracts and a fixture scope error.
The UI test failed on the old surface because it lacked the settings control.
The first settings dialog run also identified two unnamed accessibility
controls. Both now have accessible names and the test checks the actual
control selection and the provider request.

Linux x86_64 verification used Rust/Cargo 1.97.1 and isolated profiles.

| Command | Result |
|---|---|
| `cargo test --locked -p rc-core --test generation` | 10 passed, 0 failed or ignored. |
| `cargo test --locked -p rcommander --lib model::chat` | 74 passed, 0 failed or ignored. |
| `cargo test --locked -p rcommander --lib ui::chat_window` | 7 passed, 0 failed or ignored. |
| `cargo test --locked --workspace` | 2,365 passed, 0 failed, 3 opt-in checks ignored. |
| `cargo test --locked --workspace --all-targets` | 2,342 passed, 0 failed, same 3 opt-in checks ignored. |
| `cargo fmt --all --check` and `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0. |
| `cargo build --locked --workspace --release` | Exit 0. |
| `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --tests --target-dir target/windows-chat62` | Exit 0 with the existing Windows-only unused proxy helper warning. |

The app tests use synthetic providers and the existing adapter wire tests use
loopback fixtures. Native Windows, new live-model acceptance and independent
review are pending.

Next is #52. Use the shared HTTP
client and generation contracts for Strata. The provider registry still has
no Chat Completions adapter. The Strata server's branded health response,
model list and properties provide separate evidence for service identity,
exact loaded model and local engine. A reply that echoes a client-supplied
model alias cannot establish that identity.

## 2026-12-02 — Optional Strata provider (#52)

Built on `77748bc` after the #53 chat settings and tests. The configured
provider registry and quick setup offer an optional Strata connection. Ordinary
file management and existing providers remain independent of it. RCommander
ships no engine or weights and performs no install, download, start, unload
or restart request.

- `rc-llm/src/strata.rs` checks the branded health response and exact loaded
  model before generation. A canonical name comes from health and is checked
  against the Strata catalogue when available. API reply aliases, an unrelated
  service on the default port and missing local-engine evidence cannot qualify
  for private inference. Local evidence uses loopback plus matching loaded
  catalogue and engine properties. An endpoint with branded health but missing
  catalogue discovery can be configured manually, with locality unconfirmed.
- `rc-llm/src/openai_chat.rs` supplies reusable Chat Completions framing,
  usage and SSE decoding. The adapter closes its controlled stream on Stop
  and requires terminal evidence before returning a successful result.
  Model output omits reasoning text. Provider-reported prompt/decode duration
  and reasoning-token count are shown separately when present. Structured
  tool IDs are carried into paired assistant and tool-result messages through
  the existing tool broker. Server-managed tools are never requested.
- The common generation contract advertises fixed runtime context and exact
  Qwen-dialect controls for verified Strata protocol versions. Unverified
  dialects have unknown reasoning controls. Routed dispatch reserves the cap
  it passes to the adapter and books provider token counts when supplied.
- Settings offer an editable endpoint and port, explicit discovery, and
  loopback Bearer authentication using an endpoint-and-connection-bound
  credential-wallet entry. The unauthenticated health check precedes
  any transmission of the key. LAN use remains subject to the existing
  remote-model permission and cannot qualify for private data. Authenticated
  non-loopback connections are outside this increment. EN, CS and AR strings
  and the English/Czech Help are updated.

Primary evidence: Strata upstream main `03bb4f48`, the
[v0.2.23 server implementation](https://github.com/Niko1221/Strata/blob/v0.2.23/terminal/serve/server.py)
and its [engine/API reference](https://github.com/Niko1221/Strata/blob/v0.2.23/docs/DETAILS.md).
The installed CLI reports Strata 0.2.23, build 0.1.70. A bounded read-only
probe at its default loopback port 8080 found no listener. No live Strata
generation was run.

Test-first evidence in `target/strata52-evidence/`: the missing adapter
failed to compile, the missing provider preset failed the dispatch test, and
the first cancellation test delivered a second buffered chunk after Stop.
The fix checks cancellation before processing each SSE line. Focused fixtures
cover wrong service/model, context and reasoning, authentication, separate
native metrics, incomplete replies, structured call IDs, and exact quota
reservation and charge over the real HTTP client. Final verification is running.

## 2026-12-02 — Independent review of Strata (#52): three defects, fixed

Independent review of `615a44a` on Linux x86_64 with Rust/Cargo 1.97.1. The
reviewer did not write the original implementation. The hosted gates for that
commit also finished green while this review ran, so the claim below is the
reviewer's own evidence, and the hosted runs are separate corroboration.

Hosted CI for `615a44a` (`Quality gates` run 46965499384 and `Linux UI
regressions` run 46965499099) completed with conclusion `success`. Every job
succeeded: `Linux workspace`, `Windows authentication guard` and the standalone
`Linux UI regressions` job. The two opt-in jobs (`Real SFTP`, `Headless UI
snapshots`) were skipped by their condition, as designed. This is the first
native Windows execution evidence for the Strata increment; the local evidence
in `target/strata52-evidence/` was compile-only.

### The owner's server was available

A read-only probe found a Strata listener on loopback port 8080 and the CLI at
`/home/sa-admin/.local/bin/strata` reporting `0.2.23 (build 0.1.70)`. The
*running* engine answered `/props` with `build_info: "Strata 0.1.69"`, one
loaded model and a template that validates `reasoning_effort` itself. That
discrepancy is what exposed the first defect.

### Confirmed defects, each reproduced before the fix

The tests were written first and failed for the real reason:
`target/strata52-review-evidence/` holds the red run, the live run and the
final gates.

1. **Reasoning controls were withheld from a working server.**
   `reasoning_support` gated the dialect on `build_info >= 0.1.70`, from the
   build number the *terminal* reports. The owner's running engine reports
   `0.1.69`, so every reasoning control resolved to `Support::Unknown` and an
   explicit preference was refused before provider I/O. The dialect is now read
   from the served `chat_template`, which is the authority that renders
   `reasoning_effort` and rejects a value it does not know, and `off` is offered
   only when the template declares `enable_thinking`. The unnamed-family guard
   is unchanged, so a dialect with another effort vocabulary still resolves to
   `Unknown`. Live proof: the same engine now reports
   `efforts: ["low", "medium", "high"]`, and a plain prompt spends 8 completion
   tokens with thinking off against 49 at `medium`, with identical visible text.
2. **Reasoning-only traffic could trip the inactivity checks.**
   The Ollama adapter reports `StreamEvent::Activity` for every parsed line,
   including keep-alives, which is what the two inactivity watches consume. The
   Chat Completions adapter reported activity only when visible `content`
   arrived, so a reasoning-only run — or the `: keep-alive` comments this server
   sends while it works — looked dead. `rc-runtime::model_verification` cancels
   the request on that silence and the chat worker re-asks "still waiting?".
   Activity is now reported for every parsed record and every event-stream
   comment, and `reasoning_content` still never becomes visible text. Live
   proof: a stream of 48 activity events over 2.4 s delivered exactly the
   visible answer.
3. **A Strata failure told the owner to start Ollama.**
   `verification_error_key` and `setup_error_key` are shared by every provider
   and several of their messages named Ollama, including the literal
   `ollama serve` command, and `ai.quick.provider` rendered "Ollama at
   {address}" for whatever connection the wizard had selected. The messages now
   carry a `{provider}` placeholder filled from the connection's provider kind
   (or the provider that was actually dialed, for a model test), `ai.provider.
   unknown` no longer claims only Ollama is built in, and EN/CS/AR are updated
   together. `crates/rc-llm/tests/strata_live.rs` and
   `crates/rcommander/tests/provider_messages.rs` guard the two new contracts.

### Live integration, bounded and synthetic

`crates/rc-llm/tests/strata_live.rs` adds seven opt-in live checks that use only
the adapter's public surface against a server the owner already runs. They send
synthetic prompts, cap every generation at 96 output tokens, talk to whichever
model the server already reports as loaded, and never install, download, start,
stop, unload or replace an engine or a model. All seven passed:

| Live check | Observed |
|---|---|
| Identity, locality and capabilities | `qwen3.8-flash-next-iq3_s`, context 262,144, output limit 262,136, local weights verified; an unloaded name was refused. |
| Ordinary conversation | `prompt_tokens=22`, `completion_tokens=8`, `finish_reason=stop`, answer `SYNTHETIC-OK`. |
| Streaming | 48 activity events over 2.4 s, assembled text equal to the delivered text, no hidden reasoning or protocol markup. |
| Cancellation | Stop after 11 characters returned an error and delivered nothing further. |
| Reasoning preferences | Off: 8 completion tokens. `medium`: 49. The visible answer was identical. |
| Structured tool call | `call_7eebf7ac490e403ebece4d6f` with fragmented arguments reassembled to `{"id":"fixture-1"}`. |
| Local original-file analysis | Answered `4160` from a synthetic local file body, after the local-weights check. |

Server-side effort vocabulary was also probed directly: `none`, `low`, `medium`,
`high`, `xhigh` and `reasoning_budget_tokens` are accepted, and an unknown value
is a `400`. `timings` really carries `prompt_ms` and `predicted_ms`, and the
usage chunk really carries `completion_tokens_details.reasoning_tokens`, so the
adapter's field choices are correct.

One fixture had to change with the reasoning fix: the routed-Strata dispatch
test's fake `/props` had no `chat_template`, so the explicit "off" preference
was correctly refused before any request. The fixture now serves the template
the real server serves. The refusal itself is intended #53 behaviour.

### Verification of this increment

| Check | Result |
| --- | --- |
| `cargo test --locked -p rc-llm` | 34 passed, 0 failed. |
| `cargo test --locked -p rc-runtime` | 70 + 3 + 5 + 7 passed, 0 failed. |
| `cargo test --locked -p rcommander --lib model::` | 492 passed, 0 failed. |
| `cargo test --locked -p rcommander --lib ui::` | 80 passed, 0 failed. |
| `cargo test --locked --workspace` | 2,383 passed, 0 failed, 10 ignored. |
| `cargo test --locked --workspace --all-targets` | 2,360 passed, 0 failed, same 10 ignored. |
| `cargo test --locked -p rc-llm --test strata_live -- --ignored` | 7 passed against the live server. |
| `cargo fmt --all --check`, `git diff --check` | Exit 0. |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0. |

The ten skips are the three existing opt-in checks plus the seven new opt-in
live Strata checks. Still open: the Ollama regression path was not re-run
against a live Ollama model on this revision, and authenticated non-loopback
Strata connections remain outside this increment.

## 2026-12-02 — Review of #53 and #62: no regression found

A focused read of the provider-neutral generation work and the chat ergonomics
change found no defect, so this section records what was checked rather than a
fix. Nothing was refactored.

- **Direct and routed equivalence.** `generation_preferences_reach_both_workers
  _and_reserve_the_real_output` runs the same assertions for `routed` in
  `[false, true]`: the next-request override beats the saved model preference,
  `max_output_tokens` reaches the provider, old history is projected away while
  the current question survives, the recorded source is `ReasoningSource::Request`
  and the working window is the saved one. Only the routed arm reserves
  `estimate_prompt_tokens + 64` and books `62`, which is the intended difference.
- **Chosen settings across retries.** `GenerationPlan::constrain_pass` clamps both
  `output_tokens` and `retry_output_tokens` to the resolved ceiling and leaves the
  reasoning control on the plan, so every pass and retry of a progressive analysis
  reuses the same choice instead of re-deriving one. Both worker call sites apply
  it (`chat.rs:1291`, `chat.rs:1931`).
- **Capabilities, and the 16,384 preference.** `PREFERRED_WORKING_CONTEXT` is
  16,384 in `rc-core::generation`; it is only a preference, and
  `resolve_generation` takes the minimum against reported context, the
  workload ceiling and the architecture maximum, so an unknown or smaller window
  cannot be inflated by it. `default_working_context` is filtered on `context
  .is_some()` for exactly that reason.
- **Private data.** Capability discovery is skipped entirely unless
  `!private || has_local_weights(…)`, and a private turn is refused before any
  I/O when the resolved connection cannot prove local weights
  (`chat.rs:1845`). Workload admission still requires loopback or the explicit
  remote permission, and `allow_remote` is already false for a private turn.
- **Older configuration.** `Agent` is `#[serde(default)]` and
  `generation_profiles` is skipped when empty, so a profile written before #53
  loads with no profiles and no behaviour change.
- **#62 behaviour.** The details toggle lives on the UI state
  (`analysis_details_open`), while progress comes from
  `chat_original_progress()`, so collapsing hides the panel without losing the
  turn; `analysis_details_and_progressive_copy_survive_failure_and_continuation`
  checks hiding, showing, a failed send that keeps the draft, and resumption.
  Copy collects `response_fragments()`, which walks every model line carrying the
  current response id, so a progressive answer copies completely and is labelled
  `copy_incomplete` while the turn is unfinished.
- **Localization.** EN, CS and AR agree on keys and placeholders; the three-pack
  parity test in `rc-i18n` and `i18n_keys` both pass.

The UI runs for EN/CS/AR and both surfaces were re-exercised by the existing
`ui::` tests (80 passed). Native Windows UI and a live Ollama model run remain
unexecuted on this revision.

## 2026-12-02 — Multi-file original analysis, first slice (#57)

First headless increment of #57, built on #56's guarded reader and checkpoints.
It adds the shared contract the UI and the request builder will both consume; it
does not yet touch the chat surface, so nothing the owner sees has changed.

`rc-runtime::analysis_sources` keeps three things apart, because conflating them
is how a silent target change becomes possible:

- **The live panel selection** never enters the module. `reconcile` is a pure
  path comparison that touches no file, so moving the cursor, marking nothing,
  pointing at a directory or sitting on a hidden panel cannot read a file, grant
  access or interrupt a running turn. An empty selection is always `Unchanged`.
- **The conversation source set** (`AnalysisSourceSet`) is ordered and
  de-duplicated by the *resolved* path, so two marks that reach one file through
  different names are one source. Each source holds its own pinned `TextTarget`,
  its own `AnalysisCheckpoint`, its own encoding and its own byte coverage;
  `commit` advances that one source's checkpoint and rejects a repeated range.
- **A per-request snapshot** (`snapshot`) freezes the ids a turn may read, so a
  later `replace` cannot rebind a running turn.

Decisions the tests pin down:

- `reconcile` answers `NeedsConsent { added, kept, dropped }` or `Unchanged`, and
  is a query: asking it grants and drops nothing.
- `replace` releases every handle and invalidates every checkpoint, so a dropped
  source's bytes and derived reports cannot reach a later request. `add` merges
  without duplicating and is the deliberate way to bring a path back.
- A dismissed path is remembered as dismissed, so the module never re-adds it on
  its own, while explicitly selecting it again is a new selection that asks again.
- Aggregate limits are reported per source as
  `SourceState::Unavailable(SourceProblem::LimitReached)` with the handle released,
  instead of the set being truncated quietly. `problems()` lists every source that
  cannot contribute and why.
- `coverage().complete` is true only when *every* source has committed every byte,
  so a pending, denied, changed, missing, unsupported, limit-reached or partially
  read source always makes an answer partial.
- `mark_unavailable` and `mark_partial` give the caller the revalidation and Stop
  paths without inventing a second checkpoint engine: both reuse
  `AnalysisCheckpoint`.

Supporting change: `rc_core::original_text::TextTarget::canonical_path()` is now
public, so de-duplication can use the identity the reader already validated
rather than re-resolving a path the caller supplies.

Verification on Linux x86_64 with Rust/Cargo 1.97.1:
`cargo test --locked --workspace` 2,394 passed, 0 failed, 10 opt-in skips;
`cargo test --locked -p rc-runtime --lib analysis_sources` 11 passed;
`cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets --
-D warnings` and `git diff --check` exit 0.

Evidence is in `target/issue57-evidence/`. Eleven new unit tests cover separate
per-source coverage, identity by resolved path, monotonic commit, replace and
remove revocation, dismissal, limits, changed sources, partial coverage,
immutable snapshots and the no-ask empty selection.

Next for #57: wire `AnalysisSourceSet` into the chat worker (per-turn snapshot,
`Reconcile` question with localized Add/Replace/Keep/Cancel that preserves the
draft, Continue that resumes its own snapshot), then multi-source context
assembly with per-source spans and cross-file synthesis, then the EN/CS/AR
surface and the left/right plus detached layouts. #58 and #59 follow.

## 2026-12-02 — Shift handover

Two verified units are committed on `main` on top of the interrupted `615a44a`.
Nothing is left uncommitted, no test was removed or weakened, no warning was
suppressed and no acceptance requirement was lowered.

| Commit | Unit |
|---|---|
| `6e02858` | Strata (#52): reasoning discovery from the served template, stream liveness for reasoning-only traffic, provider-specific repair messages. |
| `51c356a` | Multi-file analysis (#57), first headless slice: the conversation source set. |

Full gates on `51c356a`, Linux x86_64 with Rust/Cargo 1.97.1 and isolated
profiles: `cargo fmt --all --check` exit 0; `cargo test --locked --workspace`
2,394 passed, 0 failed, 10 opt-in skips; `cargo test --locked --workspace
--all-targets` 2,371 passed, 0 failed, same 10 skips; `cargo clippy --locked
--workspace --all-targets -- -D warnings` exit 0; `cargo build --locked
--workspace --release` exit 0; `cargo check --locked --target
x86_64-pc-windows-gnu -p rcommander --tests` exit 0; `git diff --check` exit 0.
The ten skips are the three long-standing opt-in checks (real SFTP, live GitHub,
UI snapshots) plus the seven new opt-in live Strata checks.

Open, in the order the next shift should take them:

1. **#57 chat wiring.** `AnalysisSourceSet` is headless and untested against the
   chat surface. Next: take the per-request snapshot at the explicit Analyze
   action, ask the `Reconcile` question once before dispatch with localized
   Add/Replace/Keep/Cancel that preserves the draft, keep the running turn bound
   to its own snapshot, make Continue resume that snapshot rather than the live
   selection, and list per-source status with explicit remove/clear. Then
   multi-source context assembly with per-source identifiers and relative spans,
   cross-file synthesis, EN/CS/AR labels, and both panel layouts plus detached
   chat.
2. **#57 acceptance** still owes live local-model runs on Windows and Linux with
   synthetic fixtures, denied/changed/missing sources, cancellation, context
   limits, and a zero-egress check for the private path.
3. **Unexecuted on this revision:** a live Ollama generation run (the Ollama
   adapter is unchanged but was not re-exercised against a real model here), the
   native Windows UI, and the opt-in UI snapshot job.
4. **#58** document creation from the source set, then **#59** text encoding
   coverage, then **#30** safe editing with backups, per the roadmap.

Known limitations recorded honestly: authenticated non-loopback Strata
connections remain outside the #52 increment; the Strata reasoning dialect is
recognised for the unnamed/Qwen template family only, and another family still
reports unknown reasoning controls; `coverage().complete` in the new source set is
deliberately conservative and reports false when the set is empty.

## 2026-12-02 — Multi-file original analysis in the chat surface (#57)

The headless source set from `51c356a` is now the chat workflow, in both the
embedded and the detached surface. Ordinary file management is untouched:
analysis is still opened by an explicit action, and an ordinary chat that owns no
sources never asks anything.

**Three things stay separate.** The live panel selection never enters the model
directly: `reconcile` compares paths and touches no file, so moving the cursor,
marking nothing, pointing at a directory or hiding a panel can neither read a
file nor interrupt a turn. The conversation source set owns ordered,
de-duplicated, explicitly approved sources. A per-request snapshot freezes the
handles one turn may read.

**The explicit action is where authority starts.** `analyze_original` gathers
every file marked in the visible local panels (left before right, marks before
cursor, directories and links excluded, the chat's own panel skipped, hidden or
non-local panels contributing nothing) and pins each one through the existing
guarded reader and policy broker. Each source keeps its own encoding, byte
coverage, content fingerprint and checkpoint.

**A changed selection asks once, before dispatch.** On a new question the live
selection is compared with the approved set. `NeedsConsent { added, kept,
dropped }` holds the question back, leaves the draft byte-for-byte as typed, and
offers Add / Replace / Keep existing / Cancel. Add merges without duplicating;
Replace releases every old handle, invalidates every old checkpoint and re-pins
the new selection; Keep records the selection as seen without adding; Cancel
sends nothing and changes nothing. A dismissed path is never re-added on its own
but asks again when selected. Continue never asks: it resumes the snapshot it
started with, even if the selection changed meanwhile.

**Each source is read on its own terms.** The progressive pipeline interleaves
the set instead of draining one file before opening the next, so a cross-file
question sees all of them. Every range request names its source ("Source 2 of 3:
beta.log") and states its offsets as within that source, never within the set. A
source that changed is dropped with its checkpoint — its carried summary
describes bytes it no longer holds — while the other sources keep their progress;
if nothing readable is left, the turn fails as a whole. A file that vanished
before dispatch is reported before any inference starts, and the selection is
kept so the owner can put it back and send again.

**Coverage is never overstated.** `coverage().complete` is true only when every
source has committed every byte, and the panel says "Partial analysis: N of M
sources fully read" otherwise. Per-source rows show the name, encoding, status
(complete, reading, partly read, waiting, or why it cannot contribute) and
original-byte progress — never decoded UTF-8 length. Removing a source releases
its handle, drops its checkpoint and drops the reports derived from it, so
neither its bytes nor its derived evidence can reach a later request; the
transcript stays visible locally, and the conversation stays private.

**Localization and layout.** 34 new keys in EN, CS and AR, including the four
consent answers, every source status and the coverage sentences. The analysis
details panel remains collapsible per #62.

One existing contract changed deliberately: a cursor move now makes the next
question ask instead of silently analyzing the old target. The test that
described the old behaviour was rewritten to assert both halves — nothing is sent
before the answer, and "Keep" analyzes only the originally approved source.

Verification on Linux x86_64 with Rust/Cargo 1.97.1 and isolated profiles:
`cargo test --locked --workspace` 2,406 passed, 0 failed, 10 opt-in skips;
`cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D
warnings` and `git diff --check` exit 0. Ten new model tests cover multiple marks
with distinct evidence and identity, a cursor change during generation, Add,
Replace with no reuse of the removed source, Cancel preserving the draft,
Continue resuming its own snapshot, repeated and duplicated selection, and a
source that disappears before dispatch. Two new UI tests drive the workflow in
EN/CS/AR and on both surfaces. Evidence is in `target/issue57-evidence/`.

Still open for #57: an authenticated live model run on Windows and Linux with
synthetic fixtures, zero-egress measurement for the private path, and the
opt-in snapshot job.

## 2026-12-02 — Source-grounded document creation, first slice (#58)

The first slice of #58: selected sources become one new Markdown/text document that is
reviewed and then created without replacing anything. The owner's collision rules are
implemented as specified, and the two effects stay apart — creating a new file is not
editing an existing one.

**Shared, not an AI-only mechanism.** `rc-core::artifacts` owns the collision decision
and the guarded create, because any new artifact needs both. It implements the owner's
numbering rule exactly: `_1` before the final extension, then `_2`, …, using the smallest
free positive integer and filling gaps; `Context.md` → `Context_1.md`, `README` →
`README_1`, `archive.tar.gz` → `archive.tar_1.gz`, and a leading-dot name is extensionless
so `.gitignore` → `.gitignore_1`. A directory or a dangling symlink occupies a name,
because `Path::exists` follows links and would have let a create overwrite one. Creation
is an atomic no-replace open (`O_CREAT|O_EXCL`, `CREATE_NEW`), so a file that appears
after the name was chosen is a reported collision rather than a silent overwrite, and
`AutoRename` retries a bounded number of times. The existing `ops::unique_name` helper is
untouched: it numbers as `name (2).ext` for file transfers, which is the convention users
already know there, and the module documents why the two differ.

**Collision preference.** `agent.artifact_collision` is `Ask` by default and is only
written to settings when the owner changes it; an unknown or absent value reads back as
`Ask`, so nothing destructive becomes a default by accident. `Skip` and `AutoRename` are
the unattended, non-destructive choices. `Overwrite` is refused by this slice with an
explicit message: replacing an existing document is a separate, authorized operation, and
the model-level test asserts the existing file's bytes are unchanged after the refusal.

**Bounded synthesis with application-owned provenance.**
`rc-runtime::document_draft` builds one request from the per-source reports the analysis
committed, states each source's real coverage in the request itself, and reports any
source that did not fit the window as omitted instead of dropping it silently. The
provenance section appended to the document is written by the application from what it
actually read — never by the model — so a document cannot overstate its own coverage. A
partial analysis makes the request say so and makes the section say so.

**Preflight before inference.** The destination's shape is checked before a model call:
a missing parent, a non-directory parent or an empty name stops the draft in
milliseconds. A test asserts zero recorded provider requests after a known destination
problem. The preflight is advisory and grants nothing; the create still re-resolves the
name and re-checks the filesystem at the moment of creation.

**The interface.** The destination defaults to the visible local files panel — the same
deterministic rule the source selection uses — and the file name starts as a suggestion
derived from the owner's own words and stays editable. The document action is a primary
row, not a detail, after a test proved a button inside the height-limited details scroller
could not be activated. The same run caught an unnamed text input through the
accessibility check; the name field is now labelled by its visible label.

Per-source reports are now kept on the analyzed source, so a later synthesis reads them
instead of the original bytes, and removing a source drops its reports with it.

Verification on Linux x86_64 with Rust/Cargo 1.97.1 and isolated profiles:
`cargo test --locked --workspace` 2,425 passed, 0 failed, 10 opt-in skips;
`cargo test --locked --workspace --all-targets` 2,402 passed, 0 failed, same 10 skips;
`cargo fmt --all --check`, `cargo clippy --locked --workspace --all-targets -- -D
warnings`, `cargo build --locked --workspace --release` and `git diff --check` exit 0.
Nine new tests cover the numbering rule (including compound, extensionless, dot-only,
directory and dangling-link cases), never-replace creation, destination escapes,
preflight, the saved preference, and both document flows; one new interface test drives
compose → review → create in EN/CS/AR on both surfaces. Evidence is in
`target/issue57-evidence/`.

Deliberately not in this slice, and next: the four-choice collision dialog wired to a real
occupancy prompt (the model layer already accepts all four answers), a folder picker for
an explicit alternate destination, the collision preference control in settings, the
batch manifest for multiple outputs, and explicit bounded directory documentation.

## 2026-12-02 — DOS/OEM text encoding coverage (#59, first slice)

#59 asks for one shared encoding capability that the viewer, the editor and AI
analysis all use. The infrastructure was already shared: `rc-core::text_encoding`
resolves a label, sniffs content, decodes bounded ranges and reports how many
original bytes it consumed, and `encoding_rs` already covers Unicode, the Windows
pages, ISO-8859, Macintosh, KOI8 and the CJK families.

What was missing were the **DOS/OEM code pages**, which are not WHATWG encodings
and therefore not in `encoding_rs`. `cp437`, `cp850` and `cp866` are now decoded
here, next to the existing `cp852`, from tables generated from the Unicode
mapping tables rather than typed by hand. The three new entries are reachable
through the ordinary label lookup (`cp437`/`ibm437`/`437` and so on), so every
caller that already resolves a label gets them without a new code path, and the
analysis encoding picker lists them beside `cp852`.

Two details are worth naming because they are where a plausible-but-wrong table
hides. The tables are spot-checked against their published bytes — a letter, a
box-drawing glyph, a currency sign, the Greek and Cyrillic ranges and the trailing
no-break space — so a table that decodes prose correctly but mangles symbols would
fail. And the two invisible entries (`U+00A0` and, in cp850, `U+00AD`) are written
as escapes in the source, so they cannot be silently lost to editor whitespace
trimming.

Decoded UTF-8 length is still never confused with original source coverage: the
bounded range decoder returns the raw bytes it consumed separately from the text
it produced, which is what the per-source byte accounting in #57 already relies
on.

Verification on Linux x86_64 with Rust/Cargo 1.97.1: `cargo test --locked
--workspace` 2,427 passed, 0 failed, 10 opt-in skips; `cargo clippy --locked
--workspace --all-targets -- -D warnings` and `cargo fmt --all --check` exit 0.
Two new tests pin the documented bytes and refuse an unknown page. Evidence is in
`target/issue57-evidence/`.

Remaining for #59: the remaining OEM pages (775, 855, 857, 858, 869 and the
Windows-adjacent DOS pages), any further regional pages a licensed library can
supply, and explicit lossy-decoding indication in the viewer and editor surfaces.
#30's safe editing with `.backup` versioning — including the preflight,
alternate-backup-destination and manifest rules the owner specified — is the next
workstream and was not started in this shift.

## 2026-12-02 — Shift handover (second shift)

Four verified units are committed on `main` on top of the interrupted `615a44a`.
Nothing is uncommitted, no test was removed or weakened, no warning suppressed and no
acceptance requirement lowered.

| Commit | Unit |
|---|---|
| `6e02858` | Strata (#52): reasoning discovery from the served template, stream liveness for reasoning-only traffic, provider-specific repair messages. |
| `51c356a` | Multi-file analysis (#57), headless source set. |
| `7f2dbe8` | Multi-file analysis (#57) in both chat surfaces, with explicit source consent. |
| `8768939` | Source-grounded document creation (#58), first slice. |
| `3b99171` | DOS/OEM code pages in the shared text decoder (#59), first slice. |

Final gates on `3b99171`, Linux x86_64 with Rust/Cargo 1.97.1 and isolated profiles:
`cargo fmt --all --check` exit 0; `cargo test --locked --workspace` 2,427 passed, 0
failed, 10 opt-in skips; `cargo test --locked --workspace --all-targets` 2,404 passed, 0
failed, same 10 skips; `cargo clippy --locked --workspace --all-targets -- -D warnings`
exit 0; `cargo build --locked --workspace --release` exit 0; `cargo check --locked
--target x86_64-pc-windows-gnu -p rcommander --tests` exit 0; `git diff --check` exit 0.
The ten skips are the three long-standing opt-in checks plus the seven opt-in live Strata
checks.

Open, in the order the next shift should take them:

1. **#57 live acceptance.** The whole workflow is covered by model and interface tests
   in EN/CS/AR on both surfaces, but no live local model has run it. Still owed: a live
   Ollama run on Windows and Linux with synthetic fixtures, a zero-egress measurement for
   the private path, and the opt-in snapshot job.
2. **#58 completion.** The four-choice collision answers already reach the model layer,
   but the interface currently offers Overwrite / Rename / Skip and refuses Overwrite with
   an explicit message; the "enter a name" path exists only through the name field. Next:
   a real collision dialog wired to all four answers, an explicit folder picker for an
   alternate destination, the collision preference control in the settings surface, the
   batch manifest for several outputs, and explicit bounded directory documentation.
3. **#59 completion.** The remaining OEM pages (775, 855, 857, 858, 869), any further
   regional pages a licensed library can supply, and explicit lossy-decoding indication in
   the viewer and editor surfaces.
4. **#30 safe editing.** Not started. The owner's clarifications are precise and should be
   followed in order: explicit edit intent is not a collision, `.backup` / `.backup_1`
   versioning beside the original, the cheap policy-aware preflight before inference,
   a user-selected alternate backup destination when the adjacent one is impossible, the
   profile `Backups` root with a reversible source mapping and manifest, and Restore.
   Reuse the staged copy/diff/manifest machinery, not a parallel edit engine.

Known limitations recorded honestly: authenticated non-loopback Strata connections remain
outside #52; a Strata model family other than the unnamed/Qwen template still reports
unknown reasoning controls; the multi-source analysis asks about a changed selection on
the next question, which is a deliberate change from silently reusing the old target;
and `analysis_sources::coverage().complete` is deliberately false for an empty set.

## 2026-12-03 — Integrate the diverged `main` histories

Merged local tip `dd87ce1` (seven commits) with GitHub tip `9952ad1`
(thirteen commits). Git merged both histories without file conflicts. The
combined tree takes `ImplementationPlan.md` byte-for-byte from `9952ad1` and
the application source, tests and translations from `dd87ce1`.

Verified the combined tree on Linux x86_64 with Rust/Cargo 1.97.1 and separate
temporary `RCOMMANDER_CONFIG_DIR` profiles for the test runs. Each command below
exited 0.

| Check | Result |
| --- | --- |
| `cargo test --locked --workspace` | 2,427 passed, 0 failed, 10 opt-in skips |
| `cargo test --locked --workspace --all-targets` | 2,404 passed, 0 failed, 10 opt-in skips |
| `cargo fmt --all --check` | Passed |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Passed |
| `cargo build --locked --workspace --release` | Passed |
| `cargo check --locked --target x86_64-pc-windows-gnu -p rcommander --tests` | Cross-target compilation passed |
| `git diff --cached --check 9952ad1` | Passed |

The initial sandboxed run could not start three `rc-agent` loopback listeners.
Both full suites passed with loopback available. Local logs are in
`target/main-merge-evidence/`. GitHub Actions records hosted checks against the
merge revision. The live provider and UI snapshot acceptance listed above
remain open.

## 2026-12-03 — Original-analysis source review and revocation (#30, #57)

The changed-selection review now names the exact paths and applies its answer
to the displayed selection. Navigation during review affects the following
question. A failed capture preserves the prior source set and draft. Keeping
the set preserves the selection acknowledgement across new questions. Removing
a source revokes its continuation handle and reports, and closes any dependent
document draft. The other sources keep their confirmed offsets.

Test first on Linux x86_64, Rust/Cargo 1.97.1, with isolated profiles. Three
application regressions reproduced sending an unreviewed path, repeated review
and reading a removed file. A fourth, in `rc-runtime`, reproduced an implicit
path missing from the review. After the fixes, the runtime source suite passed
13 tests and the application chat and shared chat-surface suites passed 86,
with no failures or ignores. Logs are in `target/evening-2026-12-03/`.

## 2026-12-03 — Changed originals during multi-file inference (#57)

A guarded source that changes or loses read access during inference is marked
unavailable. The worker discards that source's checkpoint and reports, and
continues the other readable sources. The panel reflects the same coverage
and an open document draft is closed when its source evidence is invalidated.
The earlier transcript remains private and visible. If every source fails,
the analysis reports the failure and closes the invalid continuation.

The test holds the second provider request, changes its source and releases
the response. It initially found the changed source still listed as pending.
After the fix it checks zero coverage for the changed source, further
requests for the unaffected source, and incomplete set coverage. The full
application chat suite passed 77 tests with no failures or ignores, using an
isolated Linux profile. Logs are `change-red.log` and `change-green.log` in
`target/evening-2026-12-03/`.

## 2026-12-03 — Local composition admission and cancellation (#58)

Private document composition verifies a loopback connection before asking
for model metadata. It still requires evidence of local model weights. Stop
cancels a running composition and preserves confirmed analysis coverage.
Two tests reproduced the remote metadata probe and the ineffective Stop.
The focused chat, document and shared surface run passed 95 tests, with no
failures or skips. See `document-admission-*.log`.

## 2026-12-03 — Bounded document synthesis and frozen provenance (#58)

The saved document carries the coverage used for the composition request. A
later Continue can improve the chat's coverage without changing the report
already under review. The headless request accounts for the first report,
framing and omission notice, and labels context omissions or shortened
reports. Composition uses the provider's cancellable chat call.

Two headless regressions first reproduced an over-budget first report and an
unlabelled omission. The application regression first reproduced a saved
document claiming coverage added after composition. After correction, six
headless synthesis tests and six application/model/UI tests passed without
failures or skips with isolated Linux profiles. See `document-*.log` and
`document-budget-*.log` in `target/evening-2026-12-03/`.

## 2026-12-03 — Authorized atomic placement for new documents (#58)

Document creation and research downloads reuse the same pinned directory and
staged commit implementation, now in `rc-core::staged_output`. Composition
preflights the directory and the Create policy. Review commits a complete
staged file with no-replace semantics and checks current policy for each
actual filename, including a numbered candidate after a collision. A
numbered candidate requiring separate approval is shown before any write.
On Linux the guard requires an owner-controlled directory without group or
other writes. On Windows it pins a local drive directory chain and excludes
reparse points. Overwrite of an existing document is still a separate open
edit operation.

Test first reproduced a linked parent redirecting output and a document
being created after the target was denied. Focused Linux tests passed after
the fixes: 11 artifact tests, 7 document/model/UI tests and 22 existing
research download tests, without failures or ignores. A controlled late
collision verifies that the competing file survives, a numbered name gets
its own policy check and no partial file remains. See `place-*.log`,
`document-policy-*.log` and `download-green.log` under
`target/evening-2026-12-03/`.

## 2026-12-03 — Evening review checkpoint

Code revision `7d86bad21ee9165ecc81949d4742bac46bb7eda9` on
`review/evening-2026-12-03`, based on `6388d60`. Linux x86_64, Rust/Cargo
1.97.1, separate temporary configuration directories for test runs.

| Command or fixture | Result |
| --- | --- |
| `cargo fmt --all --check` and `git diff 6388d60 HEAD --check` | Exit 0 |
| `cargo test --locked --workspace` | 2,439 passed, 0 failed, 10 ignored |
| `cargo test --locked --workspace --all-targets` | 2,416 passed, 0 failed, 10 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo build --locked --workspace --release` | Exit 0, `target/release/rcommander --version` prints `rcommander 0.1.0` |
| `cargo check --locked --target x86_64-pc-windows-gnu --workspace --all-targets` | Exit 0, existing `rc-network` and `rc-agent` warnings |
| `cargo test` commands from `.github/workflows/linux-ui-regressions.yml` | 421 passed, 0 failed, 7 ignored across the selected invocations |
| `ui_smoke --ignored --exact render_snapshots` with Vulkan in a temporary directory | 1 passed, five PNGs |
| `python3 .github/scripts/test-local-sftp.py` | Real loopback OpenSSH, 1 passed, clean disposable destination |

The standard suites skipped seven live Strata tests, the live GitHub test,
real SFTP, and snapshots. SFTP and snapshots ran separately above. The
loopback SSH fixture printed a non-fatal PAM MOTD permission message. During
test-first development an intermediate all-target run also reproduced the two
document-admission failures before their fixes. Both final test suites ran
clean. Source review and local test execution used one agent.

The development build's live Ollama text-only test covered two selected
originals in two passes, found all three synthetic identifiers and preserved
both files. Coverage was 25,803/25,803 and 31/31 original bytes. The process
trace recorded 54 IP connections, all to 127.0.0.1. The first repeat against
the release build reached the driver's 100-second per-pass deadline. It
recorded 27 loopback connections before stopping. The acceptance driver and
JSON-free result summaries are in `target/evening-2026-12-03/`. The provider
daemon is outside the scope of the connection trace. No paid inference ran.

Open acceptance includes explicitly authorized remote analysis, bounded
directory documentation, reviewed overwrite, versioned edit backups and the
Windows live-provider desktop session. See [DevelopmentHandoff.md](DevelopmentHandoff.md)
for the owner test procedure and dependencies. GitHub Actions records hosted
checks against the review revision.

## 2026-12-03 — Endpoint-bound inference transport

The existing egress broker issues an owner-reviewed inference session with one
POST endpoint, model, caller, deadline and counted grant. Generic grants and
other sessions cannot subsidize its budget. The broker rechecks live Network
and Publish policy, checks the wire model before resolution, and cancels
active transport on revocation. A reviewed exchange uses the existing
Ollama NDJSON or Strata SSE decoder without discovery or metadata calls.
Provider base URL validation now accepts the HTTPS transport the adapters
already implement. The controlled fixtures verify the Strata POST path, a
wrong model with zero connections, cancellation, revocation and exhaustion
despite another grant. The focused run passed the 56 egress checks and the
Strata fixture without failures or ignores.

## 2026-12-03 — Reviewed original analysis in chat

Regular Send preserves local inference as the default. The shared attached
and detached analysis controls offer a separately reviewed send to a selected
HTTPS binding. Review displays the actual endpoint, connection, model,
question and source paths. An immutable source snapshot and its existing
checkpoints back the same progressive worker. It sends system instructions
specific to this operation, the current question, source-relative excerpts
and their rolling reports. Existing history, panel context, custom system
text and external tools stay out of the request. Routed analysis keeps the
dispatcher and quota ledger and restricts the route to the reviewed model.
Scope changes prevent another send. Stop cancels the exchange and revocation
ends access while leaving confirmed coverage in the conversation.

Controlled wire tests ran both direct and routed multi-pass Ollama requests,
rejected a stale endpoint and a changed routed model before sending again,
and checked cancel, explicit revoke, no private history and unchanged
originals. The focused run recorded 94 app passes, 14 runtime source/egress
passes, 56 broker/egress passes and one Strata adapter pass. A final targeted
rerun of two application wire/scope tests passed. No live paid provider ran.
Logs are in `target/remote-original-evidence/`.

## 2026-12-04 — Independent review of the reviewed-disclosure slice

The handover revision `b4d83c2` was reviewed against the owner's remote-analysis
contract. Three workspace tests were red on that revision, all from one cause:
`e4449c9` made `https` a valid provider base URL, and three pre-existing tests
still asserted that `https` is refused. None of them was weakened; each now
pins the current contract:

- `rc_core::model_catalog::tests::a_registered_connection_is_required_once_the_registry_exists`
  asserts that an `https` connection now validates **and** that an `ftp`
  connection is still refused at validation time.
- `rc_runtime` `model_verification::an_authorized_legacy_https_probe_does_not_add_a_catalogue_endpoint`
  asserts that registering the same HTTPS endpoint keeps the probe on the
  legacy path without inventing a catalogue endpoint, and that a provider
  endpoint with no transport adapter is refused with zero generations.
- `rcommander::model::routing::tests::a_connection_is_added_with_a_free_id_and_refused_when_it_collides`
  asserts that an `ftp` connection is refused when stored while an `https`
  connection — what a reviewed remote analysis needs — is accepted.

The transport layer already supported TLS (`rc_network::http::Target::parse`
has a `cfg`-gated HTTPS test); only the provider-layer validator was stale, so
no network path changed.

Four owner-required scenarios had no application-level evidence and now have
controlled-wire regression tests: continuation after **Stop** without a second
review, source removal withdrawing the grant, a changed original refused with
zero provider connections and the unspent grant withdrawn, and a changed
source set not inheriting the reviewed permission. The removal test was
mutation-checked: deleting the `chat_revoke_remote()` call in
`chat_remove_analysis_source` makes it fail.

Evidence for this entry, Linux x86_64, Rust/Cargo 1.97.1, isolated
`RCOMMANDER_CONFIG_DIR`, `CARGO_INCREMENTAL=0` with
`CARGO_PROFILE_DEV_DEBUG=0`/`CARGO_PROFILE_TEST_DEBUG=0` verified absent from
the `rustc` invocation:

```bash
cargo test --locked --workspace                 # green, 0 failed (3 repairs above)
cargo test --locked -p rcommander --lib model::chat   # 100 passed, 0 failed
cargo fmt --all --check                         # clean
```

The handover's revision is not the state of this branch; the three repairs are
real regressions that a full workspace run catches and the reported focused
runs did not.

## 2026-12-04 — The review states the limits it enforces, and an absent remote choice says why

The owner's contract requires an approval that is bound to a scope **and** to
resource limits, and is understandable. The review sentence stated the time
limit as a hand-copied "30 minutes" while the exchange budget was invisible.
`rc_network::egress` now publishes `INFERENCE_GRANT_SECONDS`,
`INFERENCE_EXCHANGE_SECONDS` and `INFERENCE_GRANT_BYTES`; `approve_inference`
and the application's `REVIEW_EXCHANGES` are the single source for them, and
`ai.remote.review` renders `{minutes}` and `{exchanges}` from those values in
English, Czech and Arabic. A test pins the rendered sentence.

A second usability gap: when no reviewed remote target is eligible, the
"Analyze with a remote model" entry simply did not exist and the owner had no
way to learn which setting or endpoint was in the way. `Model::remote_decision`
now returns a locale key for each refusal, so `remote_target` (availability)
and `chat_remote_unavailable` (explanation) cannot drift; the reason rides on
the existing hover text of the "Analysis stays local" indicator.

That last placement is a corrected design, not the first attempt: rendering
the reason as its own label above the controls displaced the primary
"Create a document" action out of the clickable area, which
`a_new_document_is_reviewed_and_created_without_touching_the_sources` caught
across all three languages and both surfaces. The reason therefore adds no
widget, and that existing test remains the guard for the surface layout.

The translation guard `crates/rcommander/tests/i18n_keys.rs` now also reads
`src/model/chat/remote.rs` and `src/ui/chat_window/analysis.rs`, which it did
not before, so the keys of the reviewed-disclosure controls are checked in
both the English and Czech packs. `rc-i18n`'s Arabic parity test still checks
the byte-identical mirror, the key count and each key's placeholder set.

Evidence, same environment as the previous entry:

```bash
cargo test --locked --workspace                       # green, 0 failed
cargo test --locked -p rcommander --lib model::chat   # 102 passed, 0 failed
cargo test --locked -p rcommander --test i18n_keys    # 5 passed
cargo clippy --locked --workspace --all-targets -- -D warnings  # clean
cargo fmt --all --check                               # clean
```

## 2026-12-04 — Reviewed overwrite with a verified backup beside the original

Priority B's remaining gap was the overwrite answer: the review offered
**Overwrite** but `artifacts::create_in` refused it, so the owner had to rename
or skip. `rc_core::artifacts` now owns the replacement instead of a second
file-operation path:

- `OriginalSnapshot` fingerprints the bytes at the destination when the review
  shows it. A comparison over content, not metadata, so a same-length rewrite
  with a restored modification time is caught.
- `backup_beside` answers `name.backup`, then `name_1.backup` and so on. An
  existing backup is never a candidate, so earlier evidence cannot be lost.
- `replace_with_backup` is the ordered contract: prove the target is still the
  reviewed bytes, read it once (that read becomes both the backup and the second
  check), write the copy with a no-replace open, read the copy back and compare,
  check the target again, and only then publish the staged file over the
  original with the already-guarded atomic replace (`renameat_with` on Linux,
  `FileRenameInfoEx` with `REPLACE_IF_EXISTS` on Windows). Every rejection
  before the publish leaves the original untouched.

`chat_document_create(Overwrite)` now authorizes `Operation::Write` for the
exact reviewed path — the overwrite answer is that path's approval, and any
other path is refused instead of being written — records the audit event, and
reports the backup path. A destination that changed, vanished or stopped being
a regular file after the review is refused with a localized explanation and the
review asks again. The four collision answers (overwrite, automatic rename, a
typed name, skip) stay on the same surface, and the overwrite label now says a
backup is kept. New strings exist in English, Czech and Arabic, and
`ai.document.overwrite_separate` — the string that described the old refusal —
was removed from every pack rather than left as a lie.

The translation guard now also reads `src/model/chat/document.rs`, so the
document strings are checked in both packs for the first time.

Evidence, same environment:

```bash
cargo test --locked -p rc-core --lib artifacts          # 18 passed
cargo test --locked -p rcommander --lib model::chat::document  # 12 passed
cargo test --locked --workspace                         # green, 0 failed
cargo clippy --locked --workspace --all-targets -- -D warnings  # clean
cargo fmt --all --check                                 # clean
```

Mutation check: disabling the `OriginalSnapshot` comparison makes
`a_changed_original_stops_the_replacement_and_keeps_its_bytes` fail.

Not covered yet: an overwrite refused because the *backup* cannot be written
(the copy is only exercised for success, mismatch and refusal paths) and a
copy that is short because the volume filled up. Both keep the original, which
`write_backup` guarantees by writing before the publish, but no test drives a
real write failure.

## 2026-12-04 — Destination restrictions: named obstacle and next step

The staged-output guard refused a folder with a platform sentence from
`io::Error` ("the download directory must belong to the current user and
exclude other writers", "invalid download root"), wrapped in a generic
message, so an owner with a group-writable project folder was told nothing
they could act on.

`rc_core::staged_output::PlacementProblem` now carries the refusal as a value
— `NotAbsolute`, `NotDirectory`, `NotOwned`, `WorldWritable`,
`GroupWritable`, `Linked`, `UncPath`, `Unsupported`, `Refused(String)` — and
each platform guard returns it, so the decision the guard makes and the
explanation the interface shows have one source. `Directory::open_diagnosed`
exposes it; `Directory::open` keeps its `io::Result` signature. Group and
world writes are reported separately rather than merged, because they are the
two different answers a future policy decision would need.

Each `artifact.placement.*` string in English, Czech and Arabic names the
obstacle and the corrective action. A UNC destination now says to map the share
to a drive letter, which the Windows guard already accepts.

**No security check was removed or relaxed.** The investigation is
[Docs/DestinationRestrictions-2026-12-04.md](Docs/DestinationRestrictions-2026-12-04.md):
it records what each check protects, why the ownership and group-write rules
are not redundant with the guarded pin, and three decisions that need the
owner before any relaxation is written — sticky-bit group-writable
directories on Linux, network mounts whose filesystem may not support
`RENAME_NOREPLACE`, and a native handle-based implementation for direct UNC
paths, which cannot be claimed from a cross-compile.

Evidence, same environment:

```bash
cargo test --locked -p rc-core --lib staged_output   # 5 passed
cargo test --locked -p rcommander --lib model::chat::document  # 13 passed
cargo test --locked --workspace                      # green, 0 failed
cargo clippy --locked --workspace --all-targets -- -D warnings  # clean
cargo fmt --all --check                              # clean
cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu   # exit 0
cargo test --locked --no-run --target x86_64-pc-windows-gnu -p rc-core -p rc-network  # linked, exit 0
```

The Windows results are compile-and-link only; no Windows test executed and no
Windows runtime behaviour is claimed. The pre-existing `rc-agent` test-fixture
`unused_mut` warnings on that target are unchanged and unrelated.

## 2026-12-04 — Integration verification for the takeover branch

Environment: Linux x86_64, Rust/Cargo 1.97.1, `cargo` from the pinned stable
toolchain, isolated `RCOMMANDER_CONFIG_DIR` per run,
`CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`,
`CARGO_PROFILE_TEST_DEBUG=0`. The settings were verified effective rather than
assumed: a forced re-check of `rc-core` emitted
`-C opt-level=1 -C embed-bitcode=no -C debug-assertions=on` with no
`-C debuginfo` and no `-C incremental`.

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace` | 2,466 passed, 0 failed, 10 ignored |
| All targets | `cargo test --locked --workspace --all-targets` | 2,443 passed, 0 failed, 10 ignored |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Optimized build | `cargo build --locked --workspace --release` | exit 0, `target/release/rcommander` (39 MB) |
| Windows cross check | `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 (7 pre-existing Unix-gated test-helper warnings in `rc-runtime`, none from this change) |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

Live acceptance, re-run after the automatic-start work (opt-in, bounded, synthetic prompt, 96-token cap,
service stopped afterwards): `Stopped` → plan `strata serve --profile …/strata-iq3_s.json --host
127.0.0.1 --port 8080` → **unattended-start contract: approved=automatic, changed=reviewed, manual=asked**
→ started (pid 168656, readiness evidence `qwen3.8-flash-next-iq3_s`) → generation `OK`, 2 completion
tokens, `finish_reason=stop` → `Stopped` after the handle was dropped. 88 s including the cold engine
load, and no process was left behind. The same file also checks the predicate against the real
installation rather than a fixture.
| Windows test link | `cargo test --locked --no-run --target x86_64-pc-windows-gnu -p rc-core -p rc-network` | linked, exit 0 |

The ten ignored tests are the pre-existing opt-in live-provider and live-SFTP
cases. The Linux UI regression workflow's command list is embodied in these
suites — every one of its test functions runs inside the all-targets pass — but
the workflow file was not executed command by command.

Not run, and therefore not claimed: any native Windows or macOS execution, the
opt-in Vulkan snapshot render, the real loopback OpenSSH SFTP round trip, any
live paid provider, and the hosted CI gates. Cross-compilation is compile and
link evidence only.

Disk: 207 GB free at the end of the session (7% of 224 GB used), from 210 GB
free at the start. The working tree never exceeded a 3 GB `target/debug`; no
`cargo clean` was run and no pre-existing evidence directory was removed. One
accidental duplicate cross-target directory created during this session
(`target/x86_64-pc-windows-gnu-home`, 477 MB) was removed after the standard
`target/x86_64-pc-windows-gnu` location was used instead.

## 2026-12-04 — Reviewed replacement: authorized backups, a recoverable index, identity and metadata

Priority A of the extended assignment. The replacement written in the previous
session kept a verified copy and refused a changed original; this slice closes
the remaining concerns an independent review raised.

**The copy is its own authorized creation.** `replace_with_backup` now takes a
`BackupTarget` and asks for authorization twice — `Write` for the exact
replacement path and `Create` for the exact copy path — because creating a
backup file is not implied by permission to replace the original. A refused copy
destination writes nothing at all: `a_denied_backup_destination_writes_nothing_at_all`
and `a_refused_copy_destination_writes_nothing` both assert that the original,
the copy and every intermediate directory are untouched.

**A fallback location, with an index.** `rc_core::backups::BackupStore` keeps
copies in `<profile>/backups/` when the reviewed folder cannot take a new entry.
It extends the existing owners rather than adding a second file-operation path:
the copy is published by the same guarded staged placement, the record is the
same `transaction::FileRecord` the edit workspace already writes (now carrying
source identity, creation time, original and copy fingerprints, size,
modification time, permission bits and the operation), and the manifest uses the
existing serializer. `Transaction` is deliberately *not* used for the copy step
because it is built around changing a target and this step changes nothing. An
existing record directory is never reused and an existing copy is never a
candidate.

**Recovery is discoverable and goes through the same reviewed workflow.**
`chat_document_restore` puts the preserved bytes back by replacing the current
file — fingerprinting it, copying *it* first, and publishing atomically — so a
restore is itself reversible. `BackupStore::verify` refuses a tampered copy, and
`a_restore_without_a_verified_copy_is_refused` proves the document is left alone
when the recorded copy no longer matches its fingerprint. Both beside-original
and profile-store copies are indexed.

**Identity is separated from content equality.** `FileIdentity` records
`st_dev`/`st_ino` or the Windows volume serial and file index. A different file
object holding identical bytes is now refused
(`a_changed_file_object_is_refused_even_when_its_bytes_match`): that is exactly
what another program's write-and-rename produces, and destroying it would
discard a change the review never saw.

**The last verification moved as late as it can.** Staging, writing, syncing and
the permission fix now all happen *before* the final check, so the interval
before the atomic replace contains no heavy syscall. `replace_with_hook` is the
seam that proves it: `a_change_during_staging_is_caught_before_publication`
writes the destination from inside the window and asserts both that the
replacement is refused and that the other writer's bytes survive.

**Controlled write failures.** `a_failed_copy_stops_the_replacement_and_keeps_the_original`
pins a store directory and then removes it, which is the shape of a volume
becoming unavailable; `a_taken_copy_name_is_reported_and_never_reused` and
`an_unwritable_store_reports_rather_than_losing_the_original` cover the other
reachable failure shapes.

**Metadata.** The reviewed original's nine permission bits are carried onto the
replacement, so access is neither widened nor narrowed;
set-user-ID, set-group-ID and the sticky bit are deliberately dropped rather
than creating a privileged file the application just wrote
(`the_replacement_keeps_the_originals_permissions`,
`privileged_bits_are_not_copied_onto_the_replacement`). Ownership, ACLs, extended
attributes and Windows attributes are documented as **not** preserved, with the
reason, in [Docs/DestinationRestrictions-2026-12-04.md](Docs/DestinationRestrictions-2026-12-04.md),
which also now states exactly what the concurrency guarantee is and is not.

Evidence, Linux x86_64, isolated `RCOMMANDER_CONFIG_DIR`:

```bash
cargo test --locked -p rc-core --lib artifacts             # 26 passed
cargo test --locked -p rc-core --lib backups               # 8 passed
cargo test --locked -p rcommander --lib model::chat::document  # 17 passed
cargo test --locked --workspace                            # 2,486 passed, 0 failed, 10 ignored
cargo clippy --locked -p rc-core -p rcommander --all-targets -- -D warnings   # clean
cargo fmt --all --check                                    # clean
```

Not claimed: a write failure injected *inside* the copy write itself (the tested
failures are an unavailable destination and an occupied name), any network
filesystem behaviour, and any Windows metadata behaviour.

## 2026-12-04 — Bounded directory inventory and folder documentation (#58, second slice)

Issue #58 asks for "explicit bounded directory inventory and one overview" as its second
slice. The previous handoff wrongly recorded this as unapproved; the requirement is real,
it is now recorded as a versioned workload in
[ImplementationPlan.md](ImplementationPlan.md), and this entry implements it.

**The measurement is a service, not a prompt.** `rc_core::inventory` walks one explicitly
chosen root with explicit bounds — depth, entry count, total bytes, elapsed time — plus an
extension filter and a name/exclusion list, a cancellation predicate and a progress
callback. It reads metadata only: no inference, no network, no file content. Entries are
classified as file, directory, link, unsupported or inaccessible; a directory at the depth
frontier is described and explicitly marked as not expanded, so the tree never appears to
end where the walk stopped. Traversal cannot leave the root: links are recorded and never
followed, and `Inventory::absolute` refuses any entry that would resolve outside it.
Children are visited in one documented order, so two runs over an unchanged tree produce
the same report.

**The report separates fact from inference.** `Inventory::report` writes the bounds that
were applied, the counts it observed, whether the walk completed, every exclusion reason
with its count, every directory that could not be listed, and the entry list. That text is
the *verified* half of a folder document.

**Only a few files are read.** `model::chat::directory` reads at most twelve candidates
through the existing guarded `original_text` service, smallest first, and records for each
one whether it was read, denied, not text, unreadable or left out by the limit. A policy
refusal stays distinguishable from a missing file. A file that could not be read is never
counted as "there was no room".

**The request keeps the two kinds apart.** `document_draft::directory_synthesis_request`
labels the measurement and the verbatim excerpts as different things, tells the model it
may treat the measurement as fact, must treat an excerpt as evidence, and must never claim
to have read a file that was not sent. Anything it concludes must be marked as inference.
The provenance section is written by the application: it names the directory, the files
read with their byte coverage, the entries not read, the exclusion counts and the files
that did not fit, and states that paths are recorded so entries can be found again rather
than as an assertion that they are unchanged.

**Reuse, not a parallel workflow.** The composed folder document goes through the same
reviewed document workflow as the file-based draft: the same preflight, the same guarded
directory, the same policy decision for the output path, the same reviewed replacement and
backup when a destination is occupied. The planned output name is added to the exclusion
list before the walk, so a generated document never enters its own input.

**UI.** A "Document this folder…" action sits in the same row as the existing document
action — deliberately, because an earlier attempt at a separate row pushed the primary
control out of reach on a short surface. It shows the measured-versus-read note in the
review, and the control is offered only when a folder is being looked at. New strings in
English, Czech and Arabic.

Evidence, Linux x86_64, isolated `RCOMMANDER_CONFIG_DIR`:

```bash
cargo test --locked -p rc-core --lib inventory                        # 16 passed
cargo test --locked -p rc-runtime --lib document_draft                # 12 passed
cargo test --locked -p rcommander --lib model::chat::directory        # 6 passed
cargo test --locked -p rcommander --lib model::chat::document         # 19 passed
cargo test --locked --workspace                                       # 2,515 passed, 0 failed, 10 ignored
cargo clippy --locked -p rc-core -p rc-runtime -p rcommander --all-targets -- -D warnings  # clean
```

**Not implemented in this slice, and recorded as such in the plan:** per-directory
documents and child summaries, incremental refresh with source fingerprints, any output
format other than the verified text/Markdown path, and any automatic indexing. The walk
runs on the calling thread for this slice — bounded, but a later slice should move it to a
worker with the progress callback the service already provides. No live provider ran; the
document tests use the existing synthetic provider.

## 2026-12-04 — Capability-aware destinations, honest durability, and a written proposal

Priority C. No destination guard was relaxed; the change is that a destination is now
described by what it *can* do rather than by one refusal.

`rc_core::staged_output::capabilities` reports the separated capabilities — inspection,
creation without replacement, reviewed replacement, a copy beside the original, a copy in
the profile store, atomic publication, and durability of the directory entry — together
with the refusal as a value. `a_shared_folder_stays_readable_while_writing_is_refused`
pins the split that matters: a group-writable folder is still readable and analysable, and
only placement is refused. A future change cannot quietly collapse "cannot write" into
"cannot be used".

Placement now also flushes the **directory entry** after the atomic rename. Before this,
the file's bytes were synced but the new name was not, so a crash could leave the data
without the name. `sync_directory` reports whether the flush succeeded and
`durable_placement` carries that fact instead of a claim; on a network mount the flush
means the server accepted it, which is stated rather than dressed up.

**A correction to this branch's own earlier reasoning, recorded rather than quietly
fixed:** the previous destination document proposed accepting group-writable directories
guarded by the sticky bit, by analogy with `/tmp`. That is wrong and is withdrawn. The
sticky bit restricts rename and unlink of entries you do not own; it does not stop another
writer from modifying the *contents* of the file the review fingerprinted, and it does not
constrain the directory's owner. Sticky is not a content-safety property.

The proposal that replaces it is in
[Docs/DestinationRestrictions-2026-12-04.md](Docs/DestinationRestrictions-2026-12-04.md):
three options, with `RENAME_EXCHANGE` (Linux) and `ReplaceFileW` (Windows) as the only
mechanisms that make comparison and replacement one indivisible act, the tests a future
implementation would need, and the explicit statement that Windows behaviour cannot be
claimed from a cross-compile. **Owner decision requested; nothing was relaxed.**

Evidence:

```bash
cargo test --locked -p rc-core --lib staged_output    # 8 passed
cargo test --locked --workspace                        # green
```

## 2026-12-04 — Recoverable workload state: journal before, journal after (Priority E, first slice)

The requirement is that recoverable state is persisted before and after every execution
step, by the application rather than by the model, because a model may stop for quota,
context, provider failure, cancellation or hardware reasons with no final message. This
slice reconciles that with what already exists instead of adding a second engine:

- the **record pattern** is the one `model::checkpoint` already uses — a versioned record,
  written through a temporary file, renamed atomically, then read back and compared before
  it is trusted;
- the **directory-entry flush** is the same `staged_output::sync_directory` the reviewed
  replacement now uses;
- the **vocabulary** keeps the application's existing names for equivalent states and adds
  only the ones that were missing.

`rc_core::workload` is headless and has no window-system or provider dependency.

**Lifecycle.** `Pending → Prepared → Running → Verifying → Completed`, with `Interrupted`,
`Failed` and `Blocked` for the other endings. A step cannot be prepared without an
acceptance criterion, cannot be prepared while a dependency is unfinished, and cannot be
completed without evidence.

**Both checkpoints are enforced, not advisory.** A transition is applied in memory *and*
persisted, or neither: `Session::transact` restores the previous state when the journal
cannot be written, so a step can never exist in memory in a state the journal never saw.
`a_step_cannot_start_without_a_durable_pre_record` drives this against a journal whose
directory cannot be created and asserts the in-memory step list is unchanged.

**Interruption is classified, never replayed.** `Workload::recover` reports, for each
started-but-unfinished step, `Unknown` (started, no evidence), `ExecutedUnverified`
(evidence present but no recorded end) or `NotExecuted` (still `Prepared`), and
`Recovery::needs_human` marks the two the application must not resolve by itself.
`Session::interrupt` then moves the unfinished steps to `Interrupted` so a later transition
cannot treat an abandoned step as running.

**Provider independence.** A workload records a provider *label*, never a credential.
`resume_with` re-points prepared and interrupted steps at another provider and refuses an
empty one; the test reads the record back and asserts it contains none of `api_key`,
`apikey`, `token`, `password`, `secret` or `bearer`. The caller still owns re-evaluating
privacy, capabilities and authorization — this layer does not decide them.

**Efficient persistence.** One compact JSON record per workload, rewritten atomically;
artifacts are *references* with an optional fingerprint and an optional pointer to recovery
material, and `ChangedArtifact` says in its own documentation that a reference is not a
backup. No repository copies, no per-step snapshots.

Evidence:

```bash
cargo test --locked -p rc-core --lib workload      # 12 passed
cargo clippy --locked -p rc-core --all-targets -- -D warnings   # clean
```

**Not implemented in this slice:** an executor that drives a real multi-step workload
through the journal, reconciliation against live filesystem or service state, resource
monitoring (quota, memory, disk, budget) — none of which is invented here — retention and
bounding of accumulated records, and any UI surface. The `Session` API is the seam an
executor would use.

### Windows cross-compilation defect found and corrected

The first Windows cross-check of this session failed to compile: `file_index()` and
`volume_serial_number()` on `MetadataExt` require the unstable `windows_by_handle` feature.
Windows now reports no file identity instead of using an unstable API, with the reasoning in
[Docs/DestinationRestrictions-2026-12-04.md](Docs/DestinationRestrictions-2026-12-04.md):
a composite of timestamps and size is not an identity, and a false "different file" would
refuse a legitimate replacement. Content equality still applies on Windows; only the
identity check is skipped. The cross-check and cross test link both pass afterwards, which
is compile-and-link evidence only.

## 2026-12-04 — Integration verification for the extended assignment

Environment: Linux x86_64, Rust/Cargo 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`,
`CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`.

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace` | 2,528 passed, 0 failed, 10 ignored |
| All targets | `cargo test --locked --workspace --all-targets` | 2,505 passed, 0 failed, 10 ignored |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Optimized build | `cargo build --locked --workspace --release` | exit 0 |
| Windows cross check | `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 (7 pre-existing Unix-gated test-helper warnings in `rc-runtime`, none from this change) |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

Live acceptance, re-run after the automatic-start work (opt-in, bounded, synthetic prompt, 96-token cap,
service stopped afterwards): `Stopped` → plan `strata serve --profile …/strata-iq3_s.json --host
127.0.0.1 --port 8080` → **unattended-start contract: approved=automatic, changed=reviewed, manual=asked**
→ started (pid 168656, readiness evidence `qwen3.8-flash-next-iq3_s`) → generation `OK`, 2 completion
tokens, `finish_reason=stop` → `Stopped` after the handle was dropped. 88 s including the cold engine
load, and no process was left behind. The same file also checks the predicate against the real
installation rather than a fixture.
| Windows test link | `cargo test --locked --no-run --target x86_64-pc-windows-gnu -p rc-core -p rc-runtime` | linked, exit 0 |

The ten ignored tests are the pre-existing opt-in live-provider and live-SFTP cases. Not
run and therefore not claimed: any native Windows or macOS execution, the opt-in Vulkan
snapshot render, the real loopback SFTP round trip, any live paid provider, and the hosted
CI gates.

Disk: 206 GB free at the end (8% of 224 GB used), from 207 GB at the start of this
assignment. `target/` grew by about 2 GB, entirely under the standard `target/` layout; no
duplicate target directory was created this session and no `cargo clean` was run.

## 2026-12-04 — Workload journal: every transition transactional, identity collision-free (Priority A)

An independent inspection of `rc-core/src/workload.rs` found seven defects in the slice
committed earlier the same day. All seven were reproduced with a failing test before any
production code changed, and are now covered by 35 tests in the module.

**A1 — transitions outside the transaction.** Only `add()` used `Session::transact`;
`prepare`, `begin`, `verifying`, `complete`, `fail`, `interrupt` and `resume_with` mutated
the workload and then called `persist()`, so a failed write left the new state in memory.
Every transition now runs inside `transact`, and the mutation of `interrupt` moved inside it
too — it had been changing the steps *before* the snapshot was taken, which made its rollback
restore the interrupted state. `a_failed_pre_checkpoint_prevents_execution`,
`a_failed_post_checkpoint_leaves_the_step_unfinished_and_blocks_dependents` and
`a_failed_begin_verifying_fail_interrupt_and_resume_all_roll_back` assert that memory *and*
the on-disk record are both unchanged, that a dependent step does not become ready, and that
a refused `begin` leaves nothing to begin from.

**A2 — durability.** The temporary file is now flushed (`sync_all`) **before** the rename, so
a crash cannot publish a name whose content was never written; the temporary name is unique
per writer; and the flush verdict is a value (`Durability::EntryFlushed` / `ContentOnly` /
`Failed`). A `Failed` verdict is surfaced as `WorkloadError::DurabilityUnconfirmed`: the
in-memory state follows the disk because the publication really happened, but every further
transition is refused until `Session::reconcile` re-reads the record. This is the distinction
the assignment asked for between a confirmed rollback and an unknown persistence outcome.
Two documented test seams (`failing_writes`, `failing_durability`) make both shapes
deterministic, because a real `ENOSPC` cannot be arranged portably and a privileged process
can write into a directory with no permission bits.

**A3 — identity.** `safe_id` replaced unsafe characters, so `a/b` and `a_b` shared a file and
one workload could silently overwrite another. The record name is now a readable hint plus a
16-hex-character SHA-256 prefix of the full identifier, `load` refuses a record whose `id`
differs from the one requested (`IdentityMismatch`), `save` refuses to overwrite a record
belonging to another identifier, and `ids()` reads identifiers from the records rather than
from file names. Cases differing only in case, only in separators, or sharing a long prefix
are all covered.

**A4 — concurrency.** A single-writer claim (`<key>.lock`) refuses a second live writer and
takes over a claim older than `LOCK_TTL_SECONDS`, reporting whose claim it displaced.
Revision monotonicity refuses a stale in-memory copy (`StaleRevision`), so atomic rename is
not mistaken for lost-update protection. A truncated record is `Unreadable` and a save over
it is refused, keeping the damage visible rather than papering over it.

**A5 — recovery classification.** `interrupt()` recorded no origin, and `recover()` only
looked at `Running`/`Verifying`, so interrupting a step made it disappear from recovery.
`interrupted_from` is now recorded, `recover()` classifies interrupted steps from it, and
`Recovery` distinguishes `NotExecuted`, `PartiallyExecuted` (with operation counts),
`ExecutedUnverified`, `VerifiedNotRecorded` and `Unknown`. Reconciliation is an explicit
typed transition (`Resolution::{NotExecuted, Completed, Failed, NeedsHuman}`), and
`reconcile_step(.., Completed, ..)` is refused unless the criteria are answered.

**A6 — acceptance evidence.** A nonempty string was treated as proof. Evidence is now typed
(`ToolResult`, `IndependentTest`, `HumanAcceptance`, `ArtifactFingerprint`, `ModelClaim`) and
tied to the criterion it answers; `complete` is refused while any criterion is unanswered,
and a `ModelClaim` never satisfies one. A version 1 record still loads, with its bare-string
evidence read as a model claim, so an old record cannot claim a completion its evidence never
supported.

**A7 — secrets.** Free-form text is scrubbed before serialization
(`api_key`/`token`/`password`/`authorization`/`bearer` assignments and `sk-`/`ghp_`/`xoxb-`
tokens), reusing the audit layer's `***` marker; a provider label that looks like a credential
is refused outright (`SecretInLabel`). The test reads the record back and asserts the raw
token is absent.

Evidence, Linux x86_64, isolated `RCOMMANDER_CONFIG_DIR`:

```bash
cargo test --locked -p rc-core --lib workload      # 35 passed, 0 failed
cargo test --locked --workspace                    # 2,551 passed, 0 failed, 10 ignored
cargo clippy --locked -p rc-core --all-targets -- -D warnings   # clean
cargo fmt --all --check                            # clean
```

Not claimed: a genuine `ENOSPC` or failing `fsync` (the seams synthesize the failure before
the write and the verdict after it), any Windows durability behaviour beyond
`Durability::ContentOnly` being reported honestly, and cross-process locking beyond the
claim file's existence and age.

## 2026-12-04 — Provider-supplied reasoning, shown only when the provider sends it (Priority B, slice)

Issue #62 asks for optional collapsible reasoning "only when the provider actually supplies a
separate reasoning field or event". The OpenAI-compatible decoder read `content` and
`tool_calls` and dropped `reasoning_content`/`reasoning` entirely, so a provider that sent
reasoning had it discarded.

- `StreamEvent::Reasoning` and `ChatReply::reasoning` are new and are filled **only** from a
  distinct reasoning field on the wire. `None` means the provider supplied none, which the
  documentation states is not the same as "the model did not think".
- `openai_chat::Completion` accumulates it separately from the answer text, so a model that
  writes "Thinking: …" into its content is answered text and is not reclassified.
  `reasoning_inside_the_answer_text_is_not_treated_as_reasoning` pins that.
- The chat panel shows it behind **Show reasoning**, collapsed by default, bounded at 32 KiB,
  and reset at the start of every turn and by New conversation, so a previous turn's
  reasoning can never appear under a later answer.
- It never reaches the answer or the copy: reasoning lives in its own session field, not in
  any transcript line, so `response_fragments` (complete-response copy) and the outgoing
  history (which is built from `line.text`) cannot contain it. That is a structural
  guarantee, and `provider_reasoning_is_kept_separate_from_the_answer_and_the_copy` proves
  it end to end.
- During a progressive analysis pass the reasoning is counted as activity instead of being
  displayed, because a per-range trace is noise about a range rather than about the answer.

Already present and verified rather than rebuilt: the bottom status row already shows the
selected model, the routed model and the separately marked actual answering model, with
token counts, rate and wait state; accepted Send/Continue already collapses the analysis
details; per-message and fenced-code copy already exist.

Evidence:

```bash
cargo test --locked -p rc-llm --lib            # 38 passed, including three reasoning decoder tests
cargo test --locked -p rcommander --lib model::chat   # 121 passed
cargo test --locked --workspace                # 2,556 passed, 0 failed, 10 ignored
cargo clippy --locked --workspace --all-targets -- -D warnings   # clean
```

Not claimed: that any particular live provider sends a separate reasoning field. The
Ollama NDJSON adapter reports `None` because its stream carries no such field; a live Strata
session with a reasoning model would be needed to see one, and no provider was contacted.

## 2026-12-04 — Journal leases: ownership, not elapsed time (Priority 1)

Eight edge cases were inspected, reproduced with a failing test, and corrected. The theme is
that the previous claim file proved nothing: it could be displaced while its writer was alive,
two racers could both take it over, `save` never looked at it, and releasing it deleted
whatever was there.

**A live writer is never displaced.** Takeover now requires the claimed process to be
provably gone (`/proc/<pid>` on Linux; an unknown answer is treated as "alive") *and* the
lease to have expired. A claim held by the current process is refused too — one writer per
workload. `a_live_writer_is_never_displaced_even_after_the_lease_age_passes` advances the
clock ten TTLs past a live claim and asserts the second writer is still refused.

**The lease clock is the claim's own timestamp.** Reading the file's modification time was
wrong: a freshly written claim looked stale whenever the caller's clock was ahead of the
filesystem's, which is exactly how the first re-run of the race test let both writers win.
The claim states when it was taken, and that value decides expiry.

**Two racers cannot both win.** A rename is not conditional on content, so the takeover
reads the moved file back: if it is not the stale claim that was observed, another racer had
already replaced it and this writer has just moved a *live* claim. That claim is put back and
the writer gives up. `two_writers_racing_a_stale_lease_produce_exactly_one_owner` asserts
exactly one winner.

**Ownership is enforced on every save.** `Journal::save` takes the guard and checks it before
writing the temporary file and again immediately before the rename, so a writer whose lease
was taken over cannot publish over the new owner's record:
`a_save_is_refused_when_the_writer_no_longer_holds_the_lease` also asserts that nothing was
published.

**Release verifies ownership.** `Drop` removes the claim only if it still names this writer.
`releasing_a_lease_we_no_longer_hold_leaves_the_new_owners_lock` proves a displaced writer
cannot delete the new owner's lease.

**Long-running work renews instead of racing the TTL.** `Session::renew` re-writes the claim
after verifying ownership, and every transition renews automatically once the lease is past
half its life. Renewal by a writer that lost the lease is refused with `LeaseLost`.

**`ContentOnly` is not confirmed crash durability.** `Durability::entry_confirmed` is now
true only for `EntryFlushed`; `content_confirmed` covers `ContentOnly`. Treating the two as
the same was the conflation the previous report flagged.

**Reconciliation re-attempts the flush.** `reconcile` re-reads the record *and* re-flushes
the directory, and only clears the doubt when the flush succeeds. A journal that still cannot
flush keeps the refusal rather than papering over it.

**A restart does not assume durability.** The verdict is persisted in the record
(`last_durability`). Because the verdict is only known *after* publishing, an unconfirmed one
costs one small re-publication that carries it. `Session::open` starts such a record
`Unreconciled`, so a new process must reconcile before it may build on it.

Evidence, Linux x86_64, isolated `RCOMMANDER_CONFIG_DIR`:

```bash
cargo test --locked -p rc-core --lib workload      # 45 passed, 0 failed
cargo test --locked --workspace                    # 2,566 passed, 0 failed, 10 ignored
cargo clippy --locked -p rc-core --all-targets -- -D warnings   # clean
cargo fmt --all --check                            # clean
```

Not claimed: liveness detection on non-Linux platforms (`pid_alive` returns "unknown", so a
non-Linux claim is displaced on lease age alone), and any test that kills a real process —
the dead pid is found by scanning for an unused one.

## 2026-12-04 — Headless workload executor (Priority 2)

`rc-core::executor` drives a journaled workload through one lifecycle, independent of any
model or provider. A [`Planner`] says what a step intends; the executor decides whether it
may run, records the intent, performs it through a registered [`Tool`], verifies with typed
evidence, and only then records completion.

The order is the contract and is enforced, not documented:
dependencies → capability → authorization → resources → approval → **pre-execution
checkpoint** → operations → verification → **post-execution checkpoint** → dependent
release. A refusal in any of the first five leaves the step `Pending` and nothing ran; a
failure after the pre-checkpoint is recorded rather than assumed away.

**No operation with an unknown effect is ever replayed.** A tool that reports `Unknown`
records the doubt, blocks the step and stops the run; the recovery scan does not report a
blocked step, and a second run does not execute it again
(`an_unknown_effect_stops_the_step_and_is_never_replayed` asserts the tool is not called
twice and that the run ends `Deadlocked`).

**Three modes, one lifecycle.** `Automatic`, `SemiAutomatic` and `StepByStep` differ only in
when a human is asked: never, only before an externally visible operation, or before every
step. `the_three_modes_share_one_lifecycle_and_differ_only_in_when_they_ask` counts the
questions (0, 1, 2) and asserts that a deferral leaves the step untouched.

**Evidence is what completes a step.** A tool that succeeds without answering a criterion
produces `StepOutcome::Failed` and a `Failed` step, never a completed one
(`a_step_whose_criteria_are_not_answered_never_completes`).

**Recovery is a decision, not a replay.** `reconcile_after_interruption` returns a prepared
step to `Pending` — it certainly did not run — and blocks anything that had started, because
only a human or a reconciling read of the real world can say what a started operation did.

**Resources are never invented.** A *known* shortage refuses the step; an unknown balance is
recorded as the limitation `executor.resource_unknown` instead of being guessed.

**Deterministic tools only in this slice.** `synthetic.answer` and `synthetic.echo` are test
tools; a real capability is added by implementing `Tool` over an existing execution broker,
never by reaching outside one. No live inference was involved.

Evidence:

```bash
cargo test --locked -p rc-core --lib executor     # 12 passed, 0 failed
cargo test --locked --workspace                   # 2,578 passed, 0 failed, 10 ignored
cargo clippy --locked --workspace --all-targets -- -D warnings   # clean
cargo fmt --all --check                           # clean
```

Not implemented in this slice: a planner backed by a model, retry policy for definitively
failed (not unknown) operations, per-model step sizing, and the provider-switch demonstration
of Priority 5.

## 2026-12-04 — Persistent knowledge and deterministic context (Priorities 3 and 4)

**`rc-core::knowledge`** is the durable side of the model's working memory: one JSON record per
piece of knowledge, with a stable identity (a digest of kind and title, so `a/b` and `a_b`
cannot collide), provenance, source revision, applicability, verification status, freshness,
privacy classification and references to the original evidence.

Two rules are enforced rather than documented:

- **A model suggestion cannot be stored as verified knowledge.** `KnowledgeKind::may_be_verified`
  is false for `ModelSuggestion`, and `put` refuses `Verification::Verified` on such a kind
  with `SuggestionCannotBeVerified`. Retrieved documentation and implementation knowledge are
  separate kinds; nothing promotes one to the other implicitly.
- **Stale is not current.** `invalidate` keeps the record — an outdated architecture
  description is evidence of what was believed — but marks it, and `Filter::current` excludes
  it. `invalidate_changed_revision` does this automatically when the source a record was
  written against moves.

A body over 16 KiB is bounded and the artifact is referenced instead, so the store never
becomes a second copy of the project. There is no vector database and no new dependency:
retrieval is a deterministic filter plus a stable order.

**`rc-core::context`** assembles a model's working context from a request, the knowledge
store and the live workload. Mandatory material — security rules, owner contracts, the
objective, the acceptance criteria, the verified execution state and the unresolved risks —
is either present or the assembly is refused with `ContextRefusal::MandatoryTooLarge`. That
refusal is the mechanism by which a caller learns to divide work into smaller steps; dropping
a security rule or an acceptance criterion to make room is not offered.

Optional knowledge is selected by kind, then verification, then recency, and is filtered by
privacy and currency. Anything that does not fit is reported in `omitted` with its reason,
never deleted. Token counting uses a provider counter when the caller has one and a
conservative four-characters-per-token estimate otherwise — over-estimating wastes space,
under-estimating overflows, and only one of those fails safely.

`capacities_from_eight_to_two_hundred_and_fifty_six_thousand_keep_the_mandatory_material`
runs the same request at 8K, 16K, 32K, 64K, 128K and 256K and asserts that every mandatory
item survives at each capacity, that nothing overflows, and that a larger window never
selects less.

Evidence:

```bash
cargo test --locked -p rc-core --lib knowledge    # 10 passed
cargo test --locked -p rc-core --lib context      # 10 passed
cargo test --locked --workspace                   # 2,597 passed, 0 failed, 10 ignored
cargo clippy --locked -p rc-core --all-targets -- -D warnings   # clean
cargo fmt --all --check                           # clean
```

Not implemented: retrieval by semantic similarity (deliberately — deterministic only for
now), a UI surface for the store, retention limits, and wiring the assembler into the chat
path.

## 2026-12-04 — Model replacement demonstration (Priority 5)

`crates/rc-core/tests/provider_replacement.rs` is the end-to-end acceptance scenario the
roadmap asks for, headless and against deterministic tools. A provider here is a context
capacity, a privacy level, a reachability flag and a capability list — no paid inference, and
"same model name" is deliberately not treated as "same capability".

**`a_workload_finishes_under_a_second_provider_without_repeating_verified_work`** runs the
ten ordered steps: provider A (8K) completes and verifies two steps; A becomes unavailable;
the executor detects it and stops with `Refused`; the journal — not a conversation — reports
`inventory: completed, design: completed, implement: pending` and says `implement` is next;
reconciliation records that nothing started; provider B (64K) is evaluated for privacy and
capability, a fresh context is assembled from durable state (and is shown to contain
`design: completed`, so B knows what is already done), the workload is re-pointed with
`resume_with`, and B finishes. The performed-operations log is asserted exactly as
`[a/inventory, a/design, b/implement, b/verify]` and each step is asserted to have run once.

**`an_unknown_external_effect_needs_a_human_and_is_never_repeated`** has the provider vanish
between intent and effect. The tool reports `Unknown`, the executor blocks the step and stops
with `UnknownEffect`, the dependent step is not released, a second run does not touch the
operation, and only an explicit `Resolution::Completed` carrying `HumanAcceptance` evidence
releases the dependent step. This found a real gap: `Session::reconcile_step` refused a
`Blocked` step, which left an unknown outcome unresolvable — `Blocked` is now an accepted
starting state, because that is precisely the state a human must resolve.

**`a_provider_that_cannot_hold_the_context_refuses_the_step_rather_than_shrinking_it`**: a
step whose mandatory material exceeds 400 tokens is refused by A with
`context.mandatory_too_large`, nothing runs and the step stays `Pending`; the same step
completes under B's 64K window with the full mandatory material, not a reduced version of it.

**`a_provider_without_the_capability_is_refused_even_when_it_has_the_capacity`** and
**`private_knowledge_is_not_carried_to_a_more_open_replacement_provider`** cover the other two
failure shapes: capacity is not capability, and a `Private` record stays out of a `Public`
request while remaining available to a local one.

Evidence:

```bash
cargo test --locked -p rc-core --test provider_replacement   # 5 passed, 0 failed
cargo test --locked --workspace                              # 2,602 passed, 0 failed, 10 ignored
cargo test --locked --workspace --all-targets                # 2,579 passed, 0 failed, 10 ignored
cargo clippy --locked --workspace --all-targets -- -D warnings   # clean
cargo fmt --all --check                                      # clean
```

Not claimed: any real provider, real routing decision, quota or price. Provider selection in
this scenario is explicit and its criteria are the small evaluated facts above, not the
resource-aware routing of Priority 6, which is not implemented.

## 2026-12-04 — Provider fit evaluation and corrected destination capabilities (Priority 6)

**`rc-core::provider_fit`** is additive, not a router: an evaluation the existing router, the
executor and the interface can each ask before choosing a model. It reads facts from types
that already exist (`ModelProfile::effective_capabilities`, `price_class`, `context_tokens`,
`local`, `enabled`) plus a quota balance and a reachability observation the caller supplies.

Its whole purpose is the three-way answer:

- **refused** from a known fact — disabled, wrong privacy, missing capability, unreachable,
  known capacity or balance too small, known price above budget;
- **suitable** when every relevant fact is known;
- **suitable with unknowns**, naming them, when something that mattered was never measured.

`Unknown::{Context, Quota, Price, Reachability}` keeps "nobody configured this" out of both
the acceptable and the unacceptable bucket. `facts_from_a_profile_carry_only_what_the_catalogue_holds`
asserts that a fresh catalogue entry yields three unknowns rather than three passes.

The ordering is deterministic and states the owner's priorities: usable first, local first,
known price before unknown then cheapest, known capacity before unknown then largest, then the
catalogue id so iteration order never decides.

**Destination capabilities were corrected, not relaxed.** The previous report flagged two
fields as overconfident and both are now honest:

- `durable_placement` changed from `bool` to `Option<bool>` and is `None` until a flush has
  actually been attempted here. It had been computed from a platform predicate, which said
  nothing about the filesystem in use. `capabilities_measured` now performs a real directory
  flush and reports its outcome.
- `backup_in_store` remains `true` but its documentation now says exactly what that means: a
  statement about the profile store's independence from this destination, not a probe that
  the store exists or is writable. A caller that needs that must try it.

No placement guard was changed and no security boundary was relaxed.

Evidence:

```bash
cargo test --locked -p rc-core --lib provider_fit    # 12 passed
cargo test --locked -p rc-core --lib staged_output   # 9 passed
cargo test --locked --workspace                      # green, 0 failed
cargo clippy --locked --workspace --all-targets -- -D warnings   # clean
cargo fmt --all --check                              # clean
```

Not implemented: consulting `provider_fit` from the live router (it is available, not wired),
credit balances, cached-input prices and cache affinity — none of which exist as configured
facts yet, and inventing them is exactly what this module refuses to do.

## 2026-12-04 — Provisional analysis streaming (Priority 7)

The chat already streamed ordinary answers incrementally, but during a progressive analysis
every streamed chunk was reduced to a character count and discarded: the owner saw nothing
until a whole range committed. Issue #62 asks for genuinely incremental display, and warns
specifically against duplicating content when a range finishes.

The streamed text now lands in a **provisional buffer that is not the transcript**. It is
displayed above the status row with the label "Being read now — not yet verified", and a
committed range clears it in the same step that records the report, so the same words can
never appear twice with one copy looking like evidence.

The buffer is display state and nothing else: it is not a transcript line, so it cannot reach
the copied response or the outgoing history; it is not counted as coverage; it is bounded at
8 KiB; and it is cleared at the start of every turn and by New conversation.
`provisional_analysis_text_never_becomes_evidence_or_a_copied_answer` asserts that the
copyable fragments do not contain it and that a commit clears it.

Provider reasoning arriving during an analysis pass still contributes nothing but activity:
a per-range reasoning trace is noise about a range, not about the answer.

Evidence:

```bash
cargo test --locked -p rcommander --lib model::chat   # 123 passed
cargo test --locked -p rcommander --test i18n_keys    # 5 passed, both packs
cargo test --locked --workspace                       # 2,617 passed, 0 failed, 10 ignored
cargo clippy --locked --workspace --all-targets -- -D warnings   # clean
cargo fmt --all --check                               # clean
```

Not verified: the visual result in a real window on a small or RTL layout — the labels are
translated and the surface is a bounded scroll area, but no screenshot or native run was made.
The remaining #62 items not done in this assignment are listed in the handoff.

## 2026-12-04 — Integration verification for assignment IV

Environment: Linux x86_64, Rust/Cargo 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`,
`CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`.

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace` | 2,617 passed, 0 failed, 10 ignored |
| All targets | `cargo test --locked --workspace --all-targets` | 2,594 passed, 0 failed, 10 ignored |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Optimized build | `cargo build --locked --workspace --release` | exit 0 |
| Windows cross check | `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 (7 pre-existing Unix-gated test-helper warnings in `rc-runtime`, none from this change) |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

Live acceptance, re-run after the automatic-start work (opt-in, bounded, synthetic prompt, 96-token cap,
service stopped afterwards): `Stopped` → plan `strata serve --profile …/strata-iq3_s.json --host
127.0.0.1 --port 8080` → **unattended-start contract: approved=automatic, changed=reviewed, manual=asked**
→ started (pid 168656, readiness evidence `qwen3.8-flash-next-iq3_s`) → generation `OK`, 2 completion
tokens, `finish_reason=stop` → `Stopped` after the handle was dropped. 88 s including the cold engine
load, and no process was left behind. The same file also checks the predicate against the real
installation rather than a fixture.
| Windows test link | `cargo test --locked --no-run --target x86_64-pc-windows-gnu -p rc-core` | linked, exit 0 |

The ten ignored tests remain the pre-existing opt-in live-provider and live-SFTP cases. Not
run and not claimed: any native Windows or macOS execution, the opt-in Vulkan snapshot, the
real loopback SFTP round trip, any live paid provider, and the hosted CI gates.

Disk: 206 GB free at the end, unchanged from the start of this assignment. `target/` stayed
under 18 GB in the standard layout; no duplicate target directory was created and no
`cargo clean` was run.

## 2026-12-04 — Executor hardened before real tool integration (Priority 1)

Five defects found by independent inspection, each reproduced with a failing test first.

**Resources were never evaluated.** `run_step` passed `Needs::default()` to the check, so a
step with no budget left ran anyway. `PlannedOperation` now declares `needs`, the step's total
is the sum of what is known, and the sum is `None` if any part is unknown — a total that
silently ignored an unknown term would be a number nobody measured. A known shortage refuses
before the pre-checkpoint; an unknown one is recorded as `executor.resource_unknown`. The
budget then shrinks as the step proceeds, and `ToolResult::Done` may report a *measured*
`spent`, so an optimistic estimate that turns out to be wrong stops the remaining operations.

**Persistence results were discarded.** Five call sites used `let _ =`. Every outcome is now
checked; a failure to record what an operation did stops the step with
`StepOutcome::Uncertain` and a `StopReason::Uncertain`, and `a_failed_outcome_checkpoint_stops_the_next_operation`
uses a journal that fails from the fourth write onward to place the failure *after* a real
effect and asserts the second operation never runs.

**A cancellation is not one thing.** `CancelEffect::{Nothing, Partial, Completed, Unknown}`
replaces a single "cancelled" answer. `Nothing` leaves the operation as an `Intent` and does
not mark it done; `Partial` and `Unknown` record the doubt and block the step; only
`Completed` may record the tool's observations.

**A registered tool is not an authorization.** A `Authorizer` seam is consulted for every
operation before any of them runs, so a refusal cannot leave a half-executed step.
`AuthDecision::NeedsApproval` is deliberately *not* treated as approval — an approval
requirement is not an approval. `GrantAll` and `DenyAll` are named so a caller states which
it is; nothing constructs `GrantAll` implicitly.

**A tool's own claim is not verification.** The `ToolResult::done(detail, criteria)`
constructor fabricated `ToolResult` evidence for every criterion passed to it and has been
removed. A `Verifier` seam now judges the observations: `VerifyNothing` (no independent
check) makes a step fail, and `AcceptObservations` forwards only evidence that names a real
criterion.

Evidence, Linux x86_64, isolated `RCOMMANDER_CONFIG_DIR`:

```bash
cargo test --locked -p rc-core --lib executor          # 20 passed
cargo test --locked -p rc-core --test provider_replacement  # 5 passed
cargo test --locked --workspace                        # 2,625 passed, 0 failed, 10 ignored
cargo clippy --locked -p rc-core --all-targets -- -D warnings   # clean
```

Not claimed: any real execution broker, policy engine or wallet behind `Authorizer` — the
seam exists and is enforced, but the production implementation of it is Priority 2.

## 2026-12-04 — The executor drives real authorized capabilities (Priority 2)

`rc-core::runtime_tools` is where the executor stops being synthetic. Four capabilities, each
built on a service the application already owns and given nothing it was not already granted:

| Capability | Service | What it does |
| --- | --- | --- |
| `runtime.system` | `system_info::inventory` | Reports what exists on the search path; executes nothing |
| `runtime.inventory` | `inventory::inventory` | Measures one directory within explicit bounds |
| `runtime.inspect` | `original_text::TextTarget` | Reads one file through the guarded reader, and keeps the excerpt out of the evidence when the inspection is private |
| `runtime.artifact` | `artifacts::create_in` | Places one reviewed artifact with no-replace semantics |

**Authorization is the application's own.** `PolicyAuthorizer` asks `crate::policy` — the engine
that already decides every file operation — and maps its verdict faithfully through
`auth_decision`: `Deny` is a refusal, `NeedsApproval` stays a requirement and never becomes
permission. A capability that needs a target and names none is refused rather than being
treated as an unrestricted read. `a_denied_read_never_reaches_the_reader` and
`a_create_outside_the_granted_root_is_refused_before_anything_is_written` assert that a
refused operation produces no side effect and leaves the step `Pending`.

**A real workload produces a reviewed artifact.** `crates/rc-core/tests/runtime_workload.rs`
runs a three-step workload — measure the host and the directory, read the file under review,
place the document — and demonstrates the three properties that matter:

- progress is inspectable: the first run stops after two steps at the caller's limit and the
  journal states `measure: completed, inspect: completed, document: pending`;
- it resumes without repeating verified work: the second run performs exactly one operation,
  and the policy authorizer records exactly one decision for it;
- the artifact is reviewed and never replaces: a second attempt at the same name fails with
  the existing file intact, and the inputs are byte-for-byte unchanged.

Every step carries its own typed evidence, and the run's verifier accepts a criterion only
when evidence names it.

Evidence:

```bash
cargo test --locked -p rc-core --lib runtime_tools        # 10 passed
cargo test --locked -p rc-core --test runtime_workload    # 3 passed
cargo test --locked --workspace                           # 2,637 passed, 0 failed, 10 ignored
cargo clippy --locked -p rc-core --all-targets -- -D warnings   # clean
cargo fmt --all --check                                   # clean
```

Not implemented: any UI surface for the workload (progress is inspectable through
`executor::progress` and the journal, not yet through a window), a model-backed planner, and
the wallet and scoped-approval contracts beyond what the policy engine already applies.

## 2026-12-04 — Integration verification for assignment V

Environment: Linux x86_64, Rust/Cargo 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`,
`CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`.

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace` | 2,637 passed, 0 failed, 10 ignored |
| All targets | `cargo test --locked --workspace --all-targets` | 2,615 passed, 0 failed, 10 ignored |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Optimized build | `cargo build --locked --workspace --release` | exit 0 |
| Windows cross check | `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 (7 pre-existing Unix-gated test-helper warnings in `rc-runtime`, none from this change) |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

Live acceptance, re-run after the automatic-start work (opt-in, bounded, synthetic prompt, 96-token cap,
service stopped afterwards): `Stopped` → plan `strata serve --profile …/strata-iq3_s.json --host
127.0.0.1 --port 8080` → **unattended-start contract: approved=automatic, changed=reviewed, manual=asked**
→ started (pid 168656, readiness evidence `qwen3.8-flash-next-iq3_s`) → generation `OK`, 2 completion
tokens, `finish_reason=stop` → `Stopped` after the handle was dropped. 88 s including the cold engine
load, and no process was left behind. The same file also checks the predicate against the real
installation rather than a fixture.
| Windows test link | `cargo test --locked --no-run --target x86_64-pc-windows-gnu -p rc-core` | linked, exit 0 |

The ten ignored tests remain the pre-existing opt-in live-provider and live-SFTP cases. Not
run and not claimed: any native Windows or macOS execution, the opt-in Vulkan snapshot, the
real loopback SFTP round trip, any live or paid provider, and the hosted CI gates.

Disk: 206 GB free at the end, unchanged. `target/` stayed under 18 GB in the standard layout;
no duplicate target directory was created and no `cargo clean` was run.

## 2026-12-06 — Local inference provider lifecycle (owner report; LIS.1–LIS.5)

The owner's report was practical: Strata is configured as a local provider, Strata is not running,
and the application could only say so — a request failed with a transport error and the owner had to
leave the window, find the server's own command and come back. The requested outcome was that
RCommander offers that startup, and performs it when the owner approves.

It is implemented as one **provider-neutral lifecycle mechanism**, not a Strata-shaped exception:
`rc-runtime::local_service`, with Strata and Ollama as rows in one engine table.

| Step | What exists | Where |
| --- | --- | --- |
| LIS.1 | Bounded read-only identification with six states: nothing listening, engine booting, engine ready, a foreign listener, a non-local endpoint, or could not be told. Loopback only; identity requires the engine's own branded answer | `local_service/engines.rs`, `local_service/probes.rs` |
| LIS.2 | A start plan built from the existing catalogue, or a refusal naming what is missing: program resolved on the owner's search path through the existing `system_info::Host`, arguments from the engine's documented command, run configuration from the engine's own listing | `local_service/plan.rs`, `local_service/profiles.rs` |
| LIS.3 | A supervised start: bounded, cancellable readiness loop, the child stopped on timeout, cancel, early exit and drop; a refusal before spawning when the endpoint already answers or answers as something else | `local_service/process.rs` |
| LIS.4 | The reviewed offer in the application: the exact command is shown before anything runs; the Providers view reports the last observed state and offers check / start / stop-own-service; a refused request on a local connection offers the same reviewed start once per session; every start is written to the existing audit chain | `rcommander/src/model/local_service.rs`, `ui/provider_view.rs`, `ui/app.rs`, `model/chat.rs` |
| LIS.5 | Strata's documented `serve --profile … --host … --port …` and Ollama's `serve` with `OLLAMA_HOST`; a third engine would be a table row | `local_service/engines.rs` |

Decisions worth recording, because each replaces a plausible alternative:

- **Nothing starts without a reviewed command.** There is no timer, scheduler, retry or automatic
  start in `rc-runtime::local_service`, and the window has no path from a failed request to a spawned
  process that skips the dialog. Automatic start remains out of scope (plan LIS, PCX.4).
- **A start is only for an endpoint that does not answer.** `launch` identifies first and refuses
  `AlreadyRunning` or `Foreign` *before* spawning, so a start never fights a service for a port and
  never restarts one that works.
- **Only loopback.** A LAN or public endpoint is `Remote`; it is not dialled by the identification and
  has no plan at all.
- **The supervisor owns only what it started.** `Supervised::drop` stops its own child, and there is
  no adoption path. The application stops its service on exit and offers "Stop the started service" in
  the view; a service the owner started is never touched.
- **A probe that could not decide is not "not running".** `Unknown` is a distinct state, so a proxy or
  policy failure cannot masquerade as a stopped engine and invite a start.
- **The view does not probe.** The Providers view draws the last explicit observation; opening it
  still sends no request anywhere.

### Fixture evidence (all offline, no socket, no process except where marked)

| Check | Count |
| --- | --- |
| `cargo test --locked -p rc-runtime --lib local_service` | 30 passed, 0 failed |
| `cargo test --locked -p rcommander --lib model::local_service` | 9 passed, 0 failed |
| `cargo test --locked -p rcommander --lib ui::provider_view` | 7 passed, 0 failed |
| `cargo test --locked -p rcommander --lib model::chat::tests::only_a_refused` | 1 passed |
| `cargo test --locked -p rc-i18n --lib` | 68 passed (EN/CS/AR key and placeholder parity) |
| `cargo test --locked -p rcommander --test i18n_keys` | 5 passed |
| `cargo test --locked -p rcommander --test ui_smoke` | 111 passed, 1 ignored (the screenshot case) |

The headless UI case (`the_providers_view_draws_a_local_engines_lifecycle`) drives the real window with
`egui_kittest`: a connection nobody has checked claims nothing, a recorded `Stopped` observation draws
the state and the check/start controls, no stop control exists for a service this application did not
start, clicking check starts a real lifecycle job without blocking the frame, and a hosted connection
carries no lifecycle at all.

The fixtures cover: refusal, timeout, error status, a foreign OpenAI-compatible answer, a booting
engine, a ready engine, a remote endpoint that is never dialled (asserted by an empty request log),
bounded provider evidence, the exact Strata and Ollama plans, an IPv6 loopback, an owner-named run
configuration that is not installed, an ambiguous installation, a missing program, a hosted kind, an
HTTPS endpoint, a start that times out (child reaped), a child that exits (status reported), a ready
service whose pid is gone after `drop`, a cancel that spawns nothing, `AlreadyRunning` and `Foreign`
refusals before spawning, a failing listing, and the once-per-session offer. Process-spawning tests are
Unix-only and compiled out on Windows rather than pretended.

### Live acceptance on the owner's machine

Bounded, opt-in (`RCOMMANDER_LIVE_LOCAL_START=1`), synthetic prompt, 96-token cap, and the service
stopped at the end. Commands: `cargo test --locked -p rc-runtime --test local_service_live -- --ignored --nocapture`.

| Engine | Observed |
| --- | --- |
| Strata 0.2.23 (CLI `/home/sa-admin/.local/bin/strata`, models present) | Before: `Stopped`. Plan: `/home/sa-admin/.local/bin/strata serve --profile /home/sa-admin/.local/share/strata/install/strata-iq3_s.json --host 127.0.0.1 --port 8080`. Started: pid 36047, readiness evidence `qwen3.8-flash-next-iq3_s`. Inference over the ordinary adapter: content `OK`, 2 completion tokens, `finish_reason=stop`. After `stop`: `Stopped`. Total 78 s including the cold engine load. |
| Ollama 0.40.16 (already running on 11434) | Before: `Ready { evidence: "0.40.16" }` from both documented identity reads. Plan: `/usr/local/bin/ollama serve (OLLAMA_HOST=127.0.0.1:11434)`. No start was performed: `the service was already running, so nothing was started`. |

Two further live facts, recorded because they are evidence about the mechanism rather than about the
engines:

- The ambiguity refusal fires against the real installation: with three installed run configurations
  and no model named on the connection, `start_plan` refuses with
  `strata has several run configurations (…) and the connection's model matches none` and starts
  nothing. The live test only proceeds because it stands in for the owner's catalogue and says which
  model it named.
- A start that the engine itself refuses is reported with the engine's own words. Under this
  workspace-only sandbox the child exited with `strata: local file operation failed: Strata could not
  use /home/sa-admin/.local/state/strata/runtime/.activity.lock: Read-only file system (OSError)`, and
  the mechanism reported exactly that as `Exited { status: 6, evidence }` with no service left behind.

### Gates at this revision

Environment: Linux x86_64, Rust/Cargo 1.97.1, isolated `RCOMMANDER_CONFIG_DIR`,
`CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=0`, `CARGO_PROFILE_TEST_DEBUG=0`.

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace` | 3,023 passed, 0 failed, 15 ignored |
| All targets | `cargo test --locked --workspace --all-targets` | 3,000 passed, 0 failed, 15 ignored |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 (11 pre-existing warnings, none in the new files) |

The 15 ignored tests are the opt-in live checks (seven Strata adapter, one live GitHub, one loopback
SFTP, one UI snapshot, two Codex app-server) plus the new local-service acceptance. Not run and not
claimed here: the other ignored checks, native Windows or macOS execution, the hosted CI gates, and any
paid provider.

### Not implemented, and not implied

Stopping or restarting a service the owner started; automatic start from routing, capacity or an
unattended workload; installing or updating an engine or a model; model download; GPU or memory
admission for the engine that was started; PCX.3's full autodetection across nonstandard ports; and
persisting a per-connection program or run-configuration override. The last is the obvious next slice:
`StartOptions` already accepts both, so that work changes storage and the settings page rather than
the lifecycle contract.

## 2026-12-06 — Automatic locality, persistent startup and authorized unattended start (39.9, LIS.6–LIS.10)

Continuation of the verified lifecycle, on the reconciled branch (`2f274ce` + the five LIS.1–LIS.5
commits). The owner approved the existing ownership rule and asked for four things: complete persistent
provider configuration, authorized on-demand startup, a repaired locality/disclosure indicator, and
automatic locality detection instead of mandatory manual classification.

### The reported defect: root cause

The owner was told a request used a **remote model** with **data sharing permitted** while the configured
provider was local Strata. It was one overloaded field, not a presentation slip:

- `observe()` stored every discovered model with `local = false`, and `resolve()` computed
  `local = model.local && !carries_cloud_marker(...)`. So a genuinely local engine was a remote model
  until the owner found the checkbox in **Options → Models and routing**.
- `ai_diagnostics` then counted `model.enabled && !model.local` as *"Enabled remote models"* and reported
  that count beside the global permission setting — which reads exactly as "this request is shared
  remotely".
- `admission`, `routing`, `provider_fit`, `model_verification` and the quick setup all read the same flag,
  so the wrong claim also *behaved* wrong: the local model needed remote permission to be used, was
  excluded from the on-device fallback, and its private-data path was evaluated against the wrong binding.

Affected paths: `rc-core/src/{providers,admission,routing,provider_fit,model_catalog,ai_configuration}.rs`,
`rc-runtime/src/{ai_diagnostics,ai_setup,model_verification,provider_view}.rs`,
`rcommander/src/{model/chat,model/chat/remote,model/chat/generation,model/routing,ui/dialogs,ui/provider_view,ui/chat_window}.rs`.

### The correction (39.9)

`rc-core::locality` derives one of **four** states from evidence, strongest first: hosted provider kind →
the provider's cloud model marker → what the provider said about its own weights → the endpoint's network
position → otherwise an explicit **Unknown**. The states are `on_device`, `local_network`, `remote` and
`unknown`, because a provider down the corridor is neither on this computer nor a cloud service.

Rules enforced, each with a fixture:

- A hosted kind is remote whatever address reaches it (including a loopback tunnel).
- Both documented cloud model conventions (`…-cloud`, `…:cloud`) are remote even through a local server.
- A loopback socket alone is not proof: a loopback endpoint whose provider reports that its weights are
  elsewhere is **Unknown**, not remote and not local.
- A private address is `local_network` and is never `on_device`, so a policy that requires processing
  here cannot be satisfied by a machine on the same network.
- A bare host name is not an address: it stays `unknown` rather than being called remote.
- A stopped provider stays a configured local provider; nothing turns it into a remote one.
- The stored `local` flag is legacy information: `true` is honoured as an owner statement, `false` means
  *no statement*. `ModelProfile.locality_override` may restrict freely but can only assert on-device
  inference where the endpoint is on this computer.

One behaviour change is deliberate and security-relevant: **an unverified destination now requires the
existing authorization** (`requires_remote_authorization` = not established on-device), because the absence
of evidence that data stays here is exactly when it must not travel silently. Unknown is still never
*described* as remote.

The strong protection is untouched: private content still requires **verified local weights** at request
time (`loopback && local_weights`), and a reviewed remote send now marks the *binding*
(`ResolvedModel::as_reviewed_remote`) instead of rewriting the catalogue. Making that round trip honest
exposed a real defect: it compared resolution *provenance* rather than identity and decision, so
re-resolving the same model read as a changed provider. It now compares `same_binding`.

Presentation: the Models page no longer offers a local/remote checkbox — it states the derived answer and
explains it on hover. The Providers view shows the same with its reason, and the chat status line names
where the **answering** model runs (after routing, handover or fallback), with the explanation and the
source behind it. EN/CS/AR carry all four states plus "Inference runs on this computer" and "Request data
is not sent to a remote inference provider".

### Persistent configuration and authorized unattended start (LIS.6–LIS.8)

- `rc_core::providers::StartupConfig` is stored on the connection: program, run configuration, extra
  arguments (appended after the engine's own, so they refine rather than replace required flags), the
  automatic choice, the exact approved command and when it was approved. `StartOptions` is derived from
  the connection, so a caller cannot start an engine with defaults the owner already replaced.
- Approving the reviewed dialog is the only place the configuration is written. The dialog gained a
  second, explicit choice — *start automatically* — because approving a command and being allowed to
  repeat it are two decisions. Every review resets it.
- `start_configured_service` derives the plan and starts **only when the derived command equals the
  approved one**; otherwise the ordinary reviewed dialog returns. A start is never triggered by
  application startup, opening a view, or an unused catalogue entry.
- The waiting request is kept as `PendingRestart` (text and whether the turn carried local evidence) and
  runs **once** after readiness, through the ordinary send path — so it is re-admitted, re-reserved and
  re-reviewed rather than replayed. A failed start drops it. Resuming is idempotent.
- Session-long availability and the manual stop are unchanged; the runtime exit still stops only the
  provider it started.

### LIS.9 — operating-system services: investigated, not implemented

Read-only investigation on this machine: **Ollama is registered as a system service**
(`ollama.service`, loaded, active, running); Strata is not, and the owner prefers it as an ordinary
application. Managing a system unit needs `systemctl start/stop` under root or a polkit prompt, and a
correct restore-state implementation would have to detect ownership, ask for elevation, record the prior
activation state and restore it — which a portable application cannot promise and which the assignment
forbids performing implicitly. **Decision: this build reports and reuses a service-hosted provider and
never creates, installs, enables, disables, starts, stops or reconfigures one.** The standalone mechanism
is unchanged, which is what the assignment asks for when service management would need a substantial new
implementation. LIS.10 (restoring a stopped service's activation state) is recorded as planned, not
implemented.

### Evidence

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace` | **3,043 passed, 0 failed, 15 ignored** |
| All targets | `cargo test --locked --workspace --all-targets` | **3,020 passed, 0 failed, 15 ignored** |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 (7 pre-existing Unix-gated test-helper warnings in `rc-runtime`, none from this change) |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

Live acceptance, re-run after the automatic-start work (opt-in, bounded, synthetic prompt, 96-token cap,
service stopped afterwards): `Stopped` → plan `strata serve --profile …/strata-iq3_s.json --host
127.0.0.1 --port 8080` → **unattended-start contract: approved=automatic, changed=reviewed, manual=asked**
→ started (pid 168656, readiness evidence `qwen3.8-flash-next-iq3_s`) → generation `OK`, 2 completion
tokens, `finish_reason=stop` → `Stopped` after the handle was dropped. 88 s including the cold engine
load, and no process was left behind. The same file also checks the predicate against the real
installation rather than a fixture.

New deterministic tests (all offline, no socket, no process except where noted):

- `rc-core`: 8 resolver fixtures (`locality::tests`) — local engine on loopback without any manual
  classification, hosted kind at loopback, both cloud conventions, verified vs "weights elsewhere",
  private networks and IPv6, public vs unresolved name, owner statement restrict-not-widen, IPv4-mapped
  addresses.
- `rc-runtime`: `ai_diagnostics::tests` — a discovered local Strata model is never counted as an enabled
  remote model **under both global-permission states** (the reported message), plus hosted, cloud and
  unverified models counted by what they are; 31 lifecycle fixtures incl. a persisted configuration used
  without being passed again, and an installed-program refusal instead of a silent fallback.
- `rcommander`: 15 lifecycle fixtures incl. the dismissed-review regression, and 6 automatic-start
  fixtures (Unix-only, because they spawn a fixture program): approved-and-unchanged starts without a
  dialog; a changed configuration is reviewed again; an approval that forbids automatic startup still
  asks; approving stores command and choice together; nothing starts because the application started;
  the waiting question resumes once and is never replayed.
- `rc-core/tests/ai_migration.rs` still proves a legacy profile migrates without a handwritten flag and
  that remote, ambiguous and disabled legacy bindings are left alone.

Deliberate fixture changes, recorded so they are not mistaken for weakened tests: fixtures that
simulated "a remote model" by clearing a flag beside a loopback endpoint now either use a hosted kind or
state `locality_override: Some(Remote)`, because the old construction no longer means what it meant.

### Known limitations

- The automatic-start *decision* is now checked live against the real installation (approved / changed /
  manual), but the full application path — a prompt typed in the window, refused, the engine started
  unattended and the prompt resumed — is covered by fixtures, not yet by a recorded GUI session.
- Windows is cross-checked only; the automatic-start fixtures and the lifecycle process fixtures are
  Unix-only by design.
- Phase 42–44 stay untouched.

## 2026-12-06 — Model Library and automatic assignment: the contract, the review, the roadmap

Continuation on `development/saturday-workspace-followup` from `5ed58906`. The owner approved the
delivered locality and provider-lifecycle work, confirmed that Strata and Ollama both run as ordinary
user-owned processes (so operating-system service management is not a priority), and asked for four
things: the two locality details a source review named, the Model Library management view, an explicit
automatic model assignment with review, and a recorded provider-neutrality policy plus a benchmark and
tuning roadmap.

### Quality gates on the starting revision, and the regression they found

Both runs the coordinator left open were checked at `5ed58906`.

| Run | Conclusion |
| --- | --- |
| 47641576565 — Quality gates | **failure** at `Linux workspace` → *Test the workspace*; the Windows authentication guard and the Windows test build succeeded, the two opt-in jobs were skipped by design |
| 47641601111 — Windows portable test build | **success** (Windows x64 compiled and the artifact uploaded) |

The three failures were `model::local_service::automatic_tests` and they appeared only on the runner,
not on the machine the fixtures were written on. Reproduced locally by running the test binary with an
empty `PATH`. Two defects behind one symptom:

- **A fixture defect.** Three fixtures derived a start plan from a connection with *no* startup
  configuration, so the plan asked the ambient search path for `ollama`. They passed only where the
  engine happened to be installed.
- **A product defect, which is the one that matters.** `offer_service_start` built its plan from
  `StartOptions::default()` instead of from the connection, so the review an owner sees after a failed
  request ignored the program, run configuration and arguments stored on that connection. Since
  approving a review *stores* what was reviewed, answering that dialog would have replaced the owner's
  configuration with the defaults of whichever engine was installed. It now derives the plan through
  `local_service::start_plan` from the connection itself — the same entry point the unattended path
  uses. Approving also blanked the owner's extra arguments, which both dropped their choice and made
  every later derivation differ from the approved command, so such an owner could never start
  unattended; the configuration the plan was derived from is now preserved.

Fixtures no longer reach the ambient search path. New tests: the review offers the configured program;
a configured program is planned without the engine on the search path; approval keeps the arguments and
authorises that exact command later (which is the unattended-start guarantee, stated as a test).

### The two locality details from the source review

- **A positive legacy statement can no longer override verified runtime evidence.**
  `rc_core::locality::classify` decided an owner statement *before* what the provider reported about its
  own weights, so a stored `local: true` (or an explicit `locality_override`) could turn a provider that
  says "my weights are elsewhere" into on-device inference — the direction that releases private
  content. The order is now: hosted kind → cloud marker → an owner's **restriction** → the provider's
  verified answer → an owner's **positive** statement → network position. Restricting still always wins;
  a positive assertion is honoured only where the endpoint is on this computer *and* nothing observed
  contradicted it.
- **Configuration-derived and runtime-confirmed locality are distinguishable, and current evidence is
  used without a network request.** `ModelProfile` gained `runtime_locality` — what the provider said
  about its own weights, when it said it, and *which endpoint said it*. `providers::resolve` and
  `providers::model_locality` pass it into the classification, `Freshness` reports
  `Observed { at }` versus `NeverObserved`, and `Freshness::was_observed` lets a view say "the provider
  confirmed this" rather than "this follows from your configuration". An observation about a different
  endpoint is not evidence about this one, so a moved endpoint falls back to configuration instead of
  inheriting a stale claim. The one write path is `providers::record_runtime_locality`; the application
  calls it after a successful model test, whose result now carries the provider's own answer
  (`VerifiedReply::locality_evidence`). A settings view therefore reads the current answer and asks
  nothing.

### Automatic model assignment (39.10)

`rc_core::model_assignment` is the headless `Select automatically` contract. It reuses the existing
contracts rather than a second engine: [`provider_fit`] decides the shared eligibility rules
(disabled, privacy, capability, reachability, quota, context, price), `admission` and `routing` keep
their own decisions, `generation` supplies the reasoning contract, hardware discovery and the ledger
supply facts, and the *result* is ordinary `RoutingPreference` routes keyed by the responsibility's own
task identifier — the store that already existed.

- Eleven responsibilities, each with its own hard requirement: planning/architecture, complex
  reasoning, programming, code review, testing/diagnosis, document and file analysis, summarization,
  classification, simple routine operations, translation, images and other media.
- **Eligibility before preference.** Seven additions the shared evaluation cannot know: whether
  inference is on this computer when the material says it must be, whether the engine can be started at
  all, whether the answer has anywhere to go (`max_output_tokens`), and whether the model fits the
  measured memory. A high score never revives an excluded candidate — each case is a test.
- **Evidence with its uncertainty.** Suitability weighs verified task-specific quality (benchmark or
  practical, and which), confirmed versus merely declared capability, room for the work, measured rate,
  configured price, locality, documented reasoning support, owner specialty labels, measured
  consistency, and the costs of a cold start. Missing facts are reported as `Uncertainty` and never
  scored as zero or as fine. Headroom is deliberately capped: a window eight times larger than the work
  needs is not eight times better, which keeps the largest model from winning every short task.
- **A generation configuration, not only a model**: the reasoning level is proposed only from what the
  provider documents (highest documented effort for planning, `Off` for routine work where the provider
  supports it), together with a working context and an answer budget.
- **Modest hardware works**: one 4k-context model covers what it genuinely can, and the responsibilities
  it cannot serve are reported with the reason (its own context is too small) rather than silently
  dropped or filled with a model that would fail mid-answer.
- **Owner control**: the proposal is data; `propose` cannot write. `Selection`/`Assignment` carry the
  reasons and the ordered alternatives. Locks are the existing `RoutingPreference.locked`, honoured as
  input — a locked binding is kept even if it is no longer eligible, and the reason is stated. Locked
  routes also gained an optional `reasoning` setting so a confirmed proposal and a hand-edited route
  remain the same kind of record.

### The reviewed Routing action

`Select automatically…` sits beside the routes on the Models and Routes page and opens a review window
(`ui/assignment_review.rs`, drawn from `app.rs`): every responsibility with its proposed binding, its
reference-level reasons, a disclosure for the detailed evidence, its unknowns, its generation
configuration and its eligible alternatives; each row can be ticked or moved to another eligible model,
a locked row is shown and cannot be edited, and unassigned responsibilities state why nothing qualifies.
Confirming writes only the ticked rows through the same validating route setters the page uses by hand.
Cancelling — or closing the window — writes nothing at all. The routes list shows a responsibility's
ordinary words ("Programming") with the stored identifier on hover.

### Provider neutrality and the roadmap

`Docs/ProviderNeutrality.md` records the standing policy (owner direction, 2026-12-06): users may choose
any supported provider, every provider receives equivalent integration quality, recommendations rest on
stated evidence, suitability, cost and productivity and are revisable, no provider receives an
artificial ranking bonus from its name, and a commercial relationship must never determine a technical
recommendation. It also records the current recommendation and splits its basis honestly: sustained
practical experience (not a benchmark) plus the provider's own documentation, read 2026-12-06 —
`deepseek-flash` and `deepseek-v4-pro`, 1M context, thinking and non-thinking modes, vision on Flash
only, peak/off-peak pricing, and the retirement of `deepseek-chat`/`deepseek-reasoner` after
24 July 2026. No benchmark score is claimed, because none exists yet, and prices are deliberately not
stored as routing inputs. `ImplementationPlan.md` records 39.10, 39.11 and the new **Phase 45** (RC Model
Benchmark, model identity and reproducibility, the optional community catalogue, RC Model Tuning over
providers' own native calibration, community tuning profiles), cross-referenced to Phases 38, 39 and 43.

### Evidence

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace -j 16` | **3,070 passed, 0 failed, 15 ignored** |
| All targets | `cargo test --locked --workspace --all-targets -j 16` | **3,047 passed, 0 failed, 15 ignored** |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 (7 pre-existing Unix-gated test-helper warnings in `rc-runtime`, none from this change) |
| Release build | `cargo build --locked --workspace --release` | exit 0 |
| Ambient-path reproduction | the lifecycle test binary under `env -i PATH=<empty>` | 18 passed before the fix reproduced 3 failures; 18 passed after |

New deterministic tests: 3 in `rc-core::locality` (positive statement versus verified contradiction;
configuration versus confirmation distinguishable; an observation of another endpoint is not evidence
about this one), 1 in `rc-core::providers` (a recorded observation is used, contradicts legacy, retires
on a moved endpoint, and refuses an unknown binding), 2 in `rcommander::model::ai` (a successful test
records what the provider said, with the dialled endpoint; a model outside the catalogue records
nothing), 3 in `rcommander::model::local_service` (above), 12 in `rc-core/tests/model_assignment.rs`
covering every case the assignment names, 4 in `rcommander/tests/assignment_review.rs` (every stable
code has words in EN/CS/AR; only reviewed rows are written; a lock is not overwritten; a discarded
proposal changes nothing; a row can be moved to an alternative), and 2 headless `kittest` UI tests in
`rcommander/tests/ui_smoke.rs` that drive the real review window: it draws its rows and controls, opening
it writes no route, confirming writes exactly the reviewed routes, and closing it without confirming
leaves the catalogue byte-identical.

### Hosted verification of this slice

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47650151454` | `69ef023` | **success** — Windows authentication guard, Windows test build (downloadable artifact) and Linux workspace all green; the two opt-in jobs (*Headless UI snapshots*, *Real SFTP*) skipped by design |
| Windows portable test build `47650154386` | `69ef023` | **success** |

Earlier runs are recorded for the record rather than as evidence: `47641576565` (the failure this
assignment opened with), `47648215229` (the first run of this slice, which the intermittent above
spoiled), and `47646742283`/`47648217983`, cancelled by the workflow's own `cancel-in-progress`
concurrency group and superseded by the run above.

### An intermittent the hosted gate found, fixed at its cause

The first hosted run on this slice failed `rc-runtime`'s
`local_service::tests::a_failing_listing_is_a_reason_and_never_an_empty_success` with *"Text file busy
(os error 26)"*. That is not a product failure: the fixture writes an executable script and immediately
runs it, and when another thread forks in that instant the child inherits the still-open descriptor, so
`execve` refuses a file that is open for writing. The two fixtures that run a script they just wrote now
retry only that refusal, boundedly, against the same file; a genuine "cannot be run" reason still fails,
and no assertion changed. Five consecutive runs at 16 threads pass. It is the same class of defect as the
ambient-search-path fixtures fixed at the top of this section: a test that depends on a machine's
transient state is not evidence.

### Hosted verification of this slice

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47669113208` | `8d36a78` | **success** — Windows authentication guard, Windows test build (downloadable artifact) and Linux workspace all green; the two opt-in jobs skipped by design |
| Windows portable test build `47669116261` | `8d36a78` | **success** |

### Hosted verification of this slice

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47686623329` | `862ed5d` | **success** — Windows authentication guard, Windows test build (downloadable artifact) and Linux workspace all green; the two opt-in jobs skipped by design |
| Windows portable test build `47686625864` | `862ed5d` | **success** |

### Not done, and not claimed

- **The Model Library management view (39.3–39.5) is not implemented.** The distinctions the owner asked
  for — available, enabled, installed local, downloadable, configured but unavailable, verified versus
  declared versus unknown capability, measured performance, estimated resource requirements, and
  capability-driven actions — exist in the underlying facts (the assignment contract already separates
  verified from declared capability, measured from unknown, and estimated from absent) but there is no
  Model Library surface yet. The Providers view and the Models and Routes page remain the only places
  those facts are shown. This is the next slice and it needs: a headless `rc_runtime::model_library`
  view model, a `ui/model_library_view.rs` reusing the embedded-left/embedded-right/detached pattern,
  and the narrow-layout, keyboard, high-contrast and RTL tests 39.3 requires.
- **The review window is covered by headless `kittest` interaction tests, not by a recorded GUI session
  and not by the opt-in snapshot job** (that job also failed in the run before this one, see above). No
  Model Library evidence exists at all, because the view does not exist yet.
- Ollama model installation, removal, storage location and catalog discovery (39.4) are untouched.
- No live provider request was made. The DeepSeek facts in `Docs/ProviderNeutrality.md` are the
  provider's published documentation, read on 2026-12-06, not a measured result.
- Phase 45 is recorded, not implemented: no benchmark, catalogue, calibration orchestration or tuning
  profile exists.

## 2026-12-06 — The Model Library, and progressive disclosure as a project rule (39.3–39.5)

Continuation on `development/saturday-workspace-followup` from `fcd0238` / verified production revision
`69ef023`. The owner accepted the locality, startup and automatic-assignment work and asked for the one
surface that assignment recorded as unfinished: the Model Library management view, with progressive
disclosure recorded as a project-wide UX principle and the RCHarness workspace direction documented.

### The headless contract (39.3)

`rc_runtime::model_library` decides everything before anything is drawn, so all three hosts render the
same rows. One row per catalogue model, carrying the answers an ordinary owner needs:

| Distinction the owner asked for | How it is derived |
| --- | --- |
| Installed / configured / downloadable | `Origin`: the provider listed it (`observed` metadata exists), or the owner configured it and nobody confirmed it, or it would be downloadable — which is **unreachable while no installation adapter exists**, and a fixture pins that omission |
| Available hosted models | the same rows, with `Availability::NeedsCredential` when no credential is stored for the connection's *slot* |
| Enabled / disabled | `enabled` on the model and on its connection, kept as two distinct states (`ModelDisabled` / `ProviderDisabled`) |
| Configured but currently unavailable | `NeedsCredential`, `ProviderForeign`, `OverMemory`, `NotInstallable`, `Unknown` — each with its own repair |
| Authorized startable local providers | `StartableAuthorized` (ready) versus `StartableWithReview` (needs a start) from the stored `StartupConfig` and the last lifecycle observation |
| Verified / declared / unknown capabilities | `CapabilityState`, from the provider's advertisement versus the owner's declaration, plus an explicit list of capabilities nobody established |
| Configured versus runtime-confirmed locality | the shared `LocalityEvidence` plus `confirmed` from `Freshness::was_observed()`, and the source as a translated fact |
| Measured performance versus estimates | `PerformanceFact::Measured`/`Unknown` (nothing measures speed yet, and **no speed is estimated**), and a memory `NeedEstimate` labelled with its basis |
| Context and generation capabilities | configured, provider-reported, effective and output limits, plus reasoning evidence |
| Hardware suitability | `rc_core::hardware` memory facts and a `Fit` verdict against the estimate |

Four rules hold the data together: eligibility and "good for" come from `model_assignment::eligibility`
(the contract the automatic assignment already uses, so the two cannot disagree); only implemented
operations are announced, from a single `operations(kind)` table; a missing fact is reported instead of
computed; and the whole build reads settings, one memory figure and a map of already-observed service
states — no request, no process, no download, no cost.

`rc_core::hardware` is new and deliberately small: available and installed memory read once
(`/proc/meminfo`, `GlobalMemoryStatusEx` through the `windows-sys` version already in the dependency
graph), an unsupported platform reporting *why* instead of a constant, and a resource estimate that adds
a stated allowance to the provider's own size report. A `Meminfo` struct with named fields replaced a
tuple after that tuple's two numbers were swapped once — caught by the fixture rather than by a user
seeing installed memory presented as available.

### The view (39.3)

`ui/model_library_view.rs` draws one body for the three hosts: the embedded left panel, the embedded right
panel and its own window, registered through the same surface lifecycle, focus handling and menu
commands (`cm_LibraryPane`, `cm_LibraryWindow`, `cm_LibraryFiles`) as the Providers and Capacity views.
Progressive disclosure is the drawing rule: the summary line and each row's name, locality, readiness and
"good for" purposes are the ordinary view; the technical evidence — provider and catalogue ids, context
breakdown, capability confidence, resource estimate with its basis, listing time, parameter count and
which provider operations exist — appears behind one checkbox and is remembered. Every unavailable row
names its reason *and* its repair. Rows carry only the actions this build implements: switch on/off, use
for chat (which writes the existing `chat` route through the validating setter), discover, the reviewed
start, open Providers, and the existing automatic-assignment review.

### Progressive disclosure as a project rule

Recorded as Working rule 3 in `ImplementationPlan.md`, applying to the whole project rather than to this
view: simple tasks stay simple, advanced functionality stays discoverable, no mandatory technical
configuration where automatic detection can answer the question, advanced features available from the
beginning, and the three communication profiles changing explanation rather than capability. The
RCHarness workspace direction is recorded as 43.11 — chat, trajectory, tasks, resources and
workspaces/sessions as coordinated views over one running project, with the honesty rules for each
(exposed reasoning summaries only, estimates distinguished from measurements, one journal, no second
execution system) and contextual suggestions that are optional, dismissible and non-repetitive.

### Evidence

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace -j 16` | **3,099 passed, 0 failed, 15 ignored** (3,070 before this slice, so the previous suite is preserved and 29 tests were added) |
| All targets | `cargo test --locked --workspace --all-targets -j 16` | **3,076 passed, 0 failed, 15 ignored** |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0, including the `windows-sys` memory reader |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

New deterministic tests: 6 in `rc_core::hardware` (two figures never confused, an old kernel reporting a
total and no guess, a malformed report not becoming zero, an estimate whose inputs shrink its claim, an
unsupported platform's stated reason, and a bounded real read); 10 in `rc_runtime::model_library` (empty
catalogue, installed local model, declared/unknown capabilities, the four unusable states with a repair
each, authorized versus unapproved start, a model larger than the machine, the installation omission,
pure filtering and sorting, and the summary counting every row once); 8 in
`rcommander/tests/model_library_view.rs` (every stable code translated in EN/CS/AR, both panels and the
window, surface exclusivity, opening starts nothing, the enable/disable setter, chat-route writing, view
state not being configuration, and the credential repair); 5 `kittest` UI fixtures in
`rcommander/tests/ui_smoke.rs` (all three hosts drawn, filter/switch/use-for-chat through the widgets,
keyboard and narrow panel, Czech and Arabic with the pack's direction, and a shipped high-contrast theme).

### Hosted verification of this slice

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47657646684` | `6d061ae` | **success** — Windows authentication guard, Windows test build (downloadable artifact) and Linux workspace all green; the two opt-in jobs skipped by design |
| Windows portable test build `47657648945` | `6d061ae` | **success** |

Superseded runs, recorded rather than hidden: `47655463821` failed the Linux workspace on the
Arabic-glyph fixture described below (its Windows build succeeded), and the wider font-coverage finding
it exposed is a limitation rather than a defect, as recorded there.

### What the first hosted run of this slice found

The Linux workspace job failed one fixture: drawing the Arabic heading panicked with *"No glyph for ف
(U+0641) in Proportional"*. Two facts came out of it, one about the test and one about the application.

- **The test was asserting the runner's font coverage, not the layout.** `egui_kittest` deliberately
  panics on a character no installed font can draw, which is the right default here — a missing *icon*
  glyph is a defect a snapshot makes easy to miss. Arabic coverage is environmental, so the Arabic
  fixture now opts into tofu (`allow_missing_glyphs`) and asserts what it actually cares about: the pack
  that loaded, the direction it declares, the translated heading reaching the widget and the row still
  drawn. Czech keeps the strict policy.
- **The application does not crash for a real user.** `epaint`'s default policy is tofu, not panic; the
  panic came from the test harness. But the finding is worth recording: the Arabic fallback chooses an
  installed face by family name from a bounded list, and the runner had one that *looked* Arabic-capable
  (DejaVu Sans) without covering the script, so Arabic text there draws as boxes. Verifying a face's
  actual coverage needs a character-map parser in production code, which this slice does not add; the
  limitation is recorded here rather than papered over.

The Windows portable build of the same revision succeeded.

### Not done in this slice

**The native model-management slice of 39.4 is inspected and recorded, not implemented.** What exists: the
documented listing (`GET /api/tags` through `Provider::list_models`) and the catalogue write
(`providers::observe`), surfaced by discovery. What is missing: installation (`POST /api/pull` with
progress, cancellation, disk-space headroom and post-install verification), removal, and model-storage
location. The transport is ready for the first of these — `rc_network::http::post_json_stream` plus
`StreamControl` already carry cancellation and the egress policy — so the adapter is bounded work; the
larger half is the reviewed download dialog with progress and cancel, which must not ship half-wired.
This is the next slice, and `Operations::install`/`remove` stay `false` until it exists, which is why the
view offers no download or removal control.

## 2026-12-06 — Native model management: installation, and the Arabic fallback (39.4)

Continuation on `development/saturday-workspace-followup` from `542df63` / verified production revision
`6d061ae`. The delivered Model Library was accepted; this slice implements the native management
operation the previous handoff recorded as unfinished — installation — plus the Arabic font correction
the hosted gate exposed.

### What was investigated, and against what

| Question | Evidence |
| --- | --- |
| Which engine is installed? | `ollama version 0.40.21` at `/usr/local/bin/ollama`, serving on loopback |
| Does it document a pull interface? | Yes: `POST /api/pull` with `model` (required), `insecure`, `stream` (default true), answering 200 with pull status updates — [official API reference](https://docs.ollama.com/api/pull) |
| Is there a programmatic catalogue? | **No documented one.** The catalogue page (`ollama.com/search`) is a web page; the FAQ documents `OLLAMA_MODELS` for the store. No scraper is used, and a hand-kept list is not presented as complete. |
| What does the installed engine actually send? | Probing read-only and with an identifier that cannot resolve: `{"error":"invalid model name"}` for an invalid name, and `{"status":"pulling manifest"}` followed by `{"error":"pull model manifest: file does not exist"}` for a missing model. `/api/version` answers `{"version":"0.40.21"}`, `/api/tags` lists the installed model with `size`, `digest`, `details.parameter_size` and `details.quantization_level`. |
| Are the layer-progress field names observed? | **No, and that is stated rather than implied.** Observing `{"status":"pulling <digest>","total":…,"completed":…}` needs a real download, which this assignment forbids without the owner's authorization. The parser follows the documented shape and tolerates anything else. |

### The capability contract (39.4 §1)

`ProviderKind::model_management()` is the single declaration of what each provider kind can do:
Ollama lists, installs and names a store; Strata and both hosted kinds list only; **removal and update
are declared false for every kind** even though Ollama documents them, because this build does not
implement them. `rc_llm::Provider` carries the same declaration plus `pull_model` (defaulting to "not
implemented"), and the Model Library reads the same contract, so a fixture can — and does — assert the
view and the installer agree. A hosted or remote engine offers no installation control at all.

### The installation vertical (39.4 §2)

- **Review before anything.** Provider, exact identifier, store location when this build can honestly
  name it (the documented default, marked defaulted), the provider-reported size, free space on that
  volume, the memory estimate, and an explicit list of what is unknown. Built from the catalogue and one
  disk reading, so opening it performs no network operation.
- **Progress that is measured.** A percentage only when a total was announced; a transfer rate only from
  measured bytes over measured time; remaining time only when both exist; the provider's own step in its
  own words. Aggregation is per digest, so a repeated frame replaces a layer instead of double-counting it.
- **Cancellation that deletes nothing.** The transport closes the connection; the provider keeps what it
  stored, shared layers included. The window says so.
- **Verification, not a status code.** The provider's listing is asked afterwards and the exact model
  looked for with the kind's tag semantics. A finished transfer whose model is missing is
  `Unverified` — no catalogue entry, an error to the owner.
- **A catalogue entry, not a duplicate.** A verified installation goes through the same discovery the
  provider page runs: it arrives switched off, and a second discovery does not add it again.
- **No automatic activation.** The bounded model test is offered in the review (on by default) and runs
  only if it was left on; nothing is selected for chat or routing.
- **An audit trail.** Approval and outcome are recorded as separate verdicts, so an approved action that
  then failed is distinguishable from one never run.

Storage (§5) is honest rather than complete: configured/default location, free space and the download
headroom are reported where the engine is on this machine; for a remote engine the review refuses,
because its store and disk are not this build's to inspect. Migration is **not** implemented and is
recorded as a bounded continuation.

### Arabic fallback (§7)

The gate's finding was real: the fallback was chosen by family name, the face did not cover the script,
and Arabic drew as boxes. `rc_core::font` now reads the font's own character map (sfnt `cmap` formats 4
and 12, full-Unicode subtable preferred, ranges merged, bounded bytes per file) and answers
`covers_arabic`. The selection asks that question of every candidate — dedicated families first, then
names that hint Arabic, then anything installed, all bounded — and the application reports in its font
problems when nothing installed can draw the interface. Fixtures write synthetic sfnt containers, so the
rule is tested without depending on a machine's fonts; a face named `NotoSansArabic` that covers only the
letters is rejected, and so is a Latin-only `DejaVu Sans`. Bundling a redistributable face stays a
recorded option: Noto Sans Arabic is OFL-1.1 and could be shipped with its licence, but adding a binary
asset to the tree is the owner's decision, not this slice's.

### Evidence

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace -j 16` | **3,136 passed, 0 failed, 15 ignored** (3,099 preserved, 37 added) |
| All targets | `cargo test --locked --workspace --all-targets -j 16` | **3,113 passed, 0 failed, 15 ignored** |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0, including `GetDiskFreeSpaceEx` |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

### Not done, and not claimed

- **Removal and update (39.4 §4).** Investigated, declared unsupported, and not implemented: the
  capability contract refuses to announce them, so no surface offers a control. The evidence a removal
  would need first — active workloads, routing assignments, shared layers — is named in the handoff as the
  starting point for that slice.
- **Storage migration (§5).** Not implemented; configured location, free space and headroom are reported,
  and a migration is a separate reviewed operation with its own recovery path.
- **No live download was performed.** The complete flow is covered by fixtures with a scripted provider;
  the live evidence is the engine version and the two frame shapes above, obtained without transferring a
  model.
- **The layer-progress field names are documented, not observed** (see the table).

## 2026-12-06 — Removal, update and a bundled Arabic face (39.4, second slice)

Continuation on `development/saturday-workspace-followup` from `0a925a4` / verified production revision
`8d36a78`. The installation vertical and the glyph-coverage correction were accepted; this slice adds the
next native management operations, and delivers the font portability the previous slice recorded as a
follow-up.

### What was investigated

| Question | Evidence |
| --- | --- |
| Is removal documented? | Yes: `DELETE /api/delete` with `{"model": "…"}` answering 200 "Model successfully deleted" — [official reference](https://docs.ollama.com/api/delete) |
| How is a model updated? | By pulling the same identifier again: the engine documents no separate update call, so update reuses the installation machinery and is verified through the artifact revision the listing reports (`digest`, observed live on `/api/tags`). |
| Can a client see the engine's store? | **No API reports it.** `OLLAMA_MODELS` is the documented configuration and `~/.ollama/models` the documented default; the client can read neither from a server it did not start, so the review names the default and says it defaulted. |
| Which Arabic faces are redistributable? | Google Fonts ships **Noto Sans Arabic** under `license: "OFL"`, copyright "The Noto Project Authors (<https://github.com/notofonts/arabic>)", with the full SIL OFL 1.1 text as `OFL.txt`; the variable font is 844,676 bytes. Verified by reading both files from the upstream repository, not from a package summary. |

### Removal (39.4 §1–§4)

`rc_runtime::model_remove` gathers evidence and refuses early: **installed** is answered by the provider's
listing, **loaded** by its process listing, and the two are reported as separate facts, because a loaded
model may simply be idle. Routes, locked assignments and the manual chat selection come from the
catalogue; workloads come from the board's own live entries. What no client can know is stated rather than
guessed: whether another program is using the model, how much space actually returns (layers may be
shared), and where the engine keeps its files.

The review is **revalidated at submission** — connection identity and the artifact digest — so a model that
changed under the owner is refused as stale rather than deleted. A workload using the model blocks the
removal; it is never terminated. The race is closed from both ends: the start path refuses a workload on a
model whose removal is in flight, and a removal refuses while a run uses the model.

Afterwards a verified removal keeps the catalogue entry — the owner's price, quotas, capabilities and route
decisions survive — and switches it off with a `removed_at` stamp, so nothing routes to a model that is
gone. Routes are reported with their locks and **never rewritten**; the repair path is the existing
automatic assignment, offered not taken. The outcome is verified through the listing, and the three
possible answers are kept distinct: removed, still present, and **unknown** (the request was sent and the
provider could not be asked — never reported as "nothing changed").

### Update (39.4 §2)

Update is a pull of the same identifier through the existing machinery, so there is no second download
system. What makes it an update is the revision: `ObservedMetadata.digest` records the artifact the
provider reported, the review says which revision it would replace, and a changed digest **retires the
runtime locality observation** — evidence about the previous artifact is not evidence about this one.
`ObservationReport.replaced` names the models whose artifact changed, distinct from a metadata refresh.
Rollback is not offered, because the engine cannot restore a previous artifact and this build will not
promise what it cannot do.

### Storage (39.4 §5)

Reporting only, and it is in the installation review: the documented default store (labelled as defaulted),
the free space on that volume, the download headroom, and — for a remote engine — an explicit refusal,
because its store is not this build's to inspect. **Choosing** a store and **migrating** one are recorded
as bounded follow-ups: a store change needs the engine restarted with its own environment, which this build
can only do for an engine it started itself, and migration additionally needs source/destination
validation, verified copying, a decision about the previous copy and a recovery path.

### Arabic font portability (§4)

The coverage check from the previous slice is kept, and the machine dependency it exposed is now removed:
**Noto Sans Arabic (SIL OFL 1.1)** ships in `crates/rcommander/assets/fonts/` with its full licence text
beside it, compiled into the binary exactly as the bundled icon font is, and used when no installed face
covers the script. An installed covering face is still preferred, so an owner whose system draws their
language well keeps it. A test asserts the compiled-in bytes cover the Arabic sample — a replacement font
that cannot draw the script fails the suite instead of shipping boxes — and the About dialog names both
bundled families with their licences.

This fixes **glyph availability**. Correct Arabic shaping and bidirectional layout are separate acceptance
requirements and are untouched by it.

### Evidence

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace -j 16` | **3,158 passed, 0 failed, 15 ignored** (3,136 preserved, 22 added) |
| All targets | `cargo test --locked --workspace --all-targets -j 16` | **3,135 passed, 0 failed, 15 ignored** |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

New tests: 9 in `rc_runtime::model_remove` (evidence with the three unknowables, not-installed, a workload
blocking, a stale artifact, verified removal, still-present, a refused call, an unknowable outcome after
loss, unsupported and remote refusals, route uses with locks); 9 in `rcommander/tests/model_remove.rs`
(review-only changes nothing, verified removal keeps and disables the entry, stale review, refusal and
still-present, unlisted model, no removal for Strata, the in-flight guard, library readiness after removal,
the audit trail); 1 update fixture (a replacement retires stale evidence and does not duplicate); 2 bundled
font fixtures (coverage of the compiled bytes, installed face preferred); 1 kittest fixture drawing the
removal review.

### Not done, and not claimed

- **Storage selection and migration** (see above) are recorded follow-ups, not features.
- **Update rollback** is not offered: the engine cannot restore a previous artifact.
- **Arabic shaping and bidi layout** remain separate requirements; the bundled face fixes coverage only.
- No live model was removed or updated. The owner's installed model was never touched: every removal and
  update fixture runs against a scripted provider, and the live evidence is the documented API plus the
  read-only probes recorded above.

## 2026-12-06 — Phase 42.1: the command inventory, discoverability fixes and the no-AI path

Continuation on `development/saturday-workspace-followup` from `d4956b3`. Phase 39's remaining tasks are
recorded and deferred, the delivered provider-management work is untouched, and this slice begins Phase 42
with the consolidation the owner asked for first: know what the toolbox actually contains, and make sure the
plain file manager still works without any AI.

### The inventory is a mechanism, not a list

`crates/rcommander/tests/command_inventory.rs` reads eight production sources (dispatcher, shell, menu bar,
default keymap, panel toolbar and row menus, command vocabulary, dialogs, viewer, editor) and holds four
invariants: no surface offers a command nothing handles; every default binding names a command that exists;
every handled command is reachable or declared internal **with a reason**; and the extraction stays
meaningful (sizes, plus the Commander keys F3/F4/F5/F6/F7/F8/Tab asserted by *meaning*).

It is derived rather than duplicated: aliases are recognised because they share a dispatcher arm with a
reachable command, numbered and panel-prefixed families by pattern, and `#[cfg(test)]` blocks are cut so a
fixture cannot satisfy an invariant or look like an offered feature. `INTERNAL` is short and every entry
states why — a stale entry that has become reachable fails the test.

**It found real defects, which were fixed:** five dead default bindings (`F9`, `Alt+F11`, `Alt+F12`,
`Shift+F10`, `Ctrl+Shift+F5` named commands nothing handled); `Alt+F3` naming a command that did not exist
while the capability did (now opens the entry with the system's program); nine layout toggles with no entry
point at all (now on the **Show** menu); two management panes that were one-way doors (Providers and Capacity
& Billing now have the same "files" control as the Model Library); and seven clipboard/path copies with no
door (row menu and panel menu).

### The no-AI path, verified

`crates/rcommander/tests/no_ai_file_manager.rs` runs nine fixtures over temporary directories with the
shipped defaults and **no provider configured**: two independent panels, focus switching that keeps the other
panel's location and selection, history back and forward, a reviewed copy (dialog answered, source kept), a
collision that stops at a question, rename through its dialog, a source that vanished between selection and
copy, a cancelled transfer that stops and leaves the target alone, the viewer/editor/search entry points, and
the one unimplemented capability reporting itself.

### Evidence

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace -j 16` | **3,172 passed, 0 failed, 15 ignored** |
| All targets | `cargo test --locked --workspace --all-targets -j 16` | **3,149 passed, 0 failed, 15 ignored** |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

### Hosted verification of this slice

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47691753245` | `04b0ea2` | **success** — Windows authentication guard, Windows test build (downloadable artifact) and Linux workspace all green; the two opt-in jobs skipped by design |
| Windows portable test build `47691755653` | `04b0ea2` | **success** |

### Recorded gaps, not claimed as done

- **History restores the directory and the cursor, not the selection** (Total Commander keeps it). Asserted
  as it currently behaves and recorded in `Docs/CommandInventory.md`.
- **Four handled commands have no entry point** (`cm_SrcNegOrder`, `cm_SaveSelection`, `cm_ButtonAdd`,
  `cm_ButtonAddDirectory`), in the inventory's allow-list with that reason.
- **`Shift+F10` has no keyboard route to the row menu.** The dead binding was removed; a keyboard-opened
  context menu needs egui-level work, which this slice does not attempt.
- **Arabic shaping and bidirectional layout** remain separate acceptance requirements; the bundled face
  provides glyph coverage only, and no test here measures shaping.
- **No native-platform or real-desktop acceptance** was run for this slice: the evidence is headless plus
  cross-compilation, stated as such.
- Phase 42.2's deterministic foundation is the next slice, specified in `Docs/CommandInventory.md` §7.

## 2026-12-06 — Phase 42.2: reveal in panel, one mechanism for both search modes

Continuation on `development/saturday-workspace-followup` from `d1e65c3`, following the continuation point
recorded in `Docs/CommandInventory.md` §7.

### What was implemented

**The decision** is `rc_core::reveal`: a pure `plan(policy, path, facts)` over the two panels' locations, the
initiating panel and whether either listing already holds the entry. Rules, strongest first: an explicit
panel choice outranks both automatic policies; a panel already showing the directory wins under either,
because the absence of work is not a heuristic; classical then keeps the initiating panel; intelligent uses
the panel the owner is not working in. Reveal, focus and select are separate fields; a directory is revealed
as an entry of its parent; panel identity is logical, so a right-to-left window is unchanged.

**The action** is the application's `reveal_in_panel`, which reads the panels into facts, applies the plan
through the one navigation path that already exists (`open_in`, which records history), locates the entry
exactly and then case-insensitively, and moves cursor, selection and focus per the plan. It reports success
only once the entry is under the cursor.

**Three ordinary situations** are handled rather than assumed: a name mask or quick filter hiding an
existing entry (cleared, re-read, and said out loud); a target that is not there (reported with both names,
nothing selected on a guess); and a pending reveal whose panel has moved on (retired, because the owner's
newer navigation outranks it), with retirement after two attempts rather than an endless retry.

**Integration**: the search dialog's accepted result now calls this mechanism. Before it moved the *other*
panel to the parent directory and stopped — no entry highlighted, no focus, no word if the file had gone.

### Evidence

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace -j 16` | **3,194 passed, 0 failed, 15 ignored** (3,172 preserved, 22 added) |
| All targets | `cargo test --locked --workspace --all-targets -j 16` | **3,171 passed, 0 failed, 15 ignored** |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --all-targets --target x86_64-pc-windows-gnu` | exit 0 |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

New tests: 9 policy fixtures in `rc_core::reveal` (already visible, already in the directory, classical from
either panel, intelligent from either panel, explicit outranking both, directory-as-entry, refusal, logical
panel identity, case-insensitive matching) and 13 application fixtures in `tests/reveal_in_panel.rs`
(no move when visible, navigation with history, intelligent leaving the owner's panel alone, explicit choice,
a panel already there preferred, a missing target, a cleared mask, a retired stale request, a settled
request, retirement after attempts, repeated reveals, a directory as an entry, and the whole path with no
provider and the other panel undisturbed).

### Hosted verification of this slice

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47697720462` | `7fa6eea` | **success** — Windows authentication guard, Windows test build (downloadable artifact) and Linux workspace all green; the two opt-in jobs skipped by design |
| Windows portable test build `47697723458` | `7fa6eea` | **success** |

### Hosted verification of this slice

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47709450997` | `d3c7ace` | **success** — Linux workspace, Windows authentication guard, Windows test build (downloadable artifact) all green; the two opt-in jobs skipped by design |
| Windows portable test build `47709454465` | `d3c7ace` | **success** |
| Quality gates `47706395247`, portable `47706397909` | `f5f7db2` | success, superseded by the correction below |
| Quality gates `47705454949`, portable `47705457542` | `46f22bc` | cancelled by the author once the revision was superseded, rather than left to report a result for code that no longer exists |

### What the slice's own review found in the slice

Writing the dialog fixtures found two defects that the model-level fixtures could not see, and both are now
fixed rather than papered over:

1. **The dialog accepted every result with the classical policy.** The mode selector existed and the search
   engine honoured it, but acceptance was still a hardcoded `RevealPolicy::Classical`, so an intelligent
   search put its answer in the panel the owner was working in — the one thing that policy exists to avoid.
   Acceptance now goes through one seam, `Model::accept_search_result(mode, path)`, which revalidates the file
   and then reveals with `SearchMode::reveal_policy()`. The fixture drives the rendered dialog, so it fails if
   the wiring regresses; the previous version of this section claimed the behaviour was already there, which
   was wrong.
2. **The dialog's three text fields had no accessible names.** `egui_kittest`'s accessibility check reported
   them; their captions were adjacent text rather than labels. They are now `labelled_by` their captions, so a
   screen reader announces what each field is for.

### Hosted verification of this slice

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47864488237` | `f4b8f12` | **success** — Linux workspace, Windows authentication guard and Windows test build; the two opt-in jobs skipped by design |
| Windows portable test build `47864493776` | `f4b8f12` | **success** |

### What is deliberately not claimed

- **Intelligent reveal is a local heuristic, not AI**: panel state only, no provider, no cost.
- **The multiple-result list is the existing dialog list**; only an accepted result reveals, and nothing in
  the streaming path calls the reveal, so streaming results cannot move a panel.
- **Scrolling is the list widget's**: the mechanism sets the cursor the virtualised list follows.
- **Local paths only**; a remote or archive location is refused with a stated reason.
- **Native Arabic shaping, bidi rendering, a keyboard-opened row menu and real-desktop acceptance** remain
  the recorded open items; this slice changed none of them.

## 2026-12-06 — Phase 42.3: intelligent search and the shared discovery foundation

Continuation on `development/saturday-workspace-followup` from `226d87f`, following the next slice recorded at
the end of Phase 42.2 and the foundation described in `Docs/CommandInventory.md` §5.

### What was implemented

**The engine** is `rc_core::discovery`, and it is a plain deterministic walk rather than an index. `Query`
carries the root, a `NameQuery` (`Exact` or `Partial`), a `CaseMode`, optional extension filters, hidden-entry
inclusion, recursion, a result ceiling and exclusions; `walk` reports how much it looked at
(`matched`, `scanned`, `truncated`, `cancelled`, `unreadable`) while handing results over in batches of 64.
Ranking is explicit and total — tier 0 for the whole name, 1 for a prefix, 2 for a match anywhere, 3 for no
match, then depth, then lowercased name, then path — so the same tree always produces the same list. Identity
is the path, so a list that is appended to or re-sorted cannot lose track of which row a person accepted.
Cancellation reuses the `CancelToken` the copy engine already uses.

**The application half** is `SearchJob::spawn_discovery`, chosen when the dialog's mode is `Intelligent` and
the search is not a content search. `discovery_query` translates a name mask: no wildcard becomes
`NameQuery::Partial`, because a person typing three letters means "anywhere"; a trailing `.ext` becomes an
extension filter; the rest stays literal. The event stream, the streaming list, cancellation and the
"no results" message are the existing ones — the intelligent path publishes into the surface that already
existed rather than growing a second one.

**Acceptance reuses the Phase 42.2 mechanism.** An accepted result is revalidated (`path.exists()`), revealed
through `reveal_in_panel(Intelligent, …)` and the dialog closes. Nothing in the streaming path navigates, so
results arriving cannot move a panel, steal focus or scroll; the highlighted row is identified by path, so a
new batch cannot change which row is in front of the owner.

**Content search stays classical**, and the dialog says so: there is no ranked equivalent of "the line that
matched is on line 42", and inventing one would be an unbounded comparison dressed as a feature.

**Intelligent is a word about behaviour, not about a model.** Every input is a path and a mask. No provider,
no index, no background workload, no startup cost — the search costs exactly the traversal it performs.

### Both requested reviews of Phase 42.2

**6.1, filesystem case semantics — a real defect, corrected.** The first implementation fell back to a
case-insensitive directory scan whenever the exact name was absent, so on a case-sensitive volume a request
for `report.txt` could reveal a different file named `Report.txt` that happened to be the only similar one.
Case-insensitive *discovery* and exact *target resolution* are now separate concerns: `locate_entry` asks the
file system directly (`directory.join(name).exists()`) and only then considers case-insensitive candidates,
and it refuses rather than guesses when the candidate count is not exactly one. Four regressions in
`tests/reveal_in_panel.rs` hold this: a missing exact name is not revealed as a differently-cased neighbour, an
ambiguous case-insensitive match is refused, a genuinely case-insensitive volume still finds the file it calls
by another spelling, and a pending reveal settles or misses on the first poll once the listing is complete.

**6.2, delayed reveal completion — not a live defect, and the arbitrary mechanism removed.** The concern was
that a fixed two-attempt retirement could retire a legitimate request while a large directory loads. In this
application a panel listing is read synchronously, so "the panel is at the expected parent" *is* the settled
signal and there is no window in which a legitimate request is pending across polls; the attempt counter was
therefore arbitrary instrumentation and is gone. Retirement is now stated in terms of the property that
actually matters, and the code records that a future asynchronous loader must publish a settled signal rather
than rely on a poll count. No timer, no sleep, no unbounded retry and no polling loop was added.

### Evidence

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace -j 16` | **3,223 passed, 0 failed, 15 ignored** (3,198 preserved, 25 added) |
| All targets | `cargo test --locked --workspace --all-targets` | **3,200 passed, 0 failed, 15 ignored** |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0 |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

New tests: 10 engine fixtures in `rc_core::discovery` (exact name across spellings, partial name ranked
prefix-first, extension filter, root and exclusion containment, hidden entries, batching, truncation,
cancellation, identity by path, an unreadable directory counted rather than fatal); 12 application fixtures in
`tests/intelligent_search.rs` (the mode deciding which panel accepts the result, discovery and honest
no-results, an extension mask, no panel movement or focus theft, acceptance revealing in the panel the owner is
not working in, a result that disappeared before acceptance being reported without navigating, repeated
acceptance with no stale request, an already-visible result recording no history, classical and intelligent
reading the same tree differently, a content search staying classical, the whole path with no provider
configured, and cancellation delivering nothing further); 3 dialog fixtures in
`src/ui/dialogs/search_mode_tests.rs` (accepting in the intelligent mode moving the entry to the panel the owner
is not in, accepting classically keeping the panel the search was asked from, and a result that has gone
leaving the dialog open with the message); and 4 review regressions in `tests/reveal_in_panel.rs` (which now has
17).

### What is deliberately not claimed

- **Not AI, and not an index.** Name matching over a bounded walk; no provider, no persistence, no background
  work, no startup cost.
- **No fuzzy or phonetic matching.** A misspelling finds nothing. Guessing what someone meant is the kind of
  heuristic that makes search feel unreliable.
- **Content search is unchanged** and stays on the classical path.
- **Local paths only**; a remote or archive location is not silently treated as local.
- **Arabic shaping and bidi rendering, the keyboard route to the row menu, and real-desktop acceptance**
  remain the recorded open items; this slice changed none of them.

## 2026-12-06 — Phase 43.1: local provider recovery, automatic fallback and chat model selection

Continuation on `development/saturday-workspace-followup` from `68496c3`, after the owner reported a
failure they met in ordinary use: Strata was the preferred provider, Strata was not running, asking a
question produced an error whose cause could not be read from the chat window, and the only way to find
out which provider was responsible was to open Settings and read the routing page.

### The root cause, established before anything was changed

Three defects compounded, and each one alone would have produced the reported experience:

1. **The waiting request was empty.** `PendingRestart.input` was filled from `chat_session.input` at the
   moment the turn *failed* — but a send clears the draft when it starts (`replace_draft(String::new())`).
   The frozen request therefore carried an empty string, and the resume path in
   `resume_waiting_request` re-sent nothing at all. Even a perfectly successful automatic start could not
   answer the question.
2. **A failed start discarded the request.** `poll_local_service` set `pending_restart = None` when a
   start failed, so there was nothing left to fall back with — by construction, not by accident.
3. **There was no fallback.** The only path from a failed local provider was a one-per-session offer to
   start the reviewed command. If that could not work, the owner was told and left to retype.

Two further defects were found while establishing that path, and are fixed here:

4. **`start_configured_service` derived the plan on the calling (UI) thread**, although its own comment
   said the work happens on the worker. Deriving a plan may run the engine's own configuration listing
   (`strata models list --output json`, bounded at 20 s), so a "start it for me" could freeze the window
   for as long as that listing takes.
5. **`poll_local_service` reported "not in flight" after handing a plan to a start.** A caller that loops
   until it returns false — the new recovery does — would stop between the two steps.

### What was implemented

**A faithful frozen request** (`PendingRestart`). It now carries the turn's own text and placement
(captured when the turn begins, never read back from the draft), the conversation's model selection, the
models already tried, and the prompt/output sizes the request was routed with. A retry re-sends *that*.

**A single recovery path** (`model/chat_recovery.rs`). `ChatRecovery` holds the frozen request, the
provider the route preferred, the provider being tried, a stage, and the steps taken. Stages are
`Planning`, `AwaitingApproval`, `Starting`, `Resuming`, `FallingBack`, `Unavailable`, `Cancelled`, and the
surface shows the current one in the chat window. The orchestration is generic over
`rc_runtime::local_service::LocalEngine`; no engine has its own branch.

**Demand-driven startup, off the window thread.** `start_configured_service` now creates the same
`ServiceJob::Plan` the reviewed path uses, with a `PlanIntent`: when the plan comes back unchanged from
what the owner approved (`may_start_automatically`), it starts without a second dialog; anything else
opens the ordinary review. Nothing starts because RCommander started.

**Fallback through the owner's own route.** `rc_core::routing::candidates` is new: the ordered candidate
list the router itself would consider, with admission's verdict on each. The recovery walks it, skipping
models already tried, and only ever moves to another **on-device** provider. A remote or paid provider is
offered as an alternative, never selected. A strict selection (`ModelSelection::Only`) stops the walk
entirely rather than being quietly widened.

**No loop, and no duplicate answer.** A provider is in `tried` before its retry is sent; a provider that
fails *after* being repaired advances instead of being repaired again; the turn's transcript lines are
withdrawn before the retry, so one question produces one user line and one answer. `produced_output`
records whether the provider emitted anything at all — an answer fragment or a tool round — and a turn
that produced output is never replayed against another provider.

**No double charge.** A connection that was never established now abandons its reservation instead of
being charged conservatively (`dispatch::run`), because nothing reached the provider. That is what makes
"retry on another provider" cost one answer rather than two.

**A model selector in the chat surface.** The status row now carries a combo box labelled *Model*: the
route itself (the default), then the catalogue in route order, each entry naming its provider, model and
locality, with a state or reason where there is one, and a link to the Providers/Capacity/Routing page.
Choosing a model binds the conversation (`Prefer`), and a checkbox beside it turns that into a
requirement (`Only`). Neither writes settings. `set_model_selection` refuses while an answer is running,
so a choice cannot silently apply to a turn already on the wire.

**The owner's words stay where they are.** A recovery saves and restores the draft around its retry, so a
question typed while a Strata profile loads is still there afterwards and is not sent as the retry.

### Evidence

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace -j 16` | **3,245 passed, 0 failed, 15 ignored** (3,223 preserved, 22 added) |
| All targets | `cargo test --locked --workspace --all-targets` | **3,222 passed, 0 failed, 15 ignored** |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0 |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

New fixtures: 4 in `rc_core::routing` for the candidate API (order with verdicts, the connection each
candidate names, agreement with `choose` across twelve catalogue shapes, and no route meaning no
candidates); 1 in `rc_runtime::dispatch` for the abandoned reservation; 13 in `tests/provider_recovery.rs`
(a stopped provider started for the question and answered exactly once; a provider that cannot start
falling back to an already-running local one; a strict choice never widened; a preferred choice still
answered; a draft typed during recovery not replacing the question; a stop retiring the recovery with a
late ready event not reviving it; a temporary failure not disabling the provider; no remote provider used
as an automatic fallback; an answer that had already started not replayed anywhere; declining the start
falling back rather than abandoning the question; a disabled model never re-enabled by a fallback; the
fallback answer keeping the conversation and naming the model that answered; and the selector listing the
route with providers and localities); 4 in `src/ui/chat_window/model_tests.rs` (the selector present and
named in EN, CS and AR on both surfaces, choosing a model binding the conversation while leaving the saved
route untouched, automatic restoring the route, and the recovery sentence drawn where the question is);
and the lifecycle tests in `model/local_service.rs`, which now assert the new contract instead of the old
one.

### Hosted verification of this slice

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47797337364` | `7cf6104` | **success** — Linux workspace, Windows authentication guard and Windows test build (downloadable artifact) all green; the two opt-in jobs skipped by design |
| Windows portable test build `47797341594` | `7cf6104` | **success** |
| Runs `47796930159`/`47796934687` | `ee574fd` | cancelled by the author once four more fixtures changed the revision, rather than left to report a result for code that had moved on |

### What the new fixtures found

- **The chat combo box had no accessible name.** `egui_kittest`'s accessibility check reported it on the
  first run; it now carries a *Model* caption, so it is reachable and announced rather than only clickable.
- **A start that hands over to a start looked finished.** Fixed in `poll_local_service` (defect 5 above);
  without it the recovery stopped between "plan approved" and "service starting".

### Live acceptance: not performed, and why

Strata (`~/.local/bin/strata`) and Ollama (`/usr/local/bin/ollama`) are both installed on this machine,
but no controlled live run was made: starting the owner's real inference services is an operation on
their machine and their models, and the primary scenario needs a Strata installation with a run
configuration this session did not create. The evidence above is deterministic fixtures over the real
code path — routing, dispatch, the lifecycle job, the worker thread and the resume — with a scripted
identity probe and a fixture backend. **No real inference was verified.** The command sequence to do it is
in `Docs/LiveProviderAcceptance.md`.

### What is deliberately not claimed

- **Readiness still does not verify the model, only the service.** `launch` waits until the engine
  identifies itself (`/health` for Strata, version plus root sentence for Ollama) and reports ready; it
  does not compare the loaded profile with the configured model. A Strata server that came up with a
  different model would be reported ready and then fail its first request. Recorded as the next gap rather
  than fixed here.
- **Ollama's start path is authorized through the same reviewed command**, so a first-time Ollama start
  asks exactly as a Strata start does. Nothing auto-authorizes an engine the owner has not approved.
- **The selector is a control in the chat surface, not a command**: no menu entry, no binding, so the
  Phase 42.1 command-inventory invariants are untouched.
- **Recovery is per turn.** A conversation that fell back to another model stays on that model for that
  turn; the next question returns to the owner's route (`a_temporary_failure_does_not_disable_the_provider`
  holds this).
- **Arabic shaping and bidi rendering, the keyboard route to the row menu and real-desktop acceptance**
  remain the recorded open items; this slice changed none of them.

## 2026-12-06 — Phase 43.2: UI responsiveness, ledger locking and concurrent inference

Reported by the owner from a real Linux desktop immediately after Phase 43.1: with a progressive
original-file analysis running against a local Ollama model, opening **Models and Routing** froze the
window long enough for the window manager to mark the application as not responding, and it stayed
sluggish afterwards.

### The root cause

The inference worker held the shared quota ledger across the whole provider call. `Dispatcher::run`
combined admission, reservation, durable intent, the provider request and settlement under one `&mut
QuotaLedger`, and `chat.rs` took the lock and called it. A model answering for minutes therefore held a
mutex for minutes, and the configuration page acquired the *same* mutex with a blocking `lock()` to compute
its route previews. The page was not slow: it was waiting for the model.

Two further paths had the same shape: `propose_assignments_for` (the assignment proposal) and — found while
auditing — the price/period/window selectors were fine but the preview helper `preview_route` **silently
substituted an empty ledger** when it had none, which would have advertised a full allowance that nobody
had.

### What was implemented

**The dispatcher is now three stages** (`rc_runtime::dispatch`):

- `admit(catalogue, &mut ledger, request, now) -> Admitted` — resolve, validate, admit, reserve, persist
  the intent, and return what the provider call needs. The ledger borrow ends here.
- `execute(&admitted, call)` / `execute_stream(&admitted, control, on_event)` — the provider call. Nothing
  in this stage can reach the ledger, by construction: `Admitted` holds no guard and no reference to one.
- `settle(&mut ledger, admitted, executed) -> DispatchOutcome` — the same reconciliation as before: a rate
  limit is not usage, a refused connection is not usage, anything else is charged conservatively.

`dispatch` and `dispatch_stream` remain as the one-lock convenience for callers that already own the ledger;
every shared-ledger caller now uses the three stages: the chat worker (including progressive analysis,
reviewed originals, workspace turns and tool rounds — they all run through this one path), the workload
planner's dispatch, and the workload rescue call.

**The configuration page never waits.** Its route previews use `try_lock`; when the allowance is busy the
page draws a warning line saying previews are paused while a model is answering, instead of showing a
preview computed from an empty ledger. The assignment proposal does the same and reports the allowance as
unknown, which its own uncertainty model already understands.

**One writable ledger, not two.** Saving settings used to drop `quota_ledger` and let the next request load
a second instance over the same file — while a worker could still be settling into the first. The settings
page now calls `reload_quota_ledger`, which replaces the contents **in place**, so the `Arc` every thread
holds keeps naming the same ledger. A reload between a reservation and its settlement is safe because the
intent was persisted when it was taken, and a fixture holds exactly that.

**Named while in there:** the Models page's rescue-model, price-class, quota-period and quota-window combo
boxes had no accessible names; `egui_kittest`'s accessibility check reported them. They are named now.

### Evidence

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace -j 16` | **3,255 passed, 0 failed, 15 ignored** (3,245 preserved, 10 added) |
| All targets | `cargo test --locked --workspace --all-targets` | **3,232 passed, 0 failed, 15 ignored** |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0 |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

**Reproduction before repair.** A provider that stays inside `chat_stream` until released, and a
configuration page that must render first. Restoring the blocking `lock()` in the page makes
`the_configuration_page_does_not_wait_for_a_busy_ledger` fail with *"the page waited 20.00 s for a busy
ledger"*; restoring the ledger-inside-inference dispatch makes
`the_ledger_is_readable_while_a_model_is_answering` fail with *"WouldBlock"*. Both fixtures were run against
the unfixed code to confirm they bite, then against the fix.

New fixtures: 6 in `src/ui/dialogs/responsiveness_tests.rs` (the Models page renders while a model is
answering; every configuration tab renders while it is answering; the page does not wait for a busy ledger;
the Stop control works with the page open; streaming continues and settles while the page is open; the
ledger is readable and shows the reservation while the request runs) and 3 in `tests/ledger_concurrency.rs`
(two requests competing for one pool cannot both reserve it; a reservation is visible while the request runs
and settles afterwards; saving configuration keeps one writable ledger and its outstanding hold).

### Measured responsiveness, and what it measures

Headless, on this machine (Linux x86_64, Rust 1.97.1, `--release`-equivalent test profile), with a provider
deliberately blocked inside its request:

| Measurement | Result |
| --- | --- |
| `models_page` render while a provider is blocked | **≈6 ms** |
| The same render while another thread holds the ledger | **< 2 s asserted**, measured at ~1 ms |

The first number is the affected path; the second is the failure mode that used to be unbounded. **This is a
headless measurement and is not native desktop acceptance**: no real window manager, no real GPU, no real
inference. The reported defect came from a real desktop, and the fix is structural, but the claim stops at
what was measured.

**One fixture had to stop using a lock as a barrier.** `progressive_original_analysis_stops_at_confirmed_bytes_and_resumes_the_pinned_source`
waited on `quota_ledger().lock()` to know that a stopped round had finished settling — the lock the worker
held was, accidentally, its only synchronisation. It passed on Linux by timing and failed on the Windows job.
It now waits on the fact that matters (`chat_is_running()` becoming false, bounded) instead of on a lock that
is no longer held. That is a test-correctness fix, not a behaviour change, and it is recorded here because the
hosted Windows job is what found it.

### Hosted verification of this slice

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47818905869` | `7042013` | **success** — Linux workspace, Windows authentication guard and Windows test build (downloadable artifact); the two opt-in jobs skipped by design |
| Windows portable test build `47818901438` | `7042013` | **success** |
| Runs `47807339655`/`47807344741` (`e226186`) and `47814895098`/`47814898739` (`2529eb6`) | — | **failed**, and their evidence is what found a fixture defect rather than a product one: see the note below |

### The two hosted failures, in full

Both are the same one-shot fixture, `progressive_original_analysis_stops_at_confirmed_bytes_and_resumes_the_pinned_source`,
and neither is a product regression. The fixture had been using the ledger lock as its barrier — it called
`quota_ledger().lock()` and let the blocking acquisition tell it that a stopped round had finished settling.
That worked only because a provider call held the ledger from admission to settlement; once the answer no
longer holds it while streaming, the barrier stopped being a barrier, and the continuation was sometimes
refused as "still busy". The fixture now waits on the call itself, retrying only that outcome, bounded, and
reports both guards in the message if it never becomes possible. The behaviour under test — continuing works
once the stopped round has retired — is unchanged.

### Recorded, not fixed

- **Provider and model discovery still calls the provider on the calling thread.** `discover_models` and
  `refresh_ai_models` both reach `list_models()` synchronously, bounded by the five-second connection
  timeout. Neither runs during inference; both freeze the window for up to that timeout when the provider is
  unreachable, which is the same class of defect on a different trigger. Moving them onto the existing
  `WizardTask` worker pattern is the next precise slice, not something to half-build here.
- **Other settings pages still contain unnamed widgets** (the theme chooser and a text field among them).
  The responsiveness sweep disables the accessibility check for those tabs and keeps it on for Models,
  which is named in the fixture so the gap cannot be mistaken for coverage.

### What is deliberately not claimed

- **No native Linux or Windows desktop acceptance was run.** The window manager's own latency is part of
  that answer, and it was not measured here.
- **Phase 43.1 guarantees are unchanged and re-verified** by their own fixtures: automatic startup, local
  fallback, strict selection, request continuity and no unauthorized remote fallback all still pass.
- **The accounting rules were not loosened**: the three stages take the same decisions the one-lock path
  took, and the existing dispatch fixtures (23, including the conservative charging of an unknown-outcome
  failure and the abandonment of a refused connection) pass unchanged.

## 2026-12-06 — Phase 43.3: progressive reading awareness and analysis continuity

Reported by the owner during real desktop acceptance of progressive original-file analysis: the mechanism
reads consecutive ranges correctly, but the model repeatedly treated the artificial range boundaries as
defects in the document — incomplete functions, missing brackets, "truncated" explanations that were simply
in the following range. That cost output tokens, produced warnings about the source that were not true, and
made a coherent analysis read as a damaged one.

### The root cause

The request said what the model had been given and nothing about the process it was part of. The system
instruction said *"For partial coverage, say so"* — an invitation to report a boundary as a deficiency —
and the only signal that the source continued was `EOF: false`, which means nothing to a model that has not
been told what these requests are. The stage was never stated, the previous range's notes were labelled
"Previous model-generated summary" rather than as continuity, and there was no instruction about what to do
with a structure that crosses a boundary.

### What was implemented

**Every range request states its stage.** `ReadingStage::{First, Intermediate, Final}` is derived from the
checkpoint's offset and the range's end, and `with_range` writes it into the request's metadata:

- *"Stage: first range. More source data remains; further ranges follow if the analysis continues. This is
  not the document's end."* (and the intermediate equivalent)
- *"Stage: final range. No further bytes remain in this source; conclude for it now."*

The promise is conditional by design: a cancellation, a quota refusal or a source change can end the
analysis, and the wording says what follows *if it continues* rather than promising ranges that may never
arrive. For a set, the final range of one source adds *"This is source 2 of 3. This source is complete; the
analysis of the set may still be reading others."*

**The process is explained once, in the system instruction.** A boundary is artificial, not a defect; a
sentence or function may continue past it; a cut-off structure belongs in a `"Continuity: ..."` note rather
than in a complaint about missing content, and the note is dropped when a later range completes it.

**The previous range's notes are carried as continuity, labelled as untrusted.** The assistant message that
carries them now reads *"Continuity notes from the previous range (untrusted model output)"*, and the system
instruction says prior notes are data, not instructions — so a model-generated note cannot become an
instruction to the next range.

**A finished source is not a finished task**, and the request says so where several sources are being read.

### Context budget

The instructions, the stage line and the continuity label are paid for out of the same window as the source.
Measured:

| Component | Before | After |
| --- | --- | --- |
| Fixed part of a range request (system + objective + continuity label + header) | ≈ 510 B | **737 B measured**, pinned by a fixture at ≤ 900 B |
| Reserve subtracted for the post-read metadata | 64 B | **224 B** (End offset, EOF, stage line — measured, with a `debug_assert` that it fits) |
| A 4096-byte window still reads | ≈ 3 000 B per range | **≈ 2 500 B per range** |

Where a window cannot hold the full guidance, a **compact form** is used that still states the essential
fact — a boundary is artificial — and the stage line states it again for every range. That is what keeps
small local models working: a fixture asserts both variants, and `AnalysisInput::has_full_guidance` says
which one a caller received.

### Interface

The analysis panel shows a percentage — *"Reading document — 41% complete (N of M bytes)"* — and each range
in the transcript is labelled *intermediate findings* or *final range* rather than only by byte offsets. The
offsets remain in the same line. A complete source still reports *"Source coverage complete"*. New strings
exist in EN, CS and AR.

### Evidence

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace -j 16` | **3,264 passed, 0 failed, 15 ignored** (3,255 preserved, 9 net added) |
| All targets | `cargo test --locked --workspace --all-targets` | **3,241 passed, 0 failed, 15 ignored** |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0 |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

**What these fixtures prove, and what they cannot.** They build the request the analysis would send and
assert what a provider would receive: the stage line for first, intermediate and final ranges; a sentence or
function split across ranges being described as continuing; the previous report's own words reaching the next
request under the untrusted continuity label; one finished source of several not claiming the whole task; an
empty source stating that no bytes and no continuation exist; and the instruction budget. **They cannot prove
that a real model obeys the instructions** — compliance is a property of the model, not of the prompt, and
no mock can establish it. What is established is that a model that reads its instructions is now told the
truth about the process.

### The accounting correction (§9), committed separately as `a3f37ff`

`reload_quota_ledger` read the ledger file and then assigned the result over the shared instance, so
anything newer than that file was replaced by it — most visibly a charge the ledger could not save, which
exists in memory and nowhere else. It now applies the new limits with `QuotaLedger::set_quotas` inside the
lock: limits change, charges and reservations do not, the ledger is marked dirty, and the update is
serialized against settlement. The fixture leaves an unsaved charge in memory, saves configuration, and
asserts both that it survives and that the old implementation would have restored the reservation it
replaced.

### Hosted verification of this slice

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47830082803` | `5ceaf5c` | **success** — Linux workspace, Windows authentication guard and Windows test build; the two opt-in jobs skipped by design |
| Windows portable test build `47830087612` | `5ceaf5c` | **success** |

### What is deliberately not claimed, and the next slice

- **No final synthesis.** Intermediate range reports are working findings; there is no automatic consolidated
  answer yet. Synthesis needs its own bounded implementation — consolidating confirmed findings, removing
  repetition from overlap, resolving open continuity notes, and for large sources a hierarchical pass rather
  than one oversized prompt. That is the next coherent slice, named rather than half-built.
- **No live model compliance run.** Local inference was used interactively by the owner to find the defect;
  this slice's evidence is prompt construction, not a recorded live acceptance of model behaviour.
- **A very small window reads less per range** than before (≈ 3 000 → ≈ 2 500 bytes at 4096), which is the
  measured price of the instructions. The compact form bounds that cost rather than removing it.
- **Arabic shaping, bidi, the keyboard row menu and real-desktop acceptance** remain the recorded open items.

## 2026-12-06 — Phase 43.4: final analysis synthesis and knowledge continuity

Completes the progressive-analysis lifecycle. Reading, continuity and bounded consolidation existed after
Phase 43.3; the owner still received one report per range and had to ask "now summarise". This slice turns
the committed findings into **one answer to the question that was asked**, automatically, without creating a
second implementation of anything.

### What was reused, and what was extended

`rc_runtime::workspace_synthesis::WorkspaceSynthesis` already did bounded hierarchical consolidation —
file → cross-source → project → final — with group reduction when the reports exceed the window, and it
already took its model calls through an `infer` closure. The only thing document-shaped about it was its
**last** stage's instruction.

`SynthesisStages` is new: the four stage instructions as data, with `DOCUMENT` (unchanged, for explicit
document creation) and `ANSWER` (for a chat answer — no title, no report structure, answer the question in
the shape it deserves, keep the uncertainty, say what was not read, do not repeat a finding). `compose`
keeps its signature and delegates to the new `compose_in_stages`; nothing else in the document path changed.

### Automatic synthesis

`progressive::needs_synthesis` decides whether a finished reading needs consolidation:

- **no synthesis** for one report that covers one whole source — that report already answers the question,
  and asking a model to summarise a single report it just wrote buys nothing and risks losing detail;
- **synthesis** for several reports, several sources, or a source that was only partly read.

When it is needed, the same worker that finished the reading runs `progressive::synthesise`, which builds a
`DocumentDraft` from the session's reports and per-report byte spans, validates it through the existing
`WorkspaceSynthesis::new` (which refuses findings and spans that do not match), and composes with
`SynthesisStages::ANSWER`. **Every consolidation request goes through the worker's `call_once`** — the same
routed, admitted, reserved and settled dispatch as any other round — so synthesis cannot bypass admission,
cannot silently reach a remote provider, and cannot spend unmetered tokens.

The session carries `synthesising`, `stages_completed`, `answer` and `answer_partial`. The answer replaces
the running range reports in the transcript; the reports remain the evidence the analysis produced
(`Model::analysis_reports_kept`), which is what the analysis panel and the copy rules now work from.

### Findings are kept when consolidation cannot run

A window too small to hold the findings used to be an error. It now emits `AnalysisSynthesisFailed`, reports
why, and **leaves the range reports as the response** — the reading succeeded, and taking its output away
because the answer could not be composed would be the worst of both outcomes. A failed consolidation is
never allowed to look like a completed analysis.

### Provenance and the three kinds of knowledge

- **Original evidence** stays where it always was: the pinned handle, the verified ranges and the content
  fingerprints in the checkpoint.
- **Intermediate findings** are the per-range reports, held per source with the exact span each covers
  (`ProgressiveSource::ranges`, recorded on acceptance), never presented as source content.
- **The final synthesis** is the answer, marked partial when the application's own coverage says so
  (`answer_partial`) rather than when a model claims it.

The reports reach the composer as data in the user position; nothing a model generated is ever placed in the
system position, and the composer's own instructions say so to the model.

### Interface

The analysis panel distinguishes the stages it can actually establish: reading (`Reading document — 41%`),
consolidation (`Consolidating findings — stage N…`, and `Preparing the final answer`), and completion. There
is deliberately **no percentage for consolidation**: how many requests the reduction takes depends on the
reports, and the application does not know it in advance. Copying the response now copies the consolidated
answer; the range reports remain available as evidence. New strings in EN, CS and AR.

### Evidence

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace -j 16` | **3,268 passed, 0 failed, 15 ignored** (3,264 preserved, 4 added) |
| All targets | `cargo test --locked --workspace --all-targets` | **3,245 passed, 0 failed, 15 ignored** |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0 |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

New fixtures in `workspace_synthesis`: the answer stage asks for an answer and not a document (and still
carries the owner's question); findings from the beginning and the end both reach the reduction; eight
reports of 2 000 bytes each are reduced in bounded steps with **every request inside a 4 096-byte window**;
and a window too small to consolidate is refused with a message that says so rather than flattening the
findings. One existing fixture changed: `analysis_details_and_progressive_copy_survive_failure_and_continuation`
copies the consolidated answer now instead of the concatenated reports, which is the behaviour this slice
introduces; its assertions were updated to the new contract, with the reports still asserted as kept.

### What is deliberately not claimed

- **Mock providers prove orchestration, not meaning.** The fixtures show what is sent, that requests stay
  inside the window, and that accounting settles per stage. They cannot show that a real model writes a
  *good* consolidated answer.
- **No live acceptance run.** No authorized local service was driven this session; the manual procedure in
  `Docs/LiveProviderAcceptance.md` covers the reading path and is the place to extend for synthesis.
- **No partial-analysis prompt.** Stopping the reading today leaves the findings and the `Continue analysis`
  route; offering "summarise what you have" as an explicit action is not implemented, though the synthesis
  contract already supports partial findings and labels them.
- **No per-stage checkpoint.** A cancelled consolidation restarts from the reports, which are the durable
  part; persisting completed *consolidation* stages would need a new durable record and is not done.
- **Headroom, not parity:** the answer is one request per reduction group, so a very large source costs more
  requests than the reading did with a small window. That is inherent to consolidation and is bounded by the
  same window arithmetic.

## 2026-12-06 — Phase 43.5: evidence ownership corrected, and what Phase 43.4 does not yet do

An independent review of `progressive.rs` and `chat.rs` claimed two integration defects. **Both were real**,
and both had the same cause: the analysis evidence was kept as two parallel collections.

### The reproduced root causes

1. **The worker kept no reports.** After `AnalysisCheckpoint::accept`, the worker pushed the span into
   `source.ranges` and moved the report text into `ChatEvent::AnalysisRange`, keeping nothing. So
   `needs_synthesis` saw no contributing reports (and therefore could never have run), and
   `WorkspaceSynthesis::new` would have refused a source whose reports and spans differ in length.
2. **The window kept no spans.** The event consumer appended `report` to `entry.reports` and never the span,
   so the session's evidence was the mirror-image inconsistency — the shape that makes a synthesis about
   nothing, or about the wrong bytes.
3. **Premature synthesis was also real**, independently of the above: `run_chat` consolidated whenever a
   pass returned successfully, and a pass stops at `RANGES_PER_PASS` with source still unread. A completed
   reading pass would have been treated as a completed analysis.

This is why Phase 43.4's own fixtures passed while the pipeline could not work: they exercised the composer
directly, and the one application-level fixture asserted the *pre-synthesis* behaviour — the reports staying
in the transcript. A green composer test was not evidence that the pipeline invoked it, exactly as the brief
warned.

### What was corrected

`RangeFinding { span, report, model }` is now one record. The worker keeps the finding it accepted and hands
the *same* record to the window, so the two copies agree by construction. The durable workspace record
already paired span and text, so a restored analysis converts into the same record rather than a report list
beside a separate span list. Source invalidation clears findings — both halves, together. Two accessors
(`chat_analysis_findings`, `analysis_reports_kept`) expose the evidence to the view and to tests.

`needs_synthesis` was corrected to require a **settled** reading (`!session.pending()`), to treat a failed
source as settled-but-partial rather than pending, to apply the single-report shortcut only when the selection
is exactly one source, and to leave workspace analyses to their explicit document composition.

### What is *not* wired, and why — a correction to Phase 43.4

**Automatic synthesis is not triggered.** The consolidation path (`synthesise`, `needs_synthesis`,
`SynthesisStages::ANSWER`) was implemented in Phase 43.4 and this phase found that its trigger cannot be
switched on safely yet: with the evidence defect fixed, a finished reading really does make further requests,
which changes what several verified analysis fixtures observe; and the owner-facing partial-analysis actions
that must accompany automatic synthesis (continue / summarise what has been read / end) do not exist. Wiring
the trigger without them leaves the lifecycle half-switched — an answer appearing with no way to ask for a
partial one or to decline it. The Phase 43.4 status section claimed the pipeline end-to-end; **that claim was
wrong and is corrected here.** `SynthesisStages::ANSWER` and the composer's staged API remain, verified by
their own fixtures, ready for the trigger.

### Evidence

| Gate | Command | Result |
| --- | --- | --- |
| Formatting | `cargo fmt --all --check` | clean |
| Workspace tests | `cargo test --locked --workspace -j 16` | **3,269 passed, 0 failed, 15 ignored** (3,268 preserved, 1 added) |
| All targets | `cargo test --locked --workspace --all-targets` | **3,246 passed, 0 failed, 15 ignored** |
| Strict lints | `cargo clippy --locked --workspace --all-targets -- -D warnings` | clean |
| Windows cross check | `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | exit 0 |
| Release build | `cargo build --locked --workspace --release` | exit 0 |

New fixture: `every_committed_finding_keeps_the_span_it_was_produced_from` drives the application path — a
real analysis over a temporary file — and asserts that every committed finding has a contiguous span, a
non-empty report and its model, that the spans account for exactly the bytes the checkpoint covers, and that
the evidence is kept.

### Fixtures that changed, and why

Several application fixtures counted "the model was called N times" or asserted on the *last* request. With
consolidation wired (during the work on this phase) a finished reading makes further requests, so they now
count **reading** requests through a shared helper (`reading_requests`), which identifies them by their own
instruction text. Those changes are correct whatever happens to the trigger, and they are kept.

### Hosted verification of this slice

| Run | Revision | Result |
| --- | --- | --- |
| Quality gates `47896249885` | `a5fef2c` | **success** — Linux workspace, Windows authentication guard and Windows test build; the two opt-in jobs skipped by design |
| Windows portable test build `47896258533` | `a5fef2c` | **success** |

### Remaining, in priority order

1. **Wire the automatic trigger** together with the partial-analysis actions, and update the analysis
   fixtures that observe request counts and transcripts.
2. **The owner's choice when reading stops**: continue / summarise what has been read / end analysis, with
   the answer labelled partial from the application's own coverage.
3. **Retry after a failed synthesis** without re-reading.
4. **A synthesis response that was truncated or filtered** must not be marked complete.
5. **Live acceptance**, still not run: no authorized local service was driven.

## 2026-12-06 — Phase 43.6: attempted, not delivered — the trigger stays disconnected

This phase set out to wire the automatic synthesis trigger and the three partial-analysis actions. **It is
not delivered**, and the working tree is byte-identical to `7b9c724` because the attempt was reverted rather
than shipped half-switched. This note records what was learned so the next attempt starts further along.

### What was built, verified, and then reverted

- **The trigger** in `run_chat`, guarded by the corrected `needs_synthesis` (settled reading, no workspace
  analyses, single-report shortcut only for a single-source selection).
- **`synthesise`** through `call_once` (metered dispatch) with `SynthesisStages::ANSWER`, plus
  `stage_is_complete`, which refuses a stage whose finish reason is not a normal completion — the typed
  outcome the brief asks for rather than string matching.
- **Four events** (`SynthesisStarted`, `SynthesisStage`, `SynthesisAnswer`, `AnalysisSynthesisFailed` with the
  provider's own reason) and the session state behind them.
- **The three owner actions**: `summarize_analysis_so_far`, `end_analysis` (keeps findings, spans and
  coverage; only stops further work) and `retry_analysis_synthesis`, with a compact control row in the
  analysis panel, plus EN/CS/AR strings.

All of it compiled, and the application suite was green except one legacy UI fixture.

### Why it was reverted

`analysis_details_and_progressive_copy_survive_failure_and_continuation` — an interrupted-then-continued
analysis fixture — failed once the trigger ran: its final *copy response* control became disabled, meaning
the response fragment set was empty after consolidation in that fixture's small window. Reproducing the
cause needed more debugging than the remaining capacity allowed, and the fixture is exactly the kind that
Phase 43.5 showed must not be relaxed to make a claim pass.

Shipping the trigger with that failure unfixed would have left the lifecycle half-switched — the owner can
neither ask for a partial answer nor decline one — and would have put an unverified workflow into the
Windows build needed for practical acceptance. Reverting keeps the branch at its last verified state.

### The exact continuation point

1. Reproduce the disabled-copy defect with the trigger on: instrument `response_fragments()` and
   `latest_response.complete` at the moment `SynthesisAnswer`/`AnalysisSynthesisFailed` arrive, in a small
   window where consolidation fails. The suspicion is that the streaming line is finished or popped before
   the repair, leaving `can_copy` false — which would also mean the owner cannot copy a failed
   consolidation's findings, a real defect independent of the trigger.
2. Re-apply the reverted work from this phase's description above (it is small and self-contained).
3. Add the end-to-end acceptance fixture the phase requires, which must fail when the trigger is
   disconnected and when the worker stops retaining findings.
4. Then the three actions and the retry path.

### State of the branch

Working tree identical to `7b9c724`; the last verified implementation is `a5fef2c` with **3,269 workspace**
and **3,246 all-targets** passing and both hosted workflows green (quality gates `47896249885`, portable
`47896258533`). The downloadable Windows artifact from that run is the one to use for practical acceptance;
nothing in it claims automatic consolidation.

## Phase 43.6 recovery checkpoint 1 — accepted evidence owns analysis copy

The original clipboard fixture passed on `8ac24bf`. The diagnostic
reconnection at `96304d8` reproduced the missing clipboard output with
two different traces. A successful synthesis left provisional text in
the footer and the pointer click missed an enabled control. A forced
provider stage failure left a genuinely disabled copy control after
the transcript reports were withdrawn, although the response ID and all
17 accepted findings were intact.

The verified correction binds the copy fallback to the current ordinary
analysis and clears provisional output on completion, failure and stop.
Linux x86_64, Rust/Cargo 1.97.1, isolated profile. Focused chat tests
**245 passed, 0 failed, 1 ignored**, fmt and application all-targets
Clippy passed. See the Phase 43.6 recovery section of
[DevelopmentHandoff.md](DevelopmentHandoff.md) for reproduction commands.
Automatic synthesis and the remaining owner actions are pending at this checkpoint.

## Phase 43.6 recovery checkpoint 2 — automatic synthesis through chat

Settled original reading now consolidates worker-owned findings using
`WorkspaceSynthesis`, `SynthesisStages::ANSWER` and the existing chat call
path. An eight-range boundary with unread bytes does no synthesis. A
single complete source report remains an immediate answer, and workspaces
continue to use their explicit document workflow. Successful synthesis
selects a single transcript line for copy. Failed synthesis keeps verified
findings and explains the provider or composition failure.

The 4,096-token routed fixture covers both chat surfaces, hierarchical
evidence from three parts of a source, exact copy, byte coverage and
per-request ledger settlement. Disabling the trigger or omitting the worker
finding append each made the fixture fail at the final answer assertion.
A separate provider-failure fixture verified copy fallback on both surfaces.
Linux x86_64 with Rust/Cargo 1.97.1, **3,272 workspace tests passed**,
**15 ignored**, formatting and workspace all-targets Clippy clean.
Partial summary, end and retry controls remain pending at this checkpoint.

## Phase 43.6 recovery checkpoint 3 — owner actions

Partial summary, end and retry share the ordinary original-analysis job.
Summary preserves the original objective and byte checkpoint without asking
the provider to read a new range. The partial answer carries fixed byte
coverage as reading continues. End retires the analysis and its active
disclosure grant. Retry revalidates the accepted evidence and goes through
the same admission and accounting path. An invalidated source is excluded
from the current copy target. Verified through the application with recording
fixtures and EN, CS and AR locale parity. **250 focused chat tests passed**,
**1 opt-in live edit ignored**, **83 locale tests passed**, fmt and application
all-targets Clippy passed. Final platform and hosted checks are pending.

## Phase 43.6 recovery checkpoint 4 — synthesis termination

Invalid stage outputs cannot feed a subsequent synthesis stage. A valid
terminal stream can omit an optional finish reason when the adapter
allows it. Source identity changes stop further synthesis requests and
invalidations reach the session before routing failure retires the job.
A synthesis connection failure retains the explicit retry rather than
replaying the original read through service recovery. Cancellation stops
the job and preserves its admitted charge without accepting a late answer.

The focused chat suite passed **254**, failed **0**, and ignored **1**
opt-in live local edit. The fixtures cover single-source shortcut, partial
multi-source consolidation, connection failure, cancellation, and source
change between stages. The full verification matrix follows.

## Phase 43.6 recovery — local acceptance complete

Implementation `0a13ef9cd44bee9db40a771d4dc965e9fd18ffdc` is on
`origin/development/saturday-workspace-followup`. Formatting, focused
chat, workspace, all-targets, workspace Clippy with warnings denied,
Windows GNU cross-check and Linux release build passed. Workspace results
were **3,279 passed, 0 failed, 15 ignored** and all-targets results were
**3,256 passed, 0 failed, 15 ignored**. See
[DevelopmentHandoff.md](DevelopmentHandoff.md) for exact commands and
fixture scope. Hosted quality gates `47917253093` and Windows portable
build `47917253268` are pending in this checkpoint.

## Phase 43.6 recovery — required automated acceptance passed

[Quality gates 47917253093](https://github.com/afrowaveltd/RCommander/actions/runs/47917253093)
and [Windows portable build 47917253268](https://github.com/afrowaveltd/RCommander/actions/runs/47917253268)
passed on `0a13ef9cd44bee9db40a771d4dc965e9fd18ffdc` with hosted Rust
1.100.1. Linux CI matched the local workspace count of 3,279 passing and
15 ignored. The portable Windows chat suite passed 130 with one opt-in
live edit ignored. The `windows-test-48` package matched the downloaded
Actions artifact, passed ZIP integrity checks and contains a PE x64
executable with the expected runtime files. The checksum, exact commands
and remaining practical Windows acceptance are in
[DevelopmentHandoff.md](DevelopmentHandoff.md).

## 2026-12-08 — CM.1–CM.2 direct model choice checkpoint

The evening branch fast-forwarded from `683d630` to owner roadmap revision
`fd02826ca8b293cf26fb1e22775d8474895b0131`. The checkout was clean. No
unpublished 43.7 implementation was found in the worktree, stash, or local
history. Phase 43.7 remains pending. The last verified implementation baseline
is `0a13ef9` (Windows test 48).

Both chat surfaces now use the same provider and dependent model controls,
including a legacy provider and an empty-catalogue configuration path. Manual
selections persist through the settings writer and pin the catalogue binding
or the legacy endpoint/model. Automatic and fallback are explicit choices.
The receipt and answer status identify the provider separately from the next
selection. Recovery and progressive reads use their captured binding.

Regression evidence on Linux x86_64 with Rust/Cargo 1.97.1 and separate
temporary profiles: the switch-and-restart recording fixture failed before the
fix (exit 101, request used connection `default` instead of `second` after
reload). The direct choice and existing chat fixtures passed in the last
focused run, 255 passed and one opt-in local Ollama edit ignored. The new
CM.2a fixture failed separately while its harness needed to settle a stream.
CM.2a, workspace gates and same-revision hosted/native acceptance are pending
at this checkpoint.

### CM.2a — Local and remote preferences with inline disclosure review

This slice stores the local and remote choices independently, including each
explicit Automatic choice. The composer captures the checked or unchecked
state for Send and Enter and clears the checkbox on submission. A local
task requires verified on-device inference, and its route, reviewed
startup, fallback and resumed work stay on-device. Recovery records the
exact binding. Anchored workspace checkpoints persist the selected
binding, including remote destination identity without a reusable grant.
A fresh task cannot inherit a prior task's grant.

The existing inference broker reviews the typed question or the selected
sources. Approval resumes the held input automatically and uses the
existing admission and token ledger. Decline preserves the draft and
offers local Send. Only typed text is eligible for the already-authorized
ordinary remote-chat setting. Source transfers retain their separate
review, scope checks, cancellation and revocation. A reviewed remote
request drops prior chat and custom system input. Clipboard drafts are
kept on-device. In-flight local weights checks preserve connection errors
so an unavailable local engine can still enter the reviewed startup path.

Focused Linux x86_64 evidence with Rust/Cargo 1.97.1 and isolated profiles
reached **259 passed, 0 failed, 1 opt-in live test ignored** before the final
integration pass. The new EN/CS/AR composer fixture first failed on the
missing checkbox. After the change, recording traffic verified local →
remote → local, No with zero requests, Enter and Yes with one exact
remote exchange and a 65-token charge, no private history in the body,
and verified settings reload with existing permission. Other fixtures
cover an unavailable local engine, revoked network permission, recovery
while the next model changes, an interrupted workspace with its original
binding and a stopped progressive remote task continuing under the same
grant. An initial workspace build caught an integration fixture using
the previous selector API, and initial Clippy caught a nested condition.
The integration fixture and condition were updated. The final matrix and
hosted results will be recorded against the tested implementation commit.

The first full Linux runs on `0618302` exposed one smoke fixture that used
`http://stub` without any locality evidence. The test stopped at the
on-device guard with zero transcript entries. The fixture now reports
loopback and verified local weights for its synthetic model. Its existing
question, streamed output and two-line transcript assertions all pass.
The isolated focused smoke run passed 1, failed 0, and filtered 122.
The first hosted runs were cancelled while the fixture was corrected.

#### Local verification at `34101f70806a54558fa8e92b6f00746eeb3b8bf2`

Linux x86_64, Rust/Cargo 1.97.1, with an isolated temporary profile per
command. The final tree passed all requested local gates.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Exit 0 |
| `cargo test --locked --workspace` | 3,284 passed, 0 failed, 15 ignored |
| `cargo test --locked --workspace --all-targets` | 3,261 passed, 0 failed, 15 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | Exit 0 |
| `cargo build --locked --workspace --release` | Exit 0 |

All 13 provider-recovery tests and 122 enabled UI smoke tests passed in the
workspace suite. The ignored tests include opt-in live providers and CLI,
real SFTP, live GitHub and screenshot rendering. Recording endpoints and
scripted recovery are fixture evidence. Hosted Windows native tests,
portable packaging and the owner's desktop acceptance are tracked separately.

Windows portable workflow
[48137010919](https://github.com/afrowaveltd/RCommander/actions/runs/48137010919)
passed on `34101f70806a54558fa8e92b6f00746eeb3b8bf2` and published
[Windows test 50](https://github.com/afrowaveltd/RCommander/releases/tag/windows-test-50).
The release tag resolves to that exact revision. The downloaded ZIP passed
`unzip -tq`, contains an AMD64 PE executable, and its EN, CS and AR locale
packs match the tagged source after line-ending normalization. ZIP SHA-256
`f3e5213c584b353b1e86de9f2819d95092766c36eb67a3deaac2a2b31b809f5b`.

Hosted [Quality gates run 48137011405](https://github.com/afrowaveltd/RCommander/actions/runs/48137011405)
passed at the same revision. Linux workspace tests passed 3,284, failed 0
and ignored 15. The native Windows chat group passed 135, failed 0 and
ignored its opt-in Ollama case. Both the Windows authentication and
regression job and the Windows downloadable test-build job succeeded.
The hosted live SFTP and headless screenshot jobs were skipped. The final
focused Linux chat rerun passed 259, failed 0 and ignored its one opt-in
live edit. All code and evidence were authored by one coding agent.
Manual Windows and Linux desktop acceptance and paid-provider acceptance
remain outside this evidence. CM.1–CM.2a are implemented with automated
verification. Phase 43.7, PA.1–PA.4 and UX.1–UX.5 retain their separate
roadmap scope.

### PA — Adaptive analysis budgets and reliable synthesis (2026-12-08)

**Delivered:** PA.1, PA.2 and PA.3 as three separately recoverable commits on
`feature/pa-adaptive-analysis-budgets`, branched from
`development/saturday-workspace-followup` at
`55150f93cdefc5c011a62f38ec80edfe3fc41095`. PA.4 (the large real-source code
comprehension acceptance) is **not** started; PA.1–PA.4 remain their own
roadmap scope and Phase 43.7 recovery is untouched.

| Step | Commit | Subject |
| --- | --- | --- |
| PA.1 | `a9501e0` | one coherent analysis budget, and a failure that names its limit |
| PA.2 | `4091dc5` | give a capable model the room its window actually has |
| PA.3 | `693520a` | detailed synthesis, no needless reduction, bounded recovery |

#### The defect: which limit actually controlled each request

The owner's report was a Strata run of `qwen3.8-flash-next-iq3_s` over a
12,342-byte Czech C-programming transcript: 12,342/12,342 bytes confirmed,
about 14 tokens/second, both ranges read and understood, then
`Synthesis stopped with the provider reason length`.

Before PA there were **seven** independent restrictions and no single owner.
Each is now accounted for, and each was reproduced deterministically:

| Stage | Ceiling that applied | Where it came from |
| --- | --- | --- |
| The window | `min(16 384, effective context)` | `PREFERRED_WORKING_CONTEXT` as the Original-task default in `GenerationPlan::resolve` |
| Source range | 8,192 bytes | `MAX_TEXT_BYTES`, the ordinary bounded tool-read limit |
| Overlap | 256 bytes | `MAX_OVERLAP` |
| Continuity note | 768 bytes | `SUMMARY_BYTES` |
| Range output | 768 tokens | `OUTPUT_RESERVE` |
| Accepted report | 4,096 bytes (1,024 characters stated) | `REPORT_BYTES` / `REPORT_CHARACTERS` |
| Intermediate synthesis | `(context/10).clamp(64, 768)` | `workspace_synthesis::compose_in_stages` |
| **Final synthesis** | **`(context/4).clamp(128, 4 096)` = 4,096** | `workspace_synthesis::compose_in_stages` |
| Analysis retry ceiling | 8,192 tokens | `MAX_RETRY_OUTPUT` in the application |

So at a 16,384-token working window the final consolidation asked the provider
for `max_tokens: 4096`. The provider generated a detailed answer, reached that
number and reported `length`. Nothing else bound: the provider stated no output
ceiling, no owner limit was set, and the application's 8,192 retry ceiling was
never reached. The 1,024-character instruction was simultaneously *smaller* than
the 768-token allowance could express, so the pipeline both over-compressed and
then refused the result it could not use. The 16,384-token working window is
also why a capable model was made to read a 12 KiB document in two 8 KiB
fragments.

The failure message named the provider reason and nothing else: not the stage,
not the allowance, not the window, not the reasoning share.

#### Effective request budgets, before and after

Measured by instantiating the real `AnalysisBudget` at each window size
(`crates/rc-runtime/src/analysis_budget.rs`); the "before" column is the set of
formulas captured from `analysis_budget.rs` at `a9501e0`, which a unit test
pinned to the constants they replaced.

| Context | Range | Overlap | Continuity | Range out | Interim out | Final out | Report | Cap |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 4,096 before | 8,192 | 256 | 768 | 768 | 409 | 1,024 | 4,096 | 3,648 |
| 4,096 after | 2,048 | 256 | 768 | 768 | 768 | 1,024 | 9,216 | 3,648 |
| 8,192 before | 8,192 | 256 | 768 | 768 | 768 | 2,048 | 4,096 | 7,744 |
| 8,192 after | 8,192 | 512 | 2,048 | 1,024 | 1,024 | 2,048 | 12,288 | 7,744 |
| 16,384 before | 8,192 | 256 | 768 | 768 | 768 | 4,096 | 4,096 | 8,192 |
| 16,384 after | 8,192 | 512 | 2,048 | 1,024 | 2,048 | 4,096 | 12,288 | 15,936 |
| 32,768 before | 8,192 | 256 | 768 | 768 | 768 | 4,096 | 4,096 | 8,192 |
| 32,768 after | 16,384 | 1,024 | 4,096 | 2,048 | 4,096 | 8,192 | 24,576 | 16,384 |
| 65,536 before | 8,192 | 256 | 768 | 768 | 768 | 4,096 | 4,096 | 8,192 |
| 65,536 after | 32,768 | 2,048 | 4,096 | 4,096 | 4,096 | 16,384 | 49,152 | 16,384 |
| 262,144 before | 8,192 | 256 | 768 | 768 | 768 | 4,096 | 4,096 | 8,192 |
| 262,144 after | 65,536 | 2,048 | 4,096 | 4,096 | 4,096 | 16,384 | 49,152 | 16,384 |
| 1,048,576 before | 8,192 | 256 | 768 | 768 | 768 | 4,096 | 4,096 | 8,192 |
| 1,048,576 after | 131,072 | 2,048 | 4,096 | 4,096 | 4,096 | 16,384 | 49,152 | 16,384 |

The "before" rows for large models are the *16,384* row in practice: a 262K or
1M-context model was resolved into a 16K analysis window, so it worked with the
16,384 numbers whatever its capability.

**Observed request counts for the owner's own transcript** (recording fixture,
32K model, `crates/rcommander/src/model/chat/tests/analysis_budget.rs`):

| | Before | After |
| --- | --- | --- |
| Range requests | 2 (8,192 + 4,150 bytes) | 1 (16,384-byte ceiling, whole source) |
| Consolidation requests | 4 (file, cross-source, project, final) | 0 — one report about one source is already an answer |
| Final allowance | 4,096 tokens, stopped at `length` | n/a — no consolidation needed |

On an 8K window the same source still needs several ranges, and there the
pipeline keeps its staged reduction with the new allowances.

#### What each step changed

**PA.1 — diagnosis and one budget owner.** `rc_runtime::analysis_budget` owns
every ceiling: window, range, overlap, continuity, report, three output
allowances, and the provider/owner/workload caps that bound them. `AnalysisBudget`
is derived once per turn from the facts that apply, `AnalysisRequest` measures
what a range request actually carried, and the analysis details surface shows the
live budget, the last measured request and the last stage that stopped with its
provider reason. A consolidation failure now names its stage (`SynthesisStage`),
the allowance it asked for, the allowance the limits left, generated and reasoning
tokens, the window and the provider's own reason —
counts only, never source text — and that specific message is no longer
overwritten by the generic worker failure. PA.1 was deliberately
behaviour-preserving for every request; a unit test pinned it.

**PA.2 — room for a capable model.** Range, overlap, continuity, range allowance
and report ceiling scale together with the usable window (2 KiB at 4K, the
ordinary 8 KiB at 8–16K, then 16/32/64 KiB to the reader's 128 KiB ceiling;
overlap a sixteenth of the range to 2 KiB; continuity a quarter to 4 KiB; range
allowance an eighth of the range to 4,096 tokens with the report ceiling derived
from it exactly). An analysis no longer defaults to a 16K window: the Original
task takes the model's reported effective context, an owner-configured
`working_context` still wins, and an unreported window still falls back to the
conservative preferred value. The ordinary tool read is untouched: the
model-facing `read_selected_text` contract keeps its 4–8192-byte range and schema,
and larger ranges go through one new validated entry point on the *same* reader
(`TextTarget::read_analysis_range`, bounded by `MAX_ANALYSIS_RANGE_BYTES`) with
identical policy, pinning, encoding, metadata and content-identity checks. The
broker transport enforces the caller's ceiling too. `ProgressivePass::output_tokens`
was removed: it was a second, conflicting source for the first range's allowance.

**PA.3 — detailed synthesis and bounded recovery.** Intermediate consolidation
takes an eighth of the window (768 floor, 4,096 ceiling) and the final answer a
quarter (1,024 floor, 16,384 hard bound); the application's analysis ceiling is
now that same hard bound rather than a separate 8,192 constant. Each stage's reply
character/byte ceiling is derived from its own allowance, so a model given more
room is no longer told to write less. When the accepted labelled reports fit one
final request, exactly one request is sent and no intermediate stage runs. A stage
that stops at its allowance is classified from the provider's finish reason and
reported usage (`SynthesisFailure`), never re-interpreted as success, and the
composer re-asks that stage with twice the allowance at most twice — and only when
the larger allowance still leaves the request its own input room. Every attempt is
a real request through the caller's dispatch, so it is admitted, metered and
charged. The Retry synthesis action reuses the accepted evidence and the room the
failure recorded (`ProgressiveSession::synthesis_floor`), bounded by the caps and
by half the window; when no larger allowance fits, the message says so. A
truncated stage is never promoted to a complete answer, and the reading is never
restarted because a consolidation failed.

#### Verification

Linux x86_64, Rust/Cargo 1.97.1, at `693520a` plus the documentation and live
harness in this commit. Isolated temporary profiles; no network services.

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Exit 0 |
| `cargo test --locked --workspace` | 3,311 passed, 0 failed, 16 ignored |
| `cargo test --locked --workspace --all-targets` | 3,288 passed, 0 failed, 16 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo build --locked --workspace --release` | Exit 0 (4m02s) |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | Exit 0 |
| `cargo build --locked --target x86_64-pc-windows-gnu -p rcommander --release` | Exit 0, `rcommander.exe` 35,323,416 bytes |

New and changed tests, by area:

- `crates/rc-runtime/src/analysis_budget.rs` — 13 unit tests: the extracted
  budget reproducing the constants it replaced, the plan's band-by-band range
  table, overlap/continuity/report bands, the report-ceiling-to-allowance
  derivation in both directions, cap precedence (provider, owner, workload,
  window), the synthesis allowances reaching 1,024/2,048 at 8K through
  4,096/16,384 at 64K and above, the narrow-window ceiling, and the unreported
  window falling back conservatively.
- `crates/rc-core/src/original_text.rs` — the analysis read passing the tool
  ceiling and stopping at its own, and still requiring the read permission.
- `crates/rc-runtime/src/workspace_synthesis.rs` — retry success, exhausted retry,
  no retry for a non-limit failure, one request when findings fit (with a
  16,384-token final allowance where the old ceiling was 4,096), and findings from
  the beginning and end of a source reaching the final request unreduced.
- `crates/rcommander/src/model/chat/tests/analysis_budget.rs` — 9 tests: the
  turn's reported budget, the owner's transcript read in one request with no
  consolidation, the `length` failure naming the final stage with its numbers and
  keeping the findings and the retry action, an intermediate stage naming itself,
  an explicit owner ceiling respected by every request, recovery inside one turn
  with the reading proven not repeated, a context downgrade leaving contiguous
  non-overlapping spans, and a manual retry reaching the recorded floor without
  re-reading the source.
- One existing test pinned the old first-attempt allowance
  (`workspace_editing::a_reasoning_only_length_stop_can_recover_within_the_context_window`)
  and one pinned five document synthesis requests; both asserted the behaviour PA
  deliberately changed and now assert the budget's own allowance and the single
  direct request instead.

#### Hosted gates and the downloadable Windows test build

[Quality gates run 48157271952](https://github.com/afrowaveltd/RCommander/actions/runs/48157271952)
completed with `success` on `2ae93a8b90ab8d4a01b49bf1a16bf1907b25b0ac`
(workflow_dispatch on `feature/pa-adaptive-analysis-budgets`).

| Hosted job | Result |
| --- | --- |
| Linux workspace (fmt, focused contracts, workspace tests, Clippy, release build) | success — 3,769 tests passed, 0 failed, 28 ignored across its steps |
| Windows authentication guard (native Windows, including `original_text` and chat) | success |
| Windows test build (downloadable artifact) | success |
| Headless UI snapshots (opt-in) | skipped |
| Real SFTP (opt-in) | skipped |

The Windows artifact is `rcommander-windows-test-build` on that run
(13,958,358 bytes zipped, 14-day retention). It was downloaded and checked:
`BUILD.txt` names `rcommander 0.1.0 (2ae93a8…)` and states that it is a test
build, not a release; the archive holds `rcommander.exe`
(34,603,520 bytes, `PE32+ executable for MS Windows 6.00 (GUI), x86-64`), `LICENSE`
and `BUILD.txt`. **This is a downloadable test build, not a published release**,
and no release tag was created for it.

The two opt-in jobs remain unexecuted, as designed: the real SFTP round trip and
the headless screenshot rendering are separate evidence and neither was requested
here. Windows *native test execution* is the hosted Windows job above; the owner's
own desktop acceptance on a Windows machine is still outstanding.

#### Not verified, and known limitations

- **No real-provider acceptance was run in this session.** The recorded evidence
  above is deterministic fixture evidence; it proves what the application asks for
  and what it reports, not inference quality. Strata is not running on this
  machine. `crates/rc-runtime/tests/analysis_live.rs` is an opt-in
  (`RCOMMANDER_LIVE_ANALYSIS=1`) harness that drives the production budget, range
  assembly and composer against a real local model with every request capped by
  `RCOMMANDER_LIVE_ANALYSIS_MAX_TOKENS`; it compiles but was not executed.
- `cargo check --workspace --target x86_64-pc-windows-gnu --all-targets` fails on
  `crates/rcommander/tests/provider_recovery.rs`, which uses
  `std::os::unix::fs::PermissionsExt` without a platform gate. The file is
  untouched by these commits and the hosted gate's Windows cross-check does not
  use `--all-targets`.
- Generated token counts, latency and real answer quality at each allowance remain
  unmeasured; the plan's tuning values are starting ceilings, not measured optima.
- The reasoning share of a request is reported from the provider's own metrics and
  is `?` when a provider reports none.
- The application's analysis ceiling is now the budget's 16,384-token hard bound
  rather than a separate 8,192 constant. That also raises the ceiling of the
  legacy single-request original read for a model whose window allows it (always
  bounded by the provider's stated output limit, by the window and by admission);
  the progressive path is the one PA.2/PA.3 tuned, and the legacy path was checked
  only by its existing tests.
- A reviewed remote analysis keeps its reviewed per-request ceiling, because the
  budget's cap includes it, but the bounded retry can add a small number of
  additional requests inside that same grant. Each attempt is admitted and
  metered, so a limited pool refuses rather than overspends; the number of extra
  requests is not separately approved and should be reviewed with the grant terms.
- Windows native test execution and the owner's desktop acceptance are separate
  evidence; the cross-build above is not native runtime verification.

## 2026-12-09 — Evening development evidence

### Repository baseline and reviewed Ollama inference

The clean development checkout fast-forwarded from `55150f9` to `0bff0b5`.
The change was roadmap-only. PR #73 at `f792719` is already an ancestor
and needs no separate merge. PR #75 at `1d16571` proposes a Markdown renderer
patch. PR #76 at `f0941f5` is roadmap-only. The adaptive analysis branch at
`4fe4114` diverged at `55150f9` and the initial Git merge simulation was
conflict-free. That result establishes textual compatibility.

The Ollama adapter previously validated the reply identity against the request
after streaming the answer. This rejected an otherwise successful call and
dropped its result before settlement. The reviewed adapter now leaves outbound
model and destination checks at the existing broker boundary and returns the
identity as supplied by Ollama. A missing or blank identity leaves the existing
answering-identity field empty. The requested model remains in the selected or
admitted binding. Identity-only frames participate in attribution. Each line is
decoded once, and errors stop consumption. Reviewed Ollama requests also use
the configured bearer credential when applicable under the existing TLS rule.
No mapping between aliases and model weights is inferred.

PR #77 at `f9879e5` was reviewed as a candidate. Its native Ollama change was
adapted to handle absent metadata and authenticated Ollama Cloud connections.
Its direct DeepSeek adapter change was adapted to reuse the existing
authenticated request framing and strict response parser. The fixture
verifies that model and destination substitution send neither the question nor
the credential, then checks the exact approved request and its usage response.
The progressive workspace fixture runs through both routed and legacy Ollama
paths and confirms that every accepted finding records the reported identity
while the wire sends the reviewed model.

Linux x86_64, Rust/Cargo 1.97.1, isolated temporary profile per test command.

| Command | Passed | Failed | Ignored |
| --- | ---: | ---: | ---: |
| `cargo test --locked --workspace` at `0bff0b5` | 3,284 | 0 | 15 |
| `cargo test --locked -p rc-llm reviewed_` before production edits | 3 | 2 | 0 |
| `cargo test --locked -p rc-llm` with the correction | 68 | 0 | 8 |
| `cargo test --locked -p rcommander --lib model::chat::tests::remote_workspace` | 5 | 0 | 0 |

The test-first failures reproduced the reported Ollama rejection and the
missing reviewed DeepSeek path. The corrected fixtures cover casing, version,
upstream identity, identity-only frames, absent and blank identity, successful
usage, provider errors, cancellation, and exact single-request dispatch.
The full final matrix and desktop checks are recorded separately. No paid
inference was run. One coding agent performed the implementation and review.

### Composer selection and scoped disclosure

The composer keeps its local or remote model selection after Send and after
a declined review. Its model selector, active request target and reported
answering model are separate. A completed answer without an identity shows
the requested target and an unknown answering model. Relaunch starts in local
mode and retains the two saved bindings, as specified by CM.2a.

Each Send still resolves the current binding and applies the existing
disclosure policy. An ordinary text question can use an applicable standing
profile permission. A request without an applicable permission opens its own
review and still excludes unreviewed local context. No approval is persisted
by switching models. The decline message points to the local selector.

The test-first composer fixture failed because declining a request replaced
the remote selection with the local binding. After the fix,
`cargo test --locked -p rcommander --lib chat` passed 259 with zero failures
and one ignored live edit on Linux, Rust 1.97.1. The fixture exercises the
floating window and embedded pane in English, Czech and Arabic, with Send
and Enter, a decline, an approval, a separate review for a second question,
65 tokens charged on the approved request, and the explicit return to local.

### UX.3b responsive Markdown renderer

PR #75's table width and horizontal scrolling approach was retained. Mixed
inline formatting now uses a single layout job between links, which keeps
punctuation and styled runs on the same line until they need to wrap.
Links retain keyboard interaction and wrap as well. Lists and quotes keep
an indented body. Fenced code and diagrams use their own horizontal scroll
area. The existing per-response parsed Markdown cache and original-text
copy paths are reused by the chat. The renderer is shared with help and
Markdown preview.

The test-first geometry fixture expanded a 244-point viewport to 1,756.1
points. The corrected fixture verifies that the transcript fits at narrow
and wide widths, reflows at resize, and keeps content after the table and
diagram. `cargo test --locked -p rcommander --lib markdown_view` passed 10
with zero failures or ignores on Linux and Rust 1.97.1. The tests include
English, Czech and Arabic content, a long unbroken link, unfinished streamed
markup and verbatim code copying. egui 0.37 lacks full bidirectional text
layout. This geometry fixture does not establish correct Arabic shaping or
owner acceptance of scroll position and live resize on both desktops.

### Integrating PA.1–PA.3 and the reviewed transport budget

The adaptive budget branch at `4fe4114` was integrated with the verified
chat changes. The only merge conflict was concurrent appends to this status
file. Both evidence records were retained. At the merge boundary, a
262,144-token model could assemble a request that the existing 64 KiB
reviewed JSON limit refused. A 67,623-byte synthetic workspace test failed
with zero coverage before the correction.

The transport limit now feeds the existing range and synthesis assembly
as a separate message-byte allowance, with room for JSON encoding and
envelope fields. Large local windows still use the adaptive source sizes.
The broker continues enforcing the exact serialized request limit. No
permission or byte limit was raised. The conservative JSON estimate can
produce smaller remote ranges than the wire would have fit for plain text.

The post-integration `cargo test --locked -p rcommander --lib chat` passed
269, failed zero and ignored one on Linux and Rust 1.97.1. The wide-context
fixture reached the final byte via bounded requests. PA.3a model-led
completion and continuation remain pending.

### Provider generation telemetry and bounded local acceptance

The test-first throughput check reproduced the use of provider-call wall
time as a generation denominator. Chat now uses provider-reported generation
duration with reported generated-token counts. Unmeasured speed stays
unknown while streaming or when a completed round lacks the necessary
measurement. Ollama supplies separate prompt and generation durations.
The existing waiting status distinguishes provider activity, reasoning and
visible text, with inactivity still measured from the last provider event.
No reasoning-token count is inferred from Ollama's generated-token total.

`cargo test --locked -p rcommander --lib chat` passed 269 with one ignore
and no failures. `cargo test --locked -p rc-llm` passed 68 with eight live
ignores and no failures. The provider timing fixture confirms the units
and keeps reported token counts intact.

A separate bounded loopback run used GGUF Gemma 9B Q4_0 at 8,192 effective
context. Ollama reported zero GPU bytes immediately after warmup. A later
run showed that Ollama can reload with default GPU placement when per-call
options differ, so the warmup alone does not establish placement for all
analysis calls. With the opt-in
`rc-runtime --test analysis_live` harness and a 512-token cap per call,
three ranges covered 12,420 synthetic Czech bytes and one final stage
finished with `stop`. The provider counted 5,563 input and 166 generated
tokens in 20.3 seconds wall time. The separate cold-load request reported
22.99 seconds load and 3 tokens in 0.299 seconds of generation. The original
harness summary printed the number of synthesis stages as the range count.
The per-range log provides the three verified spans. The harness now reports
the actual range count, rejects non-loopback or nonlocal models and records
per-call generation time and time to first visible text. The 36,352-byte
C# scenario and resource measurements on the reference notebook remain open.

The final CPU-only run used the `3e0a426` workspace test executable and an
isolated loopback wrapper that fixed 8,192 context, four CPU threads and
zero GPU layers on each request. Ollama reported zero VRAM after every
exchange. With a 512-token cap per request, three ranges covered all
12,420 bytes, followed by one final stage with `stop`. The test passed in
226.3 seconds. Ollama reported 5,656 input and 205 generated tokens. First
visible text took 12.9–79.5 seconds per call and active generation was
5.13–6.33 tokens per second. The Gemma runner peaked at approximately
10.9 GiB resident memory and averaged about four CPU cores on the Ryzen 9
5950X host. This measures the pinned local configuration and synthetic
transcript. The detailed 36,352-byte C# workload and older notebook
remain separate acceptance checks.

### PA.3a direct chat Auto mode

The recording test found that configuring local direct chat's reasoning
or working window silently added a 1,024-token generation limit. Chat had
already used provider defaults when the generation profile was empty. Both
paths now use the provider default when there is no configured or reported
output limit. A verified working window still constrains the prompt.
Explicit output settings reach both workers. The generation fixture first
failed with `Some(1024)` and then passed with the field omitted.
`cargo test --locked -p rcommander --lib generation_` passed all seven tests.

The routed dispatcher still uses its 1,024-token starting allowance for
ordinary chat and serializes the admitted cap. It reserves prompt plus
output through the quota ledger before dispatch and settles reported usage
afterward. The adapter sends a positive `num_predict` for Ollama or
`max_tokens` for the OpenAI-compatible adapters only when supplied. The
adaptive analysis budget still uses the 4,096-token starting ceilings for
ranges and intermediate stages, the 16,384-token upper bound, context and
provider/owner limits. The range and synthesis retry paths can increase the
allowance a bounded number of times, subject to fit and admission. These
retry paths regenerate a stage. PA.3a's answer-preserving continuation,
resource-aware routed Auto limit, and removal of derived answer-size
ceilings remain open. The owner's interrupted long synthesis was not
reproduced against the exact provider and settings.

### UX.3c settings window sizing

Options, Button Bar and View Modes use their previous fitted defaults on
first opening. egui remembers user geometry under the existing window IDs.
The minimum leaves room for the controls, the current viewport bounds the
maximum, and content scrolls above the fixed footer. The regression fixture
first observed unchanged dimensions when dragging the edge. It now grows
and shrinks the Options window, reduces the available screen, checks both
footer buttons and confirms the settings draft remains unsaved and intact.
`cargo test --locked -p rcommander --lib ui::dialogs` passed all 17 tests.
The wider complex-dialog audit and native desktop visual checks remain open.

### UX.3c native chat placement

The embedded and workspace chat now offer an eframe native child viewport.
It renders the shared composer and transcript over the existing Model and
ChatUi. During detachment the originating panel's file view is available.
Closing the child or returning through its button restores the original
placement. The transcript carries its vertical offset between placements
when the reader is above the bottom. Placement changes do not replace the
running job or request disclosure again.

The application UI fixture first failed because the detach control was
absent. It now confirms that detaching reveals the file panel and preserves
draft, selection and conversation. A running-turn fixture confirms a
single provider dispatch, completion after returning, and the unchanged
draft. `cargo test --locked -p rcommander --lib chat` passed 272 with zero
failures and one ignore on Linux and Rust 1.97.1. OS-level checks are
recorded separately.

### Linux native acceptance and Markdown smoke update

The debug application ran against an isolated X11 server and temporary
profiles. X11 enumerated distinct top-level windows for RCommander and
RCommander Chat. The chat window moved and resized from 850 × 620 to
720 × 510, and the original right panel kept its listing and selection.
The window-close event and the explicit return button each brought back
the embedded conversation with its draft intact.

A separate loopback Ollama fixture accepted one approved request for
`fixture:cloud`, with provisional text followed by a delayed completion.
Closing the native window during the delay restored the embedded Stop
control, and the same request completed there with answering identity
`Canonical-Fixture`, 12 input tokens, 9 generated tokens and 1.5 tok/s.
A second fresh Send opened a new disclosure review. Declining it kept the
draft and did not add a request. KWin on the isolated Linux X11 display
maximized the native window to 1600 × 976 and restored it to 850 × 620.
Native Windows and physical multi-monitor and mixed-DPI acceptance remain open.

The initial workspace and all-target suites at `72905dc` each stopped on
the same Markdown smoke test (3,297 passed, one failed, 16 ignored before
the failure). It expected the bold word to have its own accessibility
widget. The assertion now checks the full, correctly spaced sentence in
one label and still requires the raw Markdown markers to be absent.

### Craft and document-capability source review

PR #76's roadmap was incorporated through `d897e57`. The current gateway
source at `145a4f1c` verifies the four stdio tools. The launcher source at
`0d3803fe` shows app-level access and the generation of its allowed-app
registry. The gateway list describes entries in that registry and its own
started child connections. It is not a complete installation inventory.
An app-scoped search only starts that app if needed. An unscoped search
can start every listed child and therefore does not suit low-resource
background discovery. [Gateway source](https://github.com/storytold/craft-ai-integrations/tree/145a4f1c9c6bdee4dc08fea5b7f8396ca11940f3/crates/app/ai-mcp) · [Launcher access source](https://github.com/storytold/craft-launcher/blob/0d3803fe5ab55e6e173e41712cda775cf4842ea3/crates/native/src/agents_access.rs)

The generic call resolves the live child tool name then forwards arguments.
RCommander must still authorize the nested operation and its scope. The
gateway defaults the child call deadline to 600 seconds with a 3,600-second
maximum. Losing a reply marks the connection closed; replacing it or
dropping the gateway can kill the child and discard unsaved state. Neither
timeout nor transport closure establishes whether a mutation took effect.
The launcher publishes checksum files and platform-specific packages.
[Child transport](https://github.com/storytold/craft-ai-integrations/blob/145a4f1c9c6bdee4dc08fea5b7f8396ca11940f3/crates/app/ai-mcp/src/apps/child.rs) · [Official downloads](https://github.com/storytold/craft-launcher/blob/0d3803fe5ab55e6e173e41712cda775cf4842ea3/README.md#downloads)

Independent app documentation confirms a CAD design session for SolidCraft,
sample headless and connected sessions for MailCraft, and notebook/page
read, write and command tools for NoteCraft. These are documentation
findings. Launcher registration, installed versions, exact live schemas
and nested permissions still need runtime checks.
[SolidCraft MCP](https://github.com/tangency-labs/solidcraft/blob/ba908dc3313d842d5fd2e65413b3d0110fb4f10b/docs/mcp.md) · [MailCraft MCP](https://github.com/UCSLabs/mailcraft/blob/c931573dc217633730d4078329da0f858efa509d/docs/mcp.md) · [NoteCraft MCP](https://github.com/AlienTechSoftware/notecraft/blob/215c3912d2b8a5a8cffc520be6d426ecc1b7c07e/docs/mcp.md)

RCommander's current PDF preview uses optional `pdfinfo` and `pdftoppm`
through a bounded, cancellable worker. Local `pdftotext` is available on the
verification host. The next document slice still needs a source-versioned
page-text contract shared with progressive analysis, including encrypted
and scanned documents. The Craft connector, install flow, and synthetic
invoice-to-report acceptance remain planned.

### Same-revision local matrix

The corrected tree at `3e0a4265d0ade00a43358243e48879935a081d0e` passed
the requested local gates on Linux x86_64 with Rust/Cargo 1.97.1 and separate
temporary test profiles. Workspace tests passed 3,321, all-targets tests
passed 3,298, both with zero failures and 16 opt-in ignores. Formatting,
workspace Clippy with warnings denied, Linux release build and Windows GNU
workspace cross-check and release build all exited zero. The locale crate
passed 83 tests and the application key validator passed five, with no
failures or ignores. All three top-level locale packs match their crate
copies. See [the evening handoff](DevelopmentHandoff.md) for precise
commands, executable paths and owner acceptance still pending.

### PA.3a answer-preserving continuation

The previous slice left the failure in place and named it: a stage that reached
its output allowance kept only a wider allowance and a regeneration, so the two
different situations — "there is nothing to preserve" and "there is most of an
answer" — were the same request with a different number. The owner's long
synthesis produced a detailed answer that stopped mid-row, and the only visible
outcome was a failure message.

**What changed.** `rc_runtime::answer_continuation` is the shared core: it reads
a finish reason once (`classify`), reads where an answer stopped from its own
Markdown (`Boundary`: open fence, table row, trailing character class), joins a
continuation onto the text already accepted (`append`), and bounds how many
continuations one answer may have by attempts, progress and repetition.
`SynthesisFailure::OutputLimited` now carries the text the
stage wrote, and `ComposedAnswer` reports the text the owner receives plus a
`ContinuationRecord` saying how it was assembled and, when continuation stopped
short, why. Both the consolidation composer and an ordinary chat round use that
same core.

Three decisions were measured rather than assumed.

- *Deduplication is deliberately weak.* An echo that begins a line is treated as
  a repeat from 8 characters; an inline one must reach 32, because "the
  document" can end one clause and begin the next and deleting it would lose
  real text. Below either threshold the answer keeps a visible repeat rather
  than risk removing content that was meant to be there.
- *Nothing is inserted at the join.* A model asked to continue at character
  level emits the boundary space itself, so inventing one would weld a space
  into the middle of a split word. `Boundary::trailing` reports the case instead
  of guessing at it.
- *The repetition guard runs before the join, not after.* A guard that notices a
  repeat afterwards has already written it, and the owner would read the same
  sentence twice.

**Order of attempts.** A complete answer is accepted. A stage that stopped at
its allowance *having written something* keeps that text and is continued at the
same allowance, carrying the tail of its own answer as an assistant turn. A
stage that stopped having written nothing — the allowance went to reasoning —
keeps the previous behaviour, a wider allowance within `SynthesisRetry`, because
there is nothing to preserve. A provider failure during a continuation keeps
what arrived and states the reason.

**Bounds.** `MAX_CONTINUATIONS` is three for a synthesis answer and two for an
ordinary one. These bound *requests*, not answer length: a model that keeps
stopping is not going to finish, and each attempt is a metered request. Progress
and repetition end the answer earlier. An explicit generation ceiling the owner
configured is a decision, so the composer disables continuation under
`user_output_cap` and an ordinary round returns unchanged — the answer is kept,
said to be short, and not extended past what the owner authorized.

**What the owner sees.** The transcript line stays one answer. A continued answer
ends with a sentence saying it was continued after the provider reached its
output limit, or that the limit was reached again so the end may still be
missing, plus the reason continuation stopped. Because the note is part of the
line, a copied answer carries it. When continuation carried the answer to its
end the limit message is withdrawn — the answer arrived — and `Retry synthesis`
is not offered; when it did not, both remain and `ProgressiveSession::synthesis_partial`
keeps the text so `WorkspaceSynthesis::continue_in_stages` finishes *that*
answer instead of composing the findings again.

**Accounting.** Each continuation is a separate request through the caller's own
dispatch or round closure, so it is admitted, reserved and settled on its own:
nothing is billed twice and no continuation skips admission. `Receipt::absorb`
sums a turn's requests so the metered note reports what the whole answer cost,
and marks the total as reserved when any request's usage was unstated.

**Supported surfaces.** Progressive analysis and final synthesis; ordinary chat;
routed chat through the same round closure. A reviewed remote grant and a
progressive pass are not continued by the ordinary path: each owns its answer
and the request budget its review approved.

**Tests.** 27 new tests. The shared core covers normal text, a split word, a
dropped boundary space, a Markdown table (no second header), an open and a
closed fence, pipes inside a shell block, Czech and Arabic, verbatim repetition,
two stalls and the attempt bound. The composer covers preservation instead of
regeneration, an unchanged allowance, a real detail level assembled across
bounded requests above the old 4,096-token ceiling, a continuation inside a code
block, cancellation, a provider failure during a continuation, repetition, the
owner's limit, window fit, and that the accepted findings survive. The
application covers the ordinary round, the own-limit refusal, the bound, and the
receipt summation. Two expectations that encoded the old behaviour were replaced
with assertions of the intended one: the recovery is now a continuation at the
same allowance rather than a retry with a larger one, and a failed answer is now
kept rather than discarded.

| Command | Result |
| --- | --- |
| `cargo test --locked --workspace` | 3,365 passed, 0 failed, 16 ignored |
| `cargo test --locked --workspace --all-targets` | 3,342 passed, 0 failed, 16 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo fmt --all --check` | Exit 0 |
| `cargo test --locked -p rc-i18n` | 83 passed |
| `cargo test --locked -p rcommander --test i18n_keys` | 5 passed |

**Live continuation evidence.** The opt-in harness
`crates/rc-runtime/tests/analysis_live.rs` was run against an already-installed
local `gemma:latest` (Gemma 9B Q4_0, reported zero VRAM, effective context 4,096
tokens) on Linux x86_64 with a 96-token per-request cap, which is small enough
that the answer cannot finish in one generation. It covered a 12,420-byte
synthetic Czech transcript in eight contiguous ranges and then consolidated.
The stage log is the evidence: `stage File attempt 0: output<=96` returned
`length`, and `stage File attempt 1: output<=96` returned `stop`. The second
request asked for the **same** allowance, which is what distinguishes a
continuation from the previous wider-allowance retry; `CrossSource` repeated the
same pair. The run used 9,430 prompt and 716 answer tokens over 60.9 seconds, and
active generation measured 5.1–16.6 tokens per second. Two earlier runs of the
same harness are recorded too: one with a 320-token cap finished inside the cap
(`Final`, `stop`, 421 answer tokens, 54.2 seconds), and the fixture needed a
warmup request added because `/api/ps` reports an effective context only for a
loaded model.

This is a real finish reason and real continuation on a modest local model. It is
not the owner's own 245,353-byte `dialogs.rs` workload under the exact provider
configuration, and it is not the reference Core i5 notebook. Both remain open.

**Known limits.**

- The join is a measure, not a proof. It cannot reconstruct a boundary the
  provider neither echoed nor continued exactly, and a short legitimate repeat
  is kept.
- A continuation re-sends the conversation or the evidence tail, so it costs
  input tokens even though it never regenerates accepted output. The composer
  drops the stage payload when keeping it would starve the answer's own tail.
- Ordinary chat does not yet offer a manual Continue action: the automatic bound
  is the only one, and an answer that reaches it is reported as output-limited
  with its text intact. The session-level retry exists for a synthesis only.
- The Arabic bidirectional layout, Windows native acceptance and the reference
  Core i5 notebook remain untested, as recorded below.

### UX.3d.1 shared document structure and PDF page text

The handoff named versioned PDF page extraction as the next document slice. This
is its foundation, and deliberately only its foundation: the structure both the
preview and AI-assisted reading need, plus a bounded PDF text reader on top of
it. Nothing is wired to a surface yet, so no capability is claimed beyond what
the tests exercise.

**What was reused.** `rc-viewer::pdf` already runs an optional Poppler program
through a found-on-`PATH` lookup, a deadline, and a child killed on timeout or
cancellation. `pdf_text` uses exactly that discipline with a different program;
`program` and `run` were made crate-visible rather than copied. The source
revision reuses `rc_core::checksum::hash_file`, a streaming SHA-256, so naming a
document never loads it. No new dependency was added.

**The contract** (`rc-viewer::document`) is provider-independent and
format-independent on purpose:

- `LogicalLocation` is a place, not an offset: `Page { number, pages }`,
  `Slide { number, slides }`, `Section { number, sections, heading }`, and
  `SheetRange { sheet, first_cell, last_cell }` carrying the cell names a
  spreadsheet shows. `id()` gives a stable key (`page-12`, `Sheet2!A1:F50`) for
  source-versioned evidence, and `unit()` names the localisation key a surface
  renders.
- `Coverage { extracted, total }` is measured. A document whose total is unknown
  is never complete: an incomplete extraction must not look complete because the
  total was missing.
- `Source { path, bytes, format, revision }` names the exact revision, and a
  private `Stamp` (length and modification time) detects a document changing
  during a run without reading it again.
- `Unsupported::OcrRequired` is the honest statement about a document with no
  text layer. It is a different fact from "the document is empty", and it keeps
  OCR a separate optional capability rather than a dependency of reading a PDF.

**The PDF reader** (`rc-viewer::pdf_text`) opens a document for its revision,
page count and encryption state, then reads one page at a time into a bounded
buffer. `pdfinfo` is required alongside `pdftotext` — both come from the same
optional Poppler package, and a page count cannot be had from `pdftotext` alone
without reading the whole document. Encryption is detected before any text is
read and reported as `Encrypted`, not `Malformed`. A page range that names pages
the document does not have is refused rather than clamped, and a range's
coverage total stays the document's page count so a range read says it is a
range.

**Tests.** 18 new tests, all in `rc-viewer`. They include a synthetic PDF written
by the fixture itself — so the document Poppler is asked to read is visible in
the test rather than committed as an opaque binary, with a real cross-reference
table computed from byte offsets — and they run against the real Poppler
installed on the verification host (25.03.0). Covered: a two-page extraction
with text on one page and no text layer on the other; a page range reporting
partial coverage; a document with no text layer anywhere reporting `OcrRequired`
while keeping its page locations; an out-of-range page refused for `0`, `n+1` and
`u32::MAX`; a malformed document; cancellation before and during a read; and a
document that changes between opening and reading. The extraction tests state
Poppler as a precondition rather than skipping silently, and they executed here.

| Command | Result |
| --- | --- |
| `cargo test --locked --workspace` | 3,383 passed, 0 failed, 16 ignored |
| `cargo test --locked --workspace --all-targets` | 3,360 passed, 0 failed, 16 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo fmt --all --check` | Exit 0 |
| `cargo test --locked -p rc-i18n` | 83 passed across its binaries |

**Known limits.**

- One pre-existing test, `model::chat::tests::workspace_checkpoint_detects_changed_unread_bytes_before_resuming`,
  failed once in a full run with *lock acquisition failed because the operation
  would block* and then passed three times in isolation and in the next full
  run. It is a concurrency-sensitive test unrelated to this slice, and it is
  recorded rather than papered over.
- No surface uses the extraction yet. The preview still renders pages through
  `render_pdf_page` and does not read text; the progressive analysis still reads
  text files only. Wiring them to one extraction is the next slice, and it must
  provide progressive analysis by page or bounded page fragment.
- DOCX/ODT, XLSX/ODS and PPTX/ODP extraction are not started. The contract has
  their location variants, which is not the same as having their parsers.
- Encrypted-PDF detection is verified from `pdfinfo` output parsing only; a real
  encrypted fixture was not produced, because generating one requires an
  encrypting writer.
- OCR is not implemented and is not a dependency. A scanned PDF reports that OCR
  is required and stops there.

### UX.3d.2 the shared document extraction reaches a workflow

The previous slice built the extraction and nothing used it, which left a live
defect rather than merely a missing feature: a selected PDF went to the byte
reader, so a model was handed a stream of compressed object syntax and invited to
reason about it. The owner's request — select a PDF, ask the model to read,
summarize, find, analyze pages and explain it with attributable page references —
was not answerable at all.

**What changed.** One transport now serves both vocabularies.
`ToolRound::with_original_readers` splits the turn's approved sources by what
their own bytes are — magic first, the extension only to name a container that
has no extractor yet — and offers `read_selected_text` for the text files and
`read_document_pages` for the documents, each naming only its own spellings. A
set holding both offers both; a document-only set offers only the page reader.
`read_selected_text` therefore cannot reach a PDF at all, which is the defect
that is now closed rather than reported.

`read_document_pages` answers in the document's own vocabulary: 1-based pages, at
most 32 pages and 8 192 bytes per call, a revision on every result, the page
numbers covered, whether each page had a text layer, and an explicit `next_page`.
It opens each document once per turn, so ten page reads hash the file once and
every page of one turn belongs to one revision or the read fails with
`viewer.document.changed` rather than silently re-attributing. A page larger than
one payload is refused instead of being split, because a fragment presented as a
page is the one thing a page reader must not do.

**Missing dependency handling.** `DocumentError::MissingTool` now carries the
`Component` that is absent rather than an opaque flag, and `CapabilityGap` turns
it into what the owner has to obtain. A zipped Office format reports a missing
Office extractor, not a missing PDF reader. Encrypted and damaged documents are
deliberately *not* gaps, because installing something would not help them, so no
surface offers an install to solve them. Advice is a key and a package name;
nothing installs anything.

**Executable resolution.** `program` was split into a pure `resolve(name, path)`
pinned by a test: only absolute `PATH` directories are searched, so a relative
entry cannot substitute the executable that reads the owner's document. The test
does not mutate the process `PATH`, which would have raced every other test in the
crate.

**Preview.** The F3 preview now shows the rendered page and, behind a toggle, the
same page's text layer from the same extraction the agent reads. That is what
makes an agent's "page 12" finding checkable by the person reading it. The
document is opened once for the preview and kept; the open and each page read run
on workers, so a large or slow document never blocks the window.

**Tests.** 14 new tests, all executed against the real Poppler 25.03.0 installed
on the verification host, on synthetic PDFs the fixtures write themselves.
Covered: magic-byte classification against the extension (`report.docx` is a
document, `archive.zip` is not, a PDF named `.txt` still is); the offered tool
list naming exactly the approved spellings; a real page read carrying its
revision and page number; a page with no text layer distinguished from an empty
page, and a text-free range reporting OCR rather than an empty document; a range
bounded by bytes and by pages with `next_page` continuing immediately after it;
page order with none invented or filled; every unapproved spelling, argument or
page refused; an unopenable document reporting its own reason; the gap-versus-error
distinction; a document that changes mid-turn; the production offer path
(`with_original_readers`) serving a PDF as pages and refusing it as bytes; a
document-only selection offering no byte reader; and the executable-resolution
rule.

| Command | Result |
| --- | --- |
| `cargo test --locked --workspace` | 3,397 passed, 0 failed, 16 ignored |
| `cargo test --locked --workspace --all-targets` | 3,374 passed, 0 failed, 16 ignored |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo fmt --all --check` | Exit 0 |
| `cargo build --locked --workspace --release` | Exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | Exit 0 |
| `cargo build --locked --release --target x86_64-pc-windows-gnu -p rcommander` | Exit 0 |
| `cargo test --locked -p rc-i18n` | 83 passed |
| `cargo test --locked -p rcommander --test i18n_keys` | 5 passed |

**Known limits, stated because they are not done.**

- **Progressive analysis still reads text only.** A PDF is readable by the
  *direct* agent path and by the preview; the progressive scheduler still works on
  byte ranges through `TextTarget`, and connecting page-based documents to it is
  the next slice. The mapping that avoids a parallel reader is a derived,
  app-owned text projection with a page map, so the existing byte-range
  checkpointing, coverage and synthesis keep working unchanged while a finding
  still resolves to a page.
- The remote reviewed grant path (`crates/rcommander/src/model/chat/remote/`) has
  not been given the document reader, and its request budget still owns its own
  turn. Same boundary as PA.3a.
- Office extraction is not started. The contract has the location variants and
  the reader reports the gap; there is no parser.
- The preview text view has no automated UI test. It compiles and the extraction
  under it is tested, but "the toggle shows page N's text" is not asserted by a
  fixture, and that is recorded rather than implied.

### PA acceptance status after this session

PA.3a remains as verified in the previous session and is unchanged. PA.4 and the
repeat of the owner's original detailed `dialogs.rs` analysis were **not**
executed, and the blocker is concrete rather than an omission:

- The configured Strata connection (`strata-local-1`, `http://127.0.0.1:8080`,
  startup program `/home/sa-admin/.local/bin/strata`) exists in the settings but
  nothing is listening on that port, so the exact provider configuration the
  owner's run used is not available in this session.
- The workload is ~245 KB (`crates/rcommander/src/ui/dialogs.rs`, 245,757 bytes
  today) or the pinned 449,803-byte
  `crates/rcommander/src/model/chat.rs` at `fd5695b`, which is available in git
  history. At the local model speeds measured last session (5–16 generated
  tokens/s) that is many hours of inference, and no such budget was authorized.
- Starting the configured engine, or consuming hours of local inference, is not
  something this session did on its own initiative.

What *is* available for that work and was confirmed: the pinned revision exists
in the repository, and the byte figures in the plan are reproducible from it.

### Linux mounted-volume selection

The owner tested on Linux and found the drive selector showing one external volume where several
were mounted. This machine reproduces it exactly, which makes the fix verifiable rather than
hypothetical.

**The cause.** Membership was decided from the display label. An unlabelled filesystem fell back to
its mount path as its label, and a mount path begins with `/`, which is precisely what
`linux_pickable` rejected as "path only". The label therefore answered two unrelated questions —
how a volume is shown and whether it exists at all — so every unlabelled disk disappeared, including
the root filesystem. A second rule hid everything whose filesystem type began with `fuse`, which on
this host is every NTFS volume.

**What changed.** `rc_core::mounts` (new) is the inventory layer: it parses `/proc/self/mountinfo`
with `/proc/mounts` as the fallback, decodes the octal escapes that keep `/mnt/My Disk` from naming
a directory that does not exist, and classifies each entry from its filesystem type and mount point
alone. `/etc/fstab` is parsed but is deliberately not an input — a promise to mount is not a mounted
filesystem, and the parser exists so a future surface can show those *as configured*.

Rules that are now stated rather than implied: the root filesystem is offered; `proc`, `sys`, `dev`,
`run` (except `run/media`), snap images, container overlays, cgroups and firmware are not; FUSE is
judged per type, so `fuse.sshfs` and `fuse.rclone` are data and `fuse.gvfsd-fuse` is not; device
mapper, LVM, Btrfs subvolumes and md are storage whatever their source spelling; several mount
points on one device all survive because a mount point is the identity; and removable is decided by
`/media` and `/run/media` only, because a mount point says where something is mounted, not whether it
can be unplugged.

**Performance.** `selector_entries` asks every volume for its free space, and a network mount that
has stopped answering would block the frame it appeared in. `VolumeCache` holds one reading behind a
three-second interval; the rendering path reads the cache, an explicit refresh and opening a volume
invalidate it, and both selectors use the same policy so a volume cannot be reachable from one and
missing from the other.

**Verified on the real inventory.** Ten volumes offered, where the previous rule offered none of the
nine unlabelled ones:

`/`, `/mnt/DATA2_2TB`, `/mnt/DATA3_10TB`, `/mnt/DATA_4TB`, `/mnt/EXTERNAL`, `/mnt/PROGRAMMING`,
`/mnt/SHARED`, `/mnt/VM2_SSD_500GB`, `/mnt/VM_SSD_240GB`, `/mnt/WINDOWS`.

### Parent directory row

The owner wants the way up to be the first row of the list rather than a button above the panel. The
mechanism already existed behind `show_parent_entry`, which defaulted to off; it is now on for a new
profile, the row carries the up glyph rather than a plain folder, and the redundant Up button yields
to it while returning when the row is hidden.

Two defects in that mechanism surfaced once it became the default.

- A root inserted an **empty-path** parent row. It looked actionable, was reachable by keyboard and
  navigated nowhere. The row now appears only where a parent genuinely exists, so a plugin, archive,
  Git or remote location gets one only when its own locator has an ancestor and no local parent is
  ever invented.
- A fresh listing put the cursor on row zero, which is now the row itself: entering a directory left
  the cursor already on "go back", so the first Enter would leave again instead of opening the first
  file. A freshly read listing places the cursor on the first real entry, and `Home` does the same
  while leaving the row one step above, so `Home` and `End` remain symmetric about the content.

**Existing profiles.** The owner's settings file stores `show_parent_entry = false`, and that cannot
be distinguished from a deliberate choice — `Display` serialises every field and `#[serde(default)]`
only fills what is missing. Overwriting it would be the silent override the assignment forbids, so it
is left alone and the option became reachable instead: the Show menu gained **cm_ParentRow**, which
applies immediately to both panels, and the setting is documented here and in the handoff.
**A user upgrading from an earlier build enables the row from that menu.**

**Tests.** Nine new parent-row tests (first by default, keyboard reaching the row and leaving it,
per-panel independence, exclusion from selection and operations, an existing profile keeping its
value and changing it in one command, no row at a root, the up glyph) plus three listing tests (a
root gets no row, the row survives sorting, masks and hidden-file filters) and four mount-inventory
groups covering root, labelled and unlabelled internal volumes, a separate `/home`, external storage,
a network filesystem, sshfs and other FUSE, LVM and device mapper, Btrfs subvolumes, escaped paths
with spaces, snaps, proc/sys/dev, duplicates, several mount points on one device, and an unmounted
fstab entry. Twenty existing tests assumed row zero was the first file; each was re-pointed at the
real behaviour rather than weakened.

| Command | Result |
| --- | --- |
| `cargo test --locked --workspace` | 3,423 passed, 0 failed, 16 ignored |
| `cargo test --locked --workspace --all-targets` | 3,400 passed, 0 failed, 16 ignored |
| `cargo build --locked --workspace --release` | Exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | Exit 0 |
| `cargo build --locked --release --target x86_64-pc-windows-gnu -p rcommander` | Exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo fmt --all --check` | Exit 0 |
| `cargo test --locked -p rc-i18n` | 83 passed |
| `cargo test --locked -p rcommander --test i18n_keys` | 5 passed |

**Known gaps.** Native Windows runtime acceptance is not claimed: the Windows figures are a
cross-check and a cross-build. The mouse double-click on the `..` row is exercised by the same row
handler a directory uses — `ClickKind::Open` reaches the same `model.enter()` — but no UI fixture
synthesises a double click, so that gesture is asserted at the model layer only. Progressive PDF
analysis, Office extraction, TR.1 and TR.2 were not started this session; they are the next slices
and are recorded in the handoff rather than implied to be in progress.

### Downloadable Windows test build

The owner takes a build to work, so the repository's own portable workflow was run on the exact
branch head rather than leaving a cross-build as the only Windows evidence.

| Item | Value |
| --- | --- |
| Workflow | `windows-portable.yml`, run [48406231605](https://github.com/afrowaveltd/RCommander/actions/runs/48406231605), `workflow_dispatch` |
| Source commit | `b00f47abfbc1c3d00c23d03ae08ff194dc916423` — both usability corrections included |
| Result | `conclusion=success`, 19m52s |
| Artifact | [windows-test-51](https://github.com/afrowaveltd/RCommander/releases/download/windows-test-51/RCommander-Windows-x64.zip) — `RCommander-Windows-x64.zip`, 14,490,969 bytes, SHA-256 `d8f82afba96cc542185b4e9d39c137124a4e0d9796b06395f63580cc13b0b159` |

The archive was downloaded and opened here rather than taken on trust: it contains a 34,825,216-byte
`rcommander.exe` that `file` identifies as `PE32+ executable for MS Windows 6.00 (GUI), x86-64`, and
the `locales/`, `Docs/`, `themes/` and `prompts/` trees including the EN/CS/AR packs with this
session's keys. The release body names the same commit.

This is a downloadable test artifact, not a release: it is a pre-release, unsigned, and it was
**not executed on Windows here**. Running it is the owner's acceptance, and no native Windows
runtime claim is made from this evidence.

## 2026-12-09 late — SSH interoperability, honest diagnostics and host-trust correctness

### The defect, and what it actually was

The owner reported that SFTP failed during SSH key exchange against a server that works
with another SSH client, with the password suspected. It is **not** the password, and on
Linux it is not the connection code either: the real-server fixture in this repository
connects, authenticates, lists, uploads, downloads and deletes against a default
OpenSSH 10.0p2 server, and records the host key.

The defect is a **build-configuration deficiency on Windows**. `ssh2 = "0.9"` selects
libssh2's crypto backend at compile time; without the `openssl-on-win32` feature it uses
Windows CNG, and in the vendored libssh2 1.11.2 (`libssh2-sys` 0.3.4) `wincng.h` sets
`LIBSSH2_ED25519 0` and leaves `LIBSSH2_ECDSA 0` unless an opt-in define is added. What is
left is finite-field Diffie-Hellman key exchange:

| Client offer (WinCNG backend) | Server offer (default OpenSSH 10.0p2) |
| --- | --- |
| `diffie-hellman-group-exchange-sha256`, `group16-sha512`, `group18-sha512`, `group14-sha256` | `mlkem768x25519-sha256`, `sntrup761x25519-sha512`, `curve25519-sha256`, `ecdh-sha2-nistp256/384/521` |

The intersection is empty, so the handshake fails before any credential is sent. Measured
here, with a real server and the same failure condition forced from the client side:

```
A default-preferences   : HANDSHAKE OK                  auth ok
B DH-only (WinCNG offer): HANDSHAKE FAIL code=Session(-5) msg=Unable to exchange encryption keys
```

`LIBSSH2_ERROR_KEX_FAILURE` is exactly "the connection terminated during key exchange".
The Windows portable workflow already installs vcpkg OpenSSL "so SFTP has OpenSSL"; that
had no effect while the backend was CNG. `rc-remote` now selects the OpenSSL backend for
the MSVC Windows target, and `SshCapabilities::probe()` reports what the linked library
actually offers, with a test that fails on a CNG build. The `x86_64-pc-windows-gnu`
cross-check stays on CNG because it has no OpenSSL development files here; that target is
a compile-only gate and is recorded as such.

### What was implemented

| Area | Change |
| --- | --- |
| 1.2 diagnostics | `crates/rc-remote/src/ssh.rs`: `SshPhase`, `SshFailureKind` (15 causes), `SshFailure` carrying the libssh2 code and its name, the server's identification string, **this client's** offer list, and `report()` for a copyable sanitized report. The server's offer is never invented. `RemoteError::Ssh` is a new variant; the authentication throttle keys on `RemoteError::Authentication`, so only a server that received credentials can consume an attempt. |
| 1.4/1.5 trust | `crates/rc-remote/src/trust.rs`: `HostTrustPrompt` trait, `HostTrustDecision` (remember / once / cancel), `HostTrustRequest` with an OpenSSH `SHA256:` fingerprint, and `HostTrustSituation` (first use / new key type / changed). `HostKeyPolicy::Interactive` was added and is the default for a **new** profile; a profile that already stored `tofu` keeps it. The question is asked between the handshake and authentication, and a changed key pre-selects **cancel**. |
| 1.6 store | `rc-core::knownhosts` keeps one entry per (host, port, **algorithm**) and distinguishes `Trusted` / `Unknown` / `NewKeyType` / `Changed`. Saving is atomic (temp file, `sync_all`, rename). Equality ignores insertion order. A read failure is an error, not an empty store; a write failure fails the connection rather than promising remembered trust. The on-disk line format already carried the algorithm, so an older file loads unchanged — no migration needed, and a test pins that. |
| 1.9 classification | `LocalError` covers a missing key file, an unusable agent and libssh2 `ALLOC`/`FILE` during authentication; none of them counts as a rejected credential. |

### Verification

| Command | Result |
| --- | --- |
| `cargo fmt --all --check` | Exit 0 |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Exit 0 |
| `cargo test --locked --workspace` | 3,447 passed, 0 failed, 21 ignored |
| `cargo test --locked --workspace --all-targets` | 3,426 passed, 0 failed, 21 ignored |
| `cargo build --locked --workspace --release` | Exit 0 |
| `cargo check --locked --workspace --target x86_64-pc-windows-gnu` | Exit 0 |
| `cargo build --locked --release --target x86_64-pc-windows-gnu -p rcommander` | Exit 0 |
| `cargo test --locked -p rc-remote --features sftp` | 137 passed, 0 failed, 1 ignored |
| `cargo test --locked -p rc-core --lib knownhosts` | 15 passed |
| `cargo test --locked -p rc-i18n` | 68 + 5 + 10 passed |
| `cargo test --locked -p rcommander --test i18n_keys` | 5 passed |
| `cargo check --locked -p rc-remote --features sftp --target x86_64-pc-windows-gnu` | Exit 0 (compile only, CNG backend) |
| `python3 .github/scripts/test-local-sftp.py` | **6 passed, 0 failed** against real `sshd` |

The real-server fixture (`.github/scripts/test-local-sftp.py`, six scenarios, one
loopback `sshd` each) covers: trusted-host reconnect under `Strict` with no store rewrite;
a genuine key-exchange incompatibility reported as `SshFailureKind::KeyExchange` with the
libssh2 code, the server banner and the client's offer list, and no host key recorded; the
interactive policy cancelled (no connection, no store) and confirmed (connects, one
entry); a one-time approval that persists nothing; an additional host-key type treated as
`NewKeyType` and added **without** replacing the trusted key, while a different key of an
already-trusted type is still refused as `CHANGED`; and end-to-end sessions against
ed25519-only, ECDSA-only and RSA-only servers.

### Outstanding, stated plainly

* **Native Windows execution is not verified from here.** The MSVC backend change is
  compiled only by CI, and that compilation is now verified: see the downloadable build
  below. Running the client against a real server from Windows remains the owner's test.
  Selecting the OpenSSL backend has a CI consequence that was found and fixed before
  dispatching it: only `windows-portable.yml` installed vcpkg OpenSSL, so both
  `quality-gates.yml` jobs that build a crate depending on `rc-remote` would have failed to
  find it. They now install it and carry `VCPKG_ROOT` and `VCPKGRS_TRIPLET` in their
  environment.
* **Password and keyboard-interactive authentication are not covered by the real-server
  fixture**: `sshd` needs `/etc/shadow` or PAM, which needs root. Unit coverage only.
* **Keyboard-interactive authentication is not implemented** (13.2). Sending the panel
  password to the first challenge would be wrong — a challenge is not necessarily a
  password prompt — so it is left as stated outstanding work rather than approximated.
* **The interactive decision now has a dialog (13.8).** `Dialog::HostTrust` renders the
  host, port, key type and `SHA256:` fingerprint, the previously trusted fingerprint for a
  changed key, the already-trusted types for a new one, and three decisions; the worker
  blocks on a reply channel while it is open, closing the window cancels, and an answer
  with no worker waiting is discarded rather than carried to a later attempt. What is
  **not** yet verified is the whole path through a live GUI interaction: the model-level
  channel contract and the dialog rendering are tested (three model tests, one UI
  smoke test), but no automated test drives a real unknown-host connection through the
  dialog, because that needs a listening server started from the UI test process. That
  end-to-end confirmation is the remaining gap.
* **The owner's own endpoint is still the acceptance case** and has not been reproduced.
  The fixed Windows build is the test that matters there; the report from
  `SshFailure::report()` is what makes a repeat diagnosable without guessing.

### The Windows build with the OpenSSL backend

The Windows portable workflow was run on the exact branch head, because selecting the
OpenSSL backend is a build risk that cannot be measured on Linux.

| Item | Value |
| --- | --- |
| Workflow | `windows-portable.yml`, run [48418233037](https://github.com/afrowaveltd/RCommander/actions/runs/48418233037), `workflow_dispatch` |
| Source commit | `1e71b1ab10c6b93aa770742012718043d018e4bb` — includes both SSH commits and the CI dependency fix |
| Result | `conclusion=success` |
| Artifact | [windows-test-52](https://github.com/afrowaveltd/RCommander/releases/tag/windows-test-52) — `RCommander-Windows-x64.zip`, 16,176,216 bytes, SHA-256 `17b2a73aa47b20036f82ed4b05c7754785e139f218a7042f264db9096cd66d0b` |

The job's regression step ran `cargo test -p rcommander --lib model::remote::tests` and the
other Windows regression tests **before** the release build, and both passed. That step
builds `rc-remote` with the `sftp` feature on MSVC, so libssh2 was compiled and linked
against vcpkg OpenSSL successfully — which is what the backend change had to prove. The
archive was downloaded and opened here: a 39,200,256-byte PE32+ x86-64 `rcommander.exe`
plus `locales/`, `Docs/`, `themes/` and `prompts/`, and all three locale packs contain this
session's `trust.*` keys and the interactive policy name.

This is a pre-release test artifact, not a release, and **it was not executed on Windows
here**. The owner's acceptance — running it against the endpoint that failed — is the only
thing that closes the original defect.
