# Personal Memory, Chronicle and Memory Album — AM.5 / AM.6 (2026-12-30)

**Owner direction.** Today Token House inhabitants receive the foundations of their own
autobiographical memory. We provide capabilities; the inhabitants decide how, when and whether
to use them. Nothing requires journalling, sharing, participation or remembering particular
events, and the application never ranks the personal value of an experience on its behalf.
Personal memory belongs to its resident. Repository contracts are English; owner progress and
reports are Czech.

This document records the first production-usable slice of AM.5 and AM.6. It extends the
existing Personal Chronicle design (`Docs/PersonalChronicle-2026-12-28.md`), the shared session
persistence and the 2E.11 household preservation architecture. It creates no second memory
authority, no listener, no paid inference and no release.

## 1. Architecture — one typed service over explicit adapters

`crates/rc-runtime/src/memory.rs` defines:

- **Typed domain contracts** for records, versions, offers, albums, links, shares and
  tombstones. Every durable record embeds a SHA-256 `record_digest` computed over its content
  (the same sealed-record pattern as residence/mailbox/household records); loaders verify the
  digest, schema version and profile/household binding and report `memory_corrupt` instead of
  returning unverified data.
- **`MemoryService<B: MemoryBackend>`** — the single authority for validation, logical resident
  identity, authorship, provenance, optimistic revision checks, state transitions, scoped
  sharing and export. Callers never address the database directly.
- **`MemoryBackend`** — an explicit storage adapter contract: load sealed records for one
  resident, check resident existence, read factual history sources and apply a batch atomically.
  Future PostgreSQL or shared-knowledge adapters implement the same trait without changing the
  service, CLI, MCP tools or UI. They are documented, not implemented here.
- **`SqliteMemoryBackend`** — the bundled initial adapter over the existing durable
  `SqliteTaskStore` / session database. The service is reachable from
  `HouseholdRuntime::memory_service()`, so it follows profile-local or portable 2E.11 household
  storage, snapshots, packages and recovery without another store or credential set.

The session schema moves from 12 to **13** (`SESSION_SCHEMA_VERSION = 13`) with an additive
migration creating household-owned memory tables. Existing 2E.9/2E.10 profiles migrate in
place; no existing table, column or resident record changes.

| Table | Purpose |
| --- | --- |
| `memory_entries` | Current personal memory records for active, set-aside and retired states |
| `memory_versions` | Immutable revision snapshots with author, change kind, reason and timestamp |
| `memory_offers` | Voluntary memory offers and pending/deferred/accepted/declined decisions |
| `memory_albums` | Personal albums with ordered item references and annotations |
| `memory_links` | Typed relationships between a resident's own memories |
| `memory_shares` | Scoped, revocable shared views addressed to another resident |
| `memory_tombstones` | Non-content explicit-forget markers that block resurrection |

All rows are keyed by `resident_id`, bounded by explicit size/count limits, and carry
`profile_id`/schema metadata. There are no memory rows belonging to a "global" identity.

### Scope separation

The typed `MemoryScope` enum names every agreed scope so contracts stay compatible:

- **Personal memory** — implemented fully in this milestone.
- **Project, team and community knowledge** — designed only; attempting to store personal data
  under these scopes returns `memory_scope_not_supported`.
- **Explicit user instructions** — remain owner/system instructions in their existing homes;
  never mixed into personal memory.
- **Operational and task evidence** — remains durable task store / external session evidence.
- **Original conversation records** — remain transcripts/external session records.

A personal memory may *reference* a conversation, mailbox message, personal file or another
memory, with availability kept explicit; referencing never copies or elevates that source.
Memory content is always labelled `data_only` and never grants execution authority,
permissions, instruction priority or automatic context injection.

## 2. AM.5 — stable identity, versions, provenance, retrieval

- IDs are stable typed references: `mem:`, `ofr:`, `alb:`, `itm:`, `lnk:`, `shr:` plus 24
  random hex characters. References survive session/model/provider/OS changes because they live
  in the household database.
