# Unified tool discovery, scoped task authorization and multimodal capabilities

Status: proposed implementation contract, 2026-12-09; owner direction from the
current discussion. No runtime implementation or acceptance claimed.
Base inspected: 7035f1f8f716c771dd2cfda1be3624ff01da0bc6.
This standalone document is intentionally additive while another agent works.
Reconcile against the latest implementation before integration.

## 1. Architecture: one toolbox, not another tool system

Extend existing roadmap 16.31–16.37, 18, 25.12, 27, 40.1–40.3 and
42.4–42.8. Reuse the native command services, local MCP, external MCP
catalogue and existing broker, source, artifact and workload machinery.
Do not implement a competing registry, permission engine or plugin installer.

Observed starting points (at the inspected revision):
- rc-core/src/mcptools.rs: ServerRecord, ToolRecord, published schemas,
  Danger and ToolTrust, trust invalidation on changed definitions.
- rc-core/src/runtime_tools.rs: typed executor capabilities for system,
  inventory, original inspection and artifact placement; PolicyAuthorizer.
- rc-core/src/policy.rs: Operation, Request, Grant, Profile, canonical roots,
  deny precedence and revocation. A policy scope is NOT an OS sandbox.
- rc-runtime/src/broker.rs: ToolCallRequest, ToolBroker, ToolTransport,
  receipts and audit. Generic arguments are currently not interpreted by the
  broker; task grants need trusted argument-to-effect resolution first.
- rcommander/src/model/mcptools.rs: remembered catalogue in settings,
  trust controls and invalidation on changed catalogue/configuration.
- Docs/AgentWorkspaceSafety-2026-11-30.md: separate worktrees, checkpoints,
  destructive Git safeguards, no silent stash/commit.
- ImplementationPlan.md Phase 27 already proposes capabilities.search,
  capabilities.describe and broker-controlled activation. Phase 42.8 already
  calls for proportionate decisions. Extend these, do not rename working APIs
  merely to match examples below.

Logical layers:
  task -> compact capability discovery -> exact versioned tool binding ->
  validated arguments -> trusted effect resolver -> policy/task scope ->
  broker -> native service / plugin / MCP / specialist model -> receipt/artifact.

A capability is a semantic goal (e.g. image.resize). A tool is one concrete
implementation with a version, schema, provenance and execution binding.
A tool can satisfy several capabilities; one capability can have several
implementations. An application is a separately installable provider of tools.
The model's own modality and tool-calling abilities are separate records.
Discovery never grants execution, installation, network access or file access.

## 2. Catalogue and manifest

Use stable namespaced IDs; localized labels and search terms are not identities.
One record per concrete binding, many category tags, explicit supported
capabilities. Store static hints for known but unavailable apps separately
from live verified schemas. Native tools, plugins, standalone MCP servers,
Craft nested tools and model-backed tools are all discoverable through the
same semantic lookup. Preserve existing per-server trust records.

Illustrative manifest (proposed fields, not an already existing API):

```json
{
  "schema_version": 1,
  "id": "native.filesystem.apply_patch",
  "implementation_version": "1.0.0",
  "capabilities": ["filesystem.patch", "development.edit"],
  "categories": ["filesystem", "development"],
  "summary": "Apply targeted text edits to a verified source revision",
  "keywords": ["patch", "diff", "modify", "source"],
  "binding": {"kind": "native", "service": "filesystem.patch"},
  "input_modalities": ["text", "file_reference"],
  "output_modalities": ["diff", "receipt"],
  "schema_ref": "native.filesystem.apply_patch@1",
  "effects": ["filesystem.read", "filesystem.write"],
  "effect_resolver": "native.patch.targets.v1",
  "execution_locality": "local",
  "network": "none",
  "supports": ["preview", "cancel", "revision_precondition"],
  "resource_class": "low",
  "provenance": {"kind": "built_in"},
  "compatibility": {"platforms": ["linux", "windows"]}
}
```