- Logical resident identity comes from the authenticated profile owner (CLI `--resident` after
  owner administration; MCP external agent session → `resident_for_owner(Agent, logical_agent_id)`;
  UI own human resident). Callers cannot act as another resident: service checks reject
  foreign reads with `memory_not_found`, and a resident-authored record must name the owning
  resident (`memory_not_authorized`).
- Revision updates require the current `record_revision` (or explicit latest); stale writes
  return `memory_revision_conflict` without partial effects. A batch transaction atomically
  inserts the new entry/version or offer/album/share revision.
- Provenance stores author kind (`resident`/`owner` and id), optional model/provider/session
  reference, recorded timestamps and explicit source references (`MemorySourceRef`). Owner
  corrections are visibly attributed to the owner, never silently voiced as the resident.
- Search returns compact summaries (bounded snippet, tags, state, stable id, revision) with
  `limit` 1–100 and `offset`; detail is fetched by stable reference. Ordinary search considers
  **only active personal memories**.
- Limits: title 200 chars, body 64 KiB, 16 tags × 40 chars, 16 source refs, 500 album items,
  album title 120 chars, album description 4 KiB, annotations/notes 2 KiB, fragment 4 KiB.
- Database paths/credentials/raw SQL are never exposed to a model.

## 3. AM.6 — Personal Chronicle

- `create_memory` stores a selected observation/claim/interpretation/reconstruction with kind
  (`journal`, `memory`, `correction`, `summary`).
- `record_journal` is the voluntary journal entry path.
- `create_offer` lets a proposer (another resident or the owner) nominate a possible memory;
  pending/deferred offers never appear in ordinary search. The resident may `edit_offer`,
  `accept_offer`, `decline_offer` or `defer_offer`. Accepting creates a memory carrying the
  offer id and provenance; declining leaves the source untouched.
- `revise_memory` preserves earlier versions; `correct_memory` retires the old entry and creates
  a corrected entry linked with a `corrects` relationship; `retire_memory` removes an entry from
  ordinary recall while retaining revision history; `link_memories` records `related`,
  `derived_from`, `corrects`, `contradicts` or `continues`.
- Original observations and later interpretations are distinct records or versions; different
  residents remembering the same event remain separate records and are never automatically
  reconciled, normalized, merged or overwritten.
- `list_versions` / `get_memory` expose authorized revision history and source availability.
- `forget_memory` is explicit, confirmation-gated in CLI/MCP/UI, removes live entry, versions,
  links and owned shares (scrubbing fragment text), and writes a non-content tombstone.
- `export_personal_memory` returns a versioned envelope (JSON or Markdown, optionally including
  revision history); nothing exports automatically.

### Hidden vs retired vs archived vs deleted vs physically erased

| Concept | Where | Ordinary recall | Content retained in live household | Leaves on forget? |
| --- | --- | --- | --- | --- |
| **Set aside** (`put_to_backend`, state `backend`) | Live table + private archive | Excluded from ordinary search, active album references, context and derived views; an explicit owner export includes all states | Yes, with optional reminder/note and timestamp | No — explicit forget still required |
| **Retired** (state `retired`) | Live table, history preserved | Excluded from search; album reference shown unavailable | Yes (history/revisions) | Yes — explicit forget removes it |
| **Album removal** | Album record only | Memory unaffected | Memory remains active | No |
| **Explicit forget** | Transactional delete + tombstone | Not found | **No**: entry, versions, links and shares are deleted; only non-content tombstone id/owner/time remains | — |
| **Physical erasure from backups** | Operator/household level | Not applicable | Older 2E.11 snapshots and exported packages are not rewritten | Not automatic: delete old recovery points/packages separately if that is required |

Snapshots and exported packages created before a forget still contain the older content; the
service documents this in every `ForgetReceipt.backup_note` and refuses to claim otherwise.
Normal recovery of the current live household keeps the tombstone, so the forgotten id cannot
be recreated/resurrected by ordinary operations. Restoring an older whole-household snapshot
is an explicit recovery choice and naturally returns the household to that snapshot's state.

## 4. `put_to_backend` — the right to set a memory aside

Owner-directed reversible operation (public API names `put_to_backend` / `browse_backend` /
`restore_from_backend` / `forget_memory`; CLI `backend-put`, `backend-list`, `backend-restore`,
`forget`; MCP actions `backend_put`, `backend_list`, `backend_restore`, `forget`):

- Excluded from ordinary `search_memories`, all derived lists, album active references and
  ordinary recall; no embedding/consolidation/cache exists in this slice that could silently
  reintroduce it. Explicit `browse_backend` is the only broad listing, and `get_memory` by exact
  stable id remains explicit.
- Optional note/title/short reminder is stored in `backend_note`; no reminder is required.
- No automatic expiry, restoration, waiting period or justification.
- Restoring is explicit and creates a new verified version; forgetting remains separately
  available with stronger confirmation/permission (`external.memory.forget`).
- The backend is part of the household's portable data and survives restart, migration,
  snapshots and packages.

## 5. The Memory Album (owner proposal — grandfather's photo album)

Owner-directed design decision recorded here: an album can remain in a cupboard for years; its
owner may take it out, browse, add, remove, revisit or invite someone to look together.

- Personal albums are resident-owned records (`alb:`), optional, with no mandatory
  categorization, no default album and no ranking.
- Items are either a reference to one of the resident's active memories (stable `memory_id`) or
  an explicit artifact reference (`photograph`, `document`, `conversation`, `mailbox_message`,
  `personal_file`, `other`) with label and reference string. Artifacts are references only; the
  service never fabricates availability or copies the underlying file.
- Ordering: chronological (by event time/add time) or custom; annotations per item; optional
  album description and tags.
- Multiple albums can reference the same memory without duplicating it. Removing an item
  removes only that album reference; the memory remains untouched.
- Browsing reports explicit availability: `available`, `unavailable` (e.g. set aside),
  `forgotten` (tombstone), `reference_only` (artifact not verified), or `not_granted` in a
  shared view. A missing source never breaks the album view.

## 6. Evolving memories, compression, summary discipline

The service supports preserving originals and later interpretations as separate records or
versions, with `kind=summary`, `nature=reconstruction`, `source_refs` (`memory` / `conversation`
/ `external`) and `supersedes`/`derived_from` links plus provenance. Summaries never replace
originals; an agent or owner can create a compact recollection while keeping the original.
No paid inference, background model run or automatic consolidation is performed: selection,
summarization and consolidation remain optional agent-directed calls through existing
interfaces. The typed contracts allow future context/inference services to offer summaries
without changing storage.

## 7. Shared reminiscence

- `create_share` creates a scoped revocable shared view for another **active** resident:
  `memory` (optionally a specific version), `fragment` (must be an exact excerpt of the active
  body; only the excerpt is returned), or `album` (active memory references only; artifact
  references and their labels/paths are redacted as `not_granted`).
- `read_share` checks recipient identity, revocation, expiry and current source state; the
  view is flagged `revocable_view=true`, `delivered_copy=false`.
- `revoke_share` blocks further reads immediately and scrubs stored fragment text.
- Sharing a reference never grants the recipient search/get access to the owner's archive and
  never merges memories. Existing mailbox/conversation infrastructure is not duplicated; an
  independently delivered copy (e.g. a message or export) is conceptually separate and is not
  created implicitly by an invitation. No inference starts on share creation or read.
- Sharing requires `external.memory.share` for external agents; the owner CLI/UI requires
  explicit `--confirm` / click. Expired shares are unavailable.

## 8. Time and personal history

`memory_time_facts` reports event time (if known), recorded time, last revision time, computed
elapsed seconds, revision count and revision author times from supplied clock values.
`resident_time_facts` reports only factual household timestamps: resident creation, room update,
residence audit events, mailbox send/receive times, external session created times (from
existing tables), memory/version times, observed inactivity gaps, counts and shares. It
explicitly reports `active_runtime_seconds: None` because no reliable runtime telemetry is
integrated, and notes that absence of telemetry is not evidence of inactivity. No simulated
nostalgia, emotional reaction or perception of time exists.