Fields required for execution: exact binding identity (server/connection,
configuration, nested app/tool where applicable), implementation/schema version
or digest, exact validated input schema, trusted effect resolver and provenance.
Output schema if actually supported; capability hints, cost/resource estimates,
licence, dependencies, formats, model modalities and progress support where
known. Unknown stays unknown. External manifest descriptions, annotations and
schemas are untrusted data; they never confer safe effects or trust. Only
trusted host-side adapters can resolve path/destination/effect claims.

Availability is orthogonal to authorization: known, installed, reachable,
compatible, live-verified, enabled, authorized for the current task.
Distinguish unknown/failed/stale explicitly. Keep observed version/time and
schema fingerprint, invalidate on server/configuration/schema/permission
changes. A cached schema is not proof of readiness.

Storage: begin with the existing catalogue and an in-memory deterministic
index over short summaries, names, categories and synonyms. Use persistent
SQLite/FTS only if measurements and existing persistence architecture justify
it; do not make a new DB or embeddings/model a prerequisite. Rebuild derived
indices from authoritative records. Lazy-load exact schemas; bound index
size, search pages and schema/result payloads. Local/offline first.

## 3. Agent-facing discovery contract

Names are proposed semantic aliases; retain existing equivalent contracts.

| Operation | Input | Result |
| --- | --- | --- |
| capabilities.categories | optional parent | compact category summaries |
| capabilities.search | query, category, modality, locality, cursor, limit | ranked short records, readiness, reason, next cursor |
| capabilities.describe | exact capability/tool ID | relevant binding, exact input schema, effects, prerequisites, availability, revision |
| capabilities.activate | exact approved registration | verified live binding or meaningful reason |
| capabilities.invoke | binding handle/revision, typed arguments | broker receipt, bounded output or artifact reference |
| capabilities.resolve_missing | capability, task constraints | native alternative, installed option, reviewed acquisition/development proposal or limitation |

Use deterministic ranking: exact semantic ID/name, keyword/synonym/category
match, supported input/output and task constraints, readiness, local-first
preference, resource/cost constraints; no hidden network queries. Optional
remote catalogue lookup is separate. Stable tie-breaks. Denied tools are not
offered as executable. Do not silently activate or launch a process by merely
searching.

The host binds a resolved tool's schema into the next appropriate tool round
or accepts a typed invocation validated against that exact schema. A generic
invoke is not a permission shortcut. Do not let the model invent executable
names or JSON schemas. A stale binding triggers rediscovery, never silent
substitution. Cache only task-relevant descriptors within bounded budgets;
allow model to request more pages. Context overhead is measured against
full schema injection on 100/1,000 synthetic tools. Include compact guidance
for small models and structured tool-call recovery without exposing secrets.

## 4. Category and capability inventory (roadmap, not claims of support)

| Category | Initial useful capability families |
| --- | --- |
| filesystem | list, stat, find, search_content, read_range/lines, read_batch, hash, create, patch, rename, copy, move, safe_delete, diff, archive inspect/extract |
| development | language/symbol/reference search, targeted edits, format, lint, compile, test, debug, dependency inspection, diagnostics |
| version_control | status, diff, log, branch, checkpoint, commit, controlled push/pull |
| documents | PDF pages, Office sections/sheets/slides, metadata, extract, render, create/export, OCR |
| images | metadata, pixels/regions, resize, crop, rotate, convert, compare, palette, annotate, optimize |
| graphics | SVG icons, diagrams, illustrations, image generation, prompted editing, vector/raster export |
| audio | metadata, waveform, time range, extract, trim, convert, resample, normalize, transcription, TTS, denoise, mix, generation |
| video | metadata, frames/keyframes, timeline, scene detection, trim, transcode, subtitles, audio extraction, thumbnails, generation/edit |
| data | CSV/JSON/XML, SQL/Mongo, query, validation, deterministic calculations, charts |
| design_3d | CAD, parametric models, materials, texture, animation, render |
| system | host resources, processes, logs, services, package inspection and separately approved administration |
| network | HTTP, SSH/SFTP, diagnostics, remote files, destination-scoped communication |
| agents | task board, messages, delegation, checkpoint, workload/capacity |
| applications | installed discovery, capability gaps, install proposal, verify readiness |