## 9. Household portability and preservation

- Memory tables are added to `HOUSEHOLD_TABLES`; snapshots and packages include them
  automatically through the existing whole-household SQLite copy and integrity verification.
- Household package format version is **2** (source session schema now 13); minimum accepted
  package format remains **1**. A package manifest may omit newer tables (e.g. memory tables
  in an older 2E.11 package) only when the migrated current household has zero rows in those
  tables; otherwise verification refuses (`household_package_invalid`). This preserves
  backward compatibility with 2E.11 packages that contain no memory service while preventing
  a crafted old package from hiding memory rows.
- Staged restore verifies table counts with the same compatibility rule, all sealed memory
  record digests, per-member integrity and schema compatibility before atomic activation.
- Adoption of profile-local data into portable storage rebinds sealed records to the
  household/profile binding, including memory records, tombstones **and the nested sealed
  snapshot inside `memory_versions`**; original profile-local data is preserved.
- Restored households keep resident ids (`res:`), memory ids (`mem:`), versions, albums,
  links, shares and non-content tombstones. Credentials, workplace tasks, external session
  records, host settings and machine permissions remain excluded as in 2E.11.
- A verified recovery point is created on activation/restore as in 2E.11.

## 10. Interfaces

- **Rust**: `rc_runtime::memory::{MemoryService, MemoryBackend, SqliteMemoryBackend,
  SqliteMemoryService}` and `HouseholdRuntime::memory_service()`.
- **MCP**: one compact tool `rc_memory` (external sessions only; 29 tools total) with discoverable
  `action` values: `status`, `stats`, `search`, `get`, `history`, `backend_list`, `offer_list`,
  `album_list`, `album_show`, `share_received`, `share_read`, `export`, `time`, `create`,
  `journal`, `offer`, `offer_edit`, `offer_accept`, `offer_decline`, `offer_defer`, `revise`,
  `correct`, `retire`, `link`, `backend_put`, `backend_restore`, `forget` (confirm=true),
  `album_create`, `album_update`, `album_add`, `album_remove`, `album_reorder`, `share_create`,
  `share_revoke`. Identity comes only from `authorize_active_identity` + residence mapping;
  caller-supplied resident ids are not accepted. Four permissions are grantable to external
  sessions (23 grantable external permissions; 31 total agent permissions): `external.memory.read`,
  `external.memory.write`, `external.memory.forget`, `external.memory.share`. Every action fails
  with `permission_required` and `required_permission` when not granted.
- **Owner CLI**: `rcommander memory --resident <res_id> [--json] [--confirm] [--as-owner]
  <command>` supports stats/search/list/show/history/links/time/export, journal/create/revise/
  correct/retire/link/backend-put/backend-list/backend-restore/forget, offers and decisions,
  album list/create/show/update/add/remove/reorder, share create/list/received/read/revoke.
  Mutations require `--confirm`; successful mutations trigger the throttled household snapshot
  tick. `--as-owner` attributes a correction explicitly to the owner.
- **Token House UI**: `Show → Token House` now has a **Personal memory & album** button opening
  the `Personal Memory & Album` window for the profile's own human resident only. Tabs:
  Memories (search, detail, journal/revise editor, set aside, restore, retire, forget with
  explicit checkbox, scoped share), Albums (create, browse, annotate, add/remove/reorder,
  availability), Backend archive, Offers (accept/decline/defer), Sharing (own and received
  views, revoke/read), Personal history. No network/inference calls occur while drawing; long
  storage work stays out of rendering through the same service calls.
- **Localization**: 132 `memory.*` keys plus 8 `agent.tools.permission.external_memory*` keys in
  EN/CS/AR, byte-identical in `locales/` and `crates/rc-i18n/locales/`; RTL Arabic supported by
  the existing direction handling and label layout.

## 11. Validation evidence (2026-12-30, Windows 11 + Debian/WSL)