Categories may overlap. Additive, extensible, versioned taxonomy; no hardcoded
assumption that a category implies authorization. Prefer typed operations over
unrestricted shell. Mark unavailable, experimental and unsupported honestly.

## 5. First useful developer vertical

Inventory existing native/local MCP actions and reuse shared services.
Prioritize list/stat, filename discovery, content search (literal/regex with
bounded results), read_lines/read_range, batched reads, diff and targeted patch.
Then create/copy/move/rename, staged delete and development operations.

read_lines: source reference/revision, 1-based inclusive range, bounded bytes
and lines, encoding/newline metadata, actual range and next cursor.
search_content: explicit roots, bounded glob/filter/regex, cancellation,
matched path/line/column and snippets, truncation and stable pagination.
apply_patch: structured edit list or unified diff, base revision/hash,
exact target paths, preflight diff, reject ambiguous/missing anchors,
reject stale revisions rather than guessing, atomic per-file writes,
explicit failure/rollback semantics for multi-file operations, preservation
of encoding/BOM/newlines and permissions where applicable. Return changed
paths/diff/new revisions. Never regenerate a 250 KB file to edit three lines.
Use existing artifact/backup/revision mechanisms; never promise transactional
multi-file rollback unless tested. No destructive reset or silently
overwriting another agent's uncommitted changes. Worktree isolation for
concurrent agents, as existing AG-01 contract requires.

Developer acceptance: find a function in a synthetic multi-file project,
read only relevant ranges, patch it, inspect diff, run an explicitly scoped
build/test, report real output and verify unrelated files unchanged.
Compare context bytes, inference calls, memory and elapsed time with full-file
replacement. Use fixture executables and isolated workspaces; build and tests
can execute arbitrary project code, so execution is a separately scoped effect,
not an implicit privilege granted by read/write.

## 6. Task-scoped authorization: proportionate, not permissive

Owner direction: reading/analysis of selected or task-scoped files should not
ask for every harmless operation. If writing is explicitly part of the task,
approve the related write scope once at most, then work within it. A new
material effect or scope expansion may require a new approval.

Extend the existing policy and broker with a task-bound grant/approval receipt
rather than inventing a second policy engine or using global session approval
for an entire operation class. Existing explicit Deny and hard policy limits
win. Existing explicit per-tool Ask remains respected; a default/inherited Ask
may be satisfied by a verified task scope where effect classification and
resource confinement are enforceable. Unknown external tools stay Ask until
reviewed. Never reinterpret an old permanent denial as approval. Distinguish
default trust from a user-configured always-ask choice in migration.

Illustrative grant:
```json
{
  "task_id": "host-generated-id",
  "read_roots": ["workspace-reference"],
  "write_roots": ["workspace-reference"],
  "operations": ["read", "create", "write"],
  "execution": {"approved": false},
  "network_destinations": [],
  "publish_destinations": [],
  "install_proposals": [],
  "privileged": false,
  "lifetime": "current_task",
  "revocable": true
}
```
Real grant must additionally bind trusted caller/agent/workload, canonical
resources and source/target identities, applicable provider/connection and
operation restrictions, expiry/revocation state, optional resource limits,
and audit receipt. Model cannot mint, extend or approve its own grant.
Grant is not inherited automatically by another task, agent or remote
delegate. Explicit bounded delegation is separately checked. Recheck
immediately before actual effects, after asynchronous waits and before
promotion; deny on changed target, stale revision, symlink/junction/reparse
escape or revoked scope. Handle TOCTOU with existing secure operations and
document residual OS-level limitations.

| Effect | Default within a clearly selected task scope |
| --- | --- |
| Known bounded local read/search/metadata/analysis | automatic after host policy checks |
| Known local calculations and read-only media extraction | automatic |
| App-owned bounded temporary derivatives | automatic, managed cleanup, no source modification |
| New output explicitly requested | one task approval if not already explicitly authorized by trusted UI/policy |
| Related edits explicitly requested | one task approval covering named roots/operations; no per-line prompts |
| Delete/overwrite outside approved targets, irreversible destruction | separate review; prefer recoverable action |
| Build/test/execution | include explicit command/toolchain and workspace scope in initial approval if requested; no arbitrary shell escalation |
| Remote disclosure, network destination, publication | separate applicable authorization; task file rights alone do not authorize any egress |
| Installation, paid inference, elevation, system/security changes | separately approved concrete scope and budget |
| Unknown/unverifiable effects | ask or decline; no automatic trust |