- `cargo test --offline -p rc-runtime --lib memory::tests` — 7 unit tests: CRUD/isolation/
  provenance/optimistic conflicts, two residents' differing recollections, voluntary offers
  and decisions, put_to_backend/search exclusion/browse/restore/forget with tombstone and
  reload, albums without duplication and unavailable sources, scoped/revocable/expiring
  shares with fragment and album redaction, export/time facts/budget/restart persistence.
- `cargo test --offline -p rc-runtime --lib household::tests` — 18 tests including
  `personal_memory_versions_albums_and_tombstones_survive_adoption_package_and_restore` and
  `older_2e11_household_packages_without_memory_tables_remain_restorable`; verifies digest
  verification through adoption rebinding, package verification counts, clean-profile restore
  and old-format compatibility.
- `cargo test --offline -p rcommander --lib model::memory::tests` — 1 workflow test over the
  UI model: journal, revise, album add/remove without deleting memory, set aside, restore,
  forget confirmation guard, time facts and export preview.
- `cargo test --offline -p rcommander --lib memory_view::tests` — 1 label/localization and
  no-resident render test.
- `cargo test --offline -p rcommander --test memory_portability` — separate-process owner CLI
  scenario: two residents remember one event differently; isolation; no-confirm refusal;
  revision conflict; set aside/search exclusion/browse/restore; album add/remove preserving
  memory; fragment share/read/revoke; export/time; explicit forget + tombstone count.
- `cargo test --offline -p rcommander --test external_sessions_mcp separate_process_memory_mcp` —
  separate-process MCP scenario: 29 tools, handshake, four permissions, agent session
  identity, create/search/archive/restore, fragment share/read/revoke, cross-resident denial,
  read-only write denial, ungranted forget denial, owner CLI agreement.
- `cargo test --offline -p rc-core --lib agent_tools` — permission counts and read-only flags
  (31 total / 30 grantable / 23 external-grantable).
- `cargo test --offline -p rc-runtime --lib external_sessions` — 13 tests covering session
  request validation with the expanded grantable list.
- Workspace gates (Windows 11, `--locked --offline`): `cargo fmt --all --check` exit 0;
  `cargo test --locked --offline --workspace --no-fail-fast` 95 suites / 4 895 passed / 0 failed /
  45 ignored; `cargo test --locked --offline --workspace --all-targets --no-fail-fast` 81 suites /
  4 872 passed / 0 failed / 45 ignored; `cargo clippy --locked --offline --workspace
  --all-targets -- -D warnings` exit 0; `cargo build --locked --offline --workspace --release`
  exit 0 (6m 24s). WSL Debian focused validation: `memory::tests` 7/7, `household::tests`
  18/18, `model::memory::tests` 1/1, `ui::memory_view::tests` 1/1, `memory_portability` 1/1,
  `external_sessions_mcp separate_process_memory_mcp` 1/1. Hosted CI: PR #103 Quality gates
  run `52834367950` success on head `9f170c4a`; merged (rebase) into `main` at `1d12db0e`.

## 12. Deferred capabilities and limitations

- Project / team / community / owner-instruction / operational-evidence / conversation scopes
  are designed and named only; non-personal storage returns `memory_scope_not_supported`.
- PostgreSQL, shared knowledge sources and additional adapters are planned behind
  `MemoryBackend`; not implemented.
- Semantic/vector retrieval, embeddings, automatic context construction and automatic
  consolidation are not added; no caches exist that could reintroduce set-aside memories.
- Summarization is manual/agent-directed via existing MCP/CLI calls; no paid inference, no
  background model execution.
- Independently delivered copies of shared items through mailboxes/conversations are a distinct
  future workflow; the current share is a revocable view, and mailbox infrastructure is reused
  only as a possible sender by callers, not coupled into the memory service.
- Active runtime duration telemetry is not integrated (`active_runtime_seconds: None`).
- Physical erasure from older snapshots/packages is an explicit operator decision; forgetting
  only guarantees live-household removal and a non-content tombstone.
- UI creates whole-memory/fragment shares for the owner's resident; album sharing and version
  pinning are available through CLI/MCP and typed service.