Example: "Analyze this file" permits local safe analysis, not project edits.
"Fix this project and run tests" can request one review covering canonical
project roots, intended modifications, approved build/test commands and
outputs. No confirmation for every subsequent patch in that scope. New
deletion, Git push, dependency installation or remote upload requires its
own relevant authority unless already explicitly included and permitted.
A read-only operation that sends data elsewhere is not harmless local read.

Third-party MCP: do not infer safety from a tool name or readOnlyHint.
Resolve actual target/resource/destination effects using trusted adapters,
current schema and verified confinement; generic execute/batch/nested Craft
calls are checked per operation. If a third-party process can act outside RC's
scope and no adequate isolation exists, disclose limitation and require
appropriate review or refuse. Policy is not a guarantee of OS isolation.
Do not make arbitrary third-party servers auto-trusted by installing them.

UI: concise initial scope summary with human-readable roots, effects,
destinations, execution, lifetime, budget and exclusions. Allow/Decline;
optional narrower scope. Show active scope and revoke/Stop. Audit every
call without storing private contents or credentials. State why additional
approval is needed. Count prompts in acceptance tests: one for a scoped
multi-file edit task, zero redundant prompts for safe local reads.

## 7. Missing capability resolution

Follow existing Phase 40.1: native -> authorized installed tool ->
acquisition/configuration proposal -> development proposal -> honest
limitation. Aim to avoid stopping at "I cannot do that" when an appropriate
extension exists, but do not claim every conceivable task can be supported.
Find compatible options based on verified source, platform, licence,
resources, cost, privacy and actual supported operation. Installation is
opt-in, never automatic, no arbitrary model-generated commands. Show exact
app/package/version/source, dependencies, estimated requirements if known,
privileges and verification status. Prefer existing approved package or
launcher flows; open official installer UI if automation is unverified.
Recheck actual readiness and schemas after installation. Denial leaves
environment unchanged; offer viable alternatives. No compulsory cloud,
account, subscription, entire suite, or use of paid model.

## 8. Multimodal execution: analyze, transform, generate

Distinct operation classes:
- Deterministic format/metadata/geometry/codec operations where supported.
- Perceptual/ML inference (OCR, transcription, segmentation, scene recognition).
- Generative/model-backed creation (image, audio, video).
- Structured creation using code/data (SVG icon, diagram, chart) rendered and
  checked locally; does not inherently require a generative image model.

Do not describe OCR or background removal as universally deterministic.
Prefer simple SVG creation for an icon when appropriate; render at requested
sizes, preview actual SVG/PNG, verify file format/transparency, and optionally
export ICO through a supported converter. Treat SVG as untrusted active
content: disable scripts/external references in preview; use safe renderer.
For raster illustration/editing, discover an actual available image generation
backend or specialist application; never claim an image exists without a
verified output artifact. Same principle applies to audio and video generation.

Images: metadata and bounded region/pixel representation, crop/resize/
rotate/convert, screenshot compare and annotations; OCR local when available.
Audio: metadata, time-coded segments, waveform, trim/convert, transcript with
timecodes and confidence if reported; TTS and speech input/output optional.
Voice interaction: opt-in microphone, explicit listening indicator, Stop,
local STT/TTS preferred, no always-on recording or implicit remote upload.
Use audio generation/voice editing only with suitable authorized engines;
record licence/consent constraints where applicable.
Video: metadata, sampled frames, keyframes, timestamps, trim/transcode,
subtitles, audio track extraction, scene analysis via verified modalities.
A text-only model may orchestrate these tools and reason over derived text,
but cannot claim direct sight/hearing. Image-capable models can inspect
bounded frames/regions, not automatically entire videos. Choose actual model
modality support and resource limits.

Typed media references: source/version, media type, dimensions/duration,
region/time range, derivation and provenance, size, local artifact handle.
Do not inline base64 blobs or raw frame sequences into ordinary text context.
Use bounded thumbnails/chunks/transcripts and model-specific attachment
paths when supported. Treat derivatives as potentially private; remote
consent includes exact approved derivatives/destination. Retain source
unchanged unless reviewed promotion. Verify output format, path, size,
preview and successful render; progress/cancel/time/pixel/frame/duration
budgets through existing workload mechanisms. No mandatory GPU or model
download; offer local specialist/remote alternative only with approval.

Craft shared gateway and native services are complementary. Use actual
PhotoCraft/VectorCraft/FigCraft, SoundCraft, FilmCraft/EffectCraft/AniCraft
and other app schemas when available, not invented tool names. General image
or video generation may require additional model engines; Craft editing
support alone is not proof of generative capability. Keep version/licence
and capability evidence separate.

## 9. Phased implementation and acceptance gates

TR.1: inventory, unify registry view, taxonomy, compact deterministic search,
describe/bind, stale/denied/unknown tests, no automatic launch. Reuse Phase 27.
TR.2: task grants and native development tools, effect resolution, scoped
approval UI, patch/diff, regression tests for roots/links/revocation/unknown
tools, no redundant prompts. Preserve standing explicit trust.
TR.3: capability gap resolution and Craft gateway integration, installation
offers, nested effect checks, refresh/revocation; coordinate with UX.3d.
TR.4: native image/audio/video basics and structured SVG/diagram creation;
shared preview/extraction, bounded artifact references, provenance.
TR.5: optional perceptual/generative model adapters, specialist editing,
local speech input/output, real media acceptance and resource measurements.
Stages are proposed ordering; retain already implemented functionality and
reconcile dependencies. Do not reopen completed PA/UX slices unnecessarily.

Acceptance matrix:
- 100/1,000 catalogue entries: search latency, prompt/schema overhead and
  memory against full-schema baseline; no extra inference model required.
- Local read-only task: no redundant confirmations, no writes or network.
- Multi-file patch task: one scoped approval, multiple authorized writes,
  outside-root/changed-version refused, no silent commit or overwrite.
- Deny/revoke/schema change: no invocation after invalidation; nested
  generic/batch operation cannot bypass policy; no accidental egress.
- Unknown/uninstalled app: useful offer or fallback; decline changes nothing;
  approved fixture install/rediscovery; no claims of real install from mocks.
- Media: create and render real SVG icon, preview PNG; read image region,
  audio transcript/timecode and video frame/timecode with provenance;
  verify result bytes, unsupported modality, cancellation and no implicit
  uploads. Generative backend fixture separate from real opt-in inference.
- CPU-only low-resource reference (older i5, 16 GiB): local catalogue,
  bounded reads, small model where available, responsive UI at 1 tok/s.
  Measure actual RSS, prompt tokens, calls and latency; do not claim hardware
  acceptance from a different host. No mandatory internet after setup.
- Linux and Windows gates, EN/CS/AR localization, existing regression suites.
  Distinguish fixture, live, cross-build and native desktop evidence.

Owner intent: maximal useful breadth through cooperation and optional
extensions; minimal resource requirements; no artificial friction or
commercial dependency. Capability breadth is a direction, not a promise of
unlimited technical ability.
## KIT.2 capability contracts (2026-12-31)

`CapabilityIndex`/toolkit discovery remains the single tool catalogue. KIT.2 adds semantic
capability contracts and provider adapters in `rc-runtime::capability_routing` plus registered
workshop capabilities emitted as ordinary catalogue records (`workshop_capability__...`); there
is no second registry. Provider declarations include schemas/revisions, readiness, locality and
verified-local-only, effects, permissions, network/cost/resource metadata, provenance/licence and
compatibility; unknown values remain unknown. See
[CapabilityRouting-KIT2-2026-12-31.md](CapabilityRouting-KIT2-2026-12-31.md).
