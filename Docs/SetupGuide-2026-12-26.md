# Setup Guide for installation, configuration and repair

**POL.0c.2 · Owner direction · 26 December 2026 · Planned**

A user should be able to say “Get my local assistant working”, review a short
plan, and finish with a tested chat. The same person can choose every path,
model, font and connection by hand. Both routes leave ordinary Settings usable.
File management works immediately, including offline on a machine without AI.

This extends [the roadmap](../ImplementationPlan.md) POL.0b–d, UX.1–2,
STAB.11/16, UIX.1, 16.34a.4, 39.2–6, 39.9–11, 40.1–6, 42 and
[owner decision R3](OwnerDecisions-2026-11-29.md). It specifies the real
configuration workflow. Practice chapters in RCommander Guides keep their
isolated sandbox. No product feature is marked delivered by this document.

## What already exists

Integration map at `67b53b40`. Recheck these owners before each slice.
The links below point to existing implementation files or recorded evidence.

| Existing surface or service | Extend it for the Guide |
| --- | --- |
| [Startup](../crates/rcommander/src/main.rs), [panel surfaces](../crates/rcommander/src/model/panel_surfaces.rs), [shared header](../crates/rcommander/src/ui/panel_bar.rs) | Preserve explicit launch intents including directory arguments, chat, task board, `--ai-setup`, `--hf-storage` and noninteractive CLI. Existing panel surfaces replace one file list at a time. Coordinate the pair and restore both from one Guide session. |
| [OptionsState and OptionsTab](../crates/rcommander/src/model/dialogs.rs), [commands](../crates/rcommander/src/model/commands.rs), [Settings grouping](SettingsAndSurfaceBar-2026-12-25.md) | Six existing groups and 18 pages. Connect stable IDs to the real controls and menu doors, including settings outside Options. The draft also has separate language, theme, shortcut, proxy, wallet and SOUL state. Never serialize the whole UI state. |
| [Settings and Fonts](../crates/rc-core/src/config.rs), [font discovery](../crates/rcommander/src/model/fonts.rs), [Options widgets](../crates/rcommander/src/ui/dialogs.rs), [chat](../crates/rcommander/src/ui/chat_window.rs) | The three general face choices are body, heading and monospace. Extend typography for AI. The current separate reasoning control sits in the lower area. Move eligible summaries into their own turns. |
| [Quick AI Setup](../crates/rcommander/src/model/ai_wizard.rs), [reviewed catalogue](../crates/rc-runtime/src/ai_setup.rs), [AI diagnostics](../crates/rc-runtime/src/ai_diagnostics.rs), [repair UI](../crates/rcommander/src/model/ai_diagnostics.rs) | Reuse asynchronous work, draft validation, stale-baseline rejection and reviewed repairs. Current catalogue repairs are limited. Generalize through typed adapters for each settings owner. |
| [First AI Setup](../crates/rcommander/src/model/hf_bootstrap.rs), [bootstrap run](../crates/rc-runtime/src/bootstrap_run.rs), [Bootstrap Agent](../crates/rc-runtime/src/bootstrap_agent.rs), [maintenance](../crates/rc-runtime/src/maintenance.rs) | Reuse inventory, exact approved manifest, journals, verification, rollback and bounded maintenance. Keep the existing local-AI qualification narrow. The full Guide spans more domains than the bootstrap flow. |
| [Provider identity](../crates/rc-core/src/providers.rs), [routing and discovery](../crates/rcommander/src/model/routing.rs), [model install](../crates/rcommander/src/model/install.rs), [resource coordination](../crates/rc-runtime/src/resource_coordination.rs) | Preserve HTTP versus native identity, actual locality, installation review and quota accounting. Complete admission at every heavy load boundary. Unknown GPU budget needs a visible decision. |
| [Diagnostics CLI](../crates/rcommander/src/diagnostics_cli.rs), [CLI contract](ProviderDiagnosticsCli-2026-12-26.md) | Move reusable checks behind one typed service consumed by CLI, Guide, Options and authorized tools. Preserve read-only diagnostics and separate explicit tests. |

## Entry and navigation

On a fresh interactive profile the **first control is language**, with language
names in their own scripts. A recommendation from the OS is reversible. Apply
the chosen language, direction, labels, validation and help to the preview at
once. On the same opening screen offer these paths, also available on demand.

| Choice | What happens |
| --- | --- |
| First setup | Short path through language, appearance and a real preview, optional AI, essential preferences, review and finish. |
| Installation and setup guide | Open the complete category tree, find existing components, install missing ones, configure, diagnose or repair any supported area. It is also the route back to one step. |
| Continue where I left off | Reopen the last step after checking profile, version, current state and previous receipts. Show any changed assumptions. |
| Open files now | Return immediately to the two panels. AI, an account, the network and all setup steps are optional. |

This is an in-app installation and configuration path, also usable after a
portable launch. Offer only supported installation, update and repair actions
for the current OS and packaging. Indicate the active profile and target
location. Never convert a portable profile or replace a running installation
implicitly. A restart returns to the same reviewed plan.

Existing profiles open as usual unless the owner explicitly chooses the Guide
or opts to show this choice at startup. Never treat a missing model as a fresh
profile. Remember dismissal per profile. Offer a deterministic GUI launch
option such as `--setup`, Configuration → Setup Guide, Help, Settings links and
contextual “Fix this” actions. Keep the current direct launches and Quick AI
Setup working. Extend POL.0c's planned `rc: guide`, `rc: guide basic` and
`rc: guide <topic>` using the same session and stable IDs. Do not advertise a
proposed flag or command as shipped before its parser and help are tested.

**The two existing panels are the workspace.** On the left show a searchable
expandable tree of categories, subcategories and steps, with text status and
counts of issues. On the right show one current step, its actual state,
recommended choice and reason, editable values, live preview or test,
affected settings, next action and an optional compact help chat. A breadcrumb
and keyboard focus identify the current step. Mirror the layout in RTL. On a
narrow screen switch between tree and detail without losing either state.

- Keep Back, Next, Skip, Review, Apply, Save for later, Cancel and Return to
  files reachable. Back follows visited steps. Direct jumps, search, revisiting
  completed work and changing level preserve drafts. Returning from a prerequisite
  or a linked Settings page restores the original step, field and focus.
- Skip is valid even when a dependent choice cannot yet run. Explain the missing
  prerequisite on the dependent step. A blocked AI setup never blocks an
  independent appearance change or opening files. Separate incomplete,
  skipped, needs input, changed since check, running, failed and verified.
- Restore both original panel tabs, locations, selections, focus, history,
  layout, scroll anchors and pre-existing surfaces. Preserve intended layout
  edits on Apply. Running transfers and chats continue. A paired view moves
  or closes as one unit. No orphaned tree, duplicate session or invisible job.
- Expose tree state to accessibility tools. Support arrows, Enter, Tab,
  Shift+Tab, Escape/back and keyboard-only exit. Test EN, CS and AR, long
  labels, high contrast, missing fonts, DPI changes and detached windows.

### Two independent choices

**Simple / Advanced / Full** control how much is shown. Simple asks about the
goal, presents a recommended path and one primary action. Advanced adds
alternatives, resources and individual tests. Full exposes the entire registered
surface including exact values, provenance and dependencies. A user can reveal
more for one step and go back. Respect POL.0b and preserve global menu style
and level unless deliberately changed. Bootstrap's existing Simple/Advanced
mode is local to that procedure. Full reveals all supported controls without
inventing a third serialized bootstrap mode.

**Manual / Assist me / Set it up for me** control who proposes and carries out
steps. Any level can use any help mode. A reviewed plan can cover a sequence of
named steps with clear effects and limits, avoiding repeated questions within
that scope. Stop for a new decision when scope, destination, cost, trust,
privilege or relevant evidence changes. Neither axis changes agent permissions,
model quality or the owner's communication preferences.

## Chapter map

Short path order is language → appearance and accessibility → optional AI →
review. The installation route uses the same steps. Enter any category directly.
Show dependencies only when required. Search by goal as well as technical name.

| Category | Subcategories and destinations |
| --- | --- |
| Language | UI language, fallback, direction, local help and assistant language preferences. Keep programming language and project content unchanged. |
| Appearance and accessibility | Layout, panels and tabs, menu style and level, bars, themes, contrast, scale, fonts, AI typography, keyboard navigation, shortcuts and sounds. |
| AI and models | Choose a goal, inventory, existing connections, local runtime installation, model sources and storage, download manager, discovery, verification, chat defaults, routing, context, quotas, performance and diagnostics. |
| Files and tools | Listing, sorting, filters, copy and delete behavior, viewer, editor, archives, search, comparison, synchronization, history, file associations and tool prerequisites. |
| Network and accounts | Proxy and bypass rules, FTP, SFTP/SSH, Git, GitHub, provider accounts, browser sessions and approved remote endpoints. |
| Wallet, privacy and security | Wallet creation and unlock, credential bindings, local/remote data use, tool grants, revocation, audit, retention and recovery. Credential entry stays native. |
| Agents and extensions | SOUL, roles, prompts, MCP, plugins, browser and visual helpers, workspaces, task board, schedules and Craft integrations as available. |
| System and maintenance | Storage and backups, diagnostics, updates, startup and lifecycle, profile portability, restore and reset. Keep destructive operations explicitly reviewed and separate. |

Map each of the 18 Options pages to a canonical step or a documented manual
destination. Cross-links are aliases. Test against `OptionsTab::all()` and
`GROUPS`, then also inventory features beyond Options. Track coverage by
stable setting/action ID, availability, editable or manual-only status, reason,
owner, agent access and tests. During migration record gaps honestly. New
settings must register coverage or an explicit exclusion. Future frontends,
provider plugins and validated Guide chapters consume this same vocabulary.
No executable guide scripts or entitlement from merely registering metadata.

### Appearance is something the user can try

Show representative file panes, paths, selected text, buttons, focus, alerts,
Czech diacritics, Arabic text, AI prose, code and activity. Offer a temporary
whole-window preview, Keep, Revert, reset per role and a keyboard recovery path.
Recover the last readable view on dismissal or a failed preview. Preview is
local to the draft, with no background writes or model calls.

Add **AI text** family and size independent of file lists. Let chat code and
technical activity inherit appropriate defaults or override them separately.
Cover the composer, embedded and detached chat, and Guide help. Reuse 14.7
font validation, UIX.1 density/zoom and SELF.2 theme precedence. Old profiles
inherit today's appearance. Missing glyphs use fallback and a missing family
does not destroy the saved preference.

Track STAB.11 / 16.34a.4 as a separate UI slice. Keep the transcript above
the composer, in turn order, with independently collapsible user prompt,
optional provider-supplied public summary immediately before its answer, and
answer. Collapse a whole turn or expand individual parts. Keep compact tool
groups chronological and failures or approval requests visible. Use stable
conversation, participant and turn IDs. Preserve reading position, streaming,
partial results and exact answer copying. Keep only status below. Retain
Hidden / Collapsed / Expanded preferences. Never reconstruct private reasoning
or move summaries into answer copy, speech or subsequent model input. With no
displayable summary omit its row. Apply the same rules in the Guide chat.

### Example of a step the user and agent can both find

For the proposed ID `appearance.fonts.ai.text`, the menu destination is
Appearance → Fonts → AI text. Search also matches “make chat easier to read”.
The step exposes inherited or chosen face and point size, effective fallback,
a preview and reset. A suggestion such as “Make replies larger but leave file
names alone” produces a change to the AI size only. Show the previous and
proposed values and update the live sample in both writing directions.
File-list size, editor, code overrides and unrelated agent preferences stay
unchanged. If the owner changes the value manually while help is open, reject
the old proposal and refresh the preview. Exercise this through every client
before broadening the editable catalogue.

## One change path for Options, Guide, CLI and agents

The control that owns a setting remains its authority. Project the same
validated changes through every entry point. Start with a small typed
registry over existing services and extend it by feature. Avoid a migration
that requires replacing every settings page at once.

### Discoverable contract

These are proposed semantics for the existing command and tool catalogue.
Names are illustrative. No new public API is claimed here.

| Operation | Inputs and observable result |
| --- | --- |
| List and describe | Stable step/setting ID, parent, localized label/help, goal aliases, level, owning service, scope, type, valid choices, inheritance, prerequisites, dependents, supported operations and exact GUI destination. Filter by caller and platform. |
| Inspect and check | Return permitted typed values, effective value and source, status, freshness, missing prerequisites, finding codes, evidence and suggested actions. Secrets yield only availability and a native entry action. |
| Open and explain | Reveal the actual field in Guide or Options. Explain why a choice applies on this machine, likely effects and undo options. |
| Propose and preview | Take a typed user intent or field patch and baseline revisions. Return a stable proposal ID, direct and derived changes, alternatives, warnings, required approvals, cost, data destinations and verification steps. No writes. |
| Test and apply | Distinguish offline validation, authorized live probe, installation, inference and commit. Require matching scope, revisions, evidence and current authority. The model cannot approve its own proposal. |
| Verify, resume and revert | Return receipts, actual outcome, remaining work, safe compensations and next permitted action. Recheck the target before applying any inverse change. |

Keep user, machine and project scopes separate per 40.6. Bind the session to
the profile and machine where relevant. Include draft revision, dependency
fingerprints and a run ID on asynchronous work. Reject stale or cross-profile
results. Do not expose raw Settings, an arbitrary TOML path setter, a shell,
the full Options dialog, secret fields or unfiltered diagnostics to agents.
Expose a short search result and retrieve only the selected definition on
demand. A small model should not need the entire settings schema in context.

### Reconciliation after every edit

1. Read the current saved baseline plus unsaved edits from the relevant
   owners. A linked Options page edits the same logical draft. Reconcile
   separate dialogs or concurrent edits against the baseline. Retain both
   changes where independent and ask about overlapping changes.
2. On change, backtracking, skip, resume, import, provider refresh or outside
   edit, invalidate affected evidence. Walk declared dependencies transitively,
   including hidden chapters and settings edited outside the Guide. Detect
   cycles and conflicting recommendations. Stop with a named conflict rather
   than continually rewriting a pair of settings.
3. Recompute inherited defaults. Preserve deliberate overrides, pinned routes,
   secrets, custom profiles and disabled features. Stage necessary related
   fixes together. Show a short explanation in Simple with a full before/after
   diff and reason available at every level. Display unverified and incompatible
   values honestly. Skip or defer an independent group without losing the rest.
4. Bind approval to the exact reviewed plan, target identities, limits and
   relevant baseline. Revalidate under the owning service before committing.
   A stale result cannot silently change the target. Closing a preview or
   cancelling an unapplied draft leaves current settings unchanged.
5. Apply a consistent group through its owners. Use the existing atomic
   persistence facilities for local files and existing journals for external
   actions. Distinguish in-memory application, persisted settings and verified
   operation. Use operation IDs to avoid replay. If an install succeeded but
   registration failed, retain the receipt and resume at registration. Never
   promise rollback of a download, charge or external operation that cannot
   be undone. Show what remains and offer safe cleanup of RC-owned items only.
6. Re-read effective state and verify affected links. Report what changed,
   why, which checks passed, and what the user can still adjust manually.
   A restart restores non-secret progress with a schema version. Unknown
   outcomes require reconciliation before retry. In-flight tasks retain
   reviewed bindings or pause for a decision if those bindings are invalid.

### Examples of dependencies

| Change | What to recheck |
| --- | --- |
| Language, direction, theme or font | Guide and Options labels, open panels, sample text, focus, wrapping, fallback and chat contrast. Keep explicit accessibility choices. |
| Proxy, account, credential reference, endpoint or executable | Connection identity, credential scope, actual locality, authorization, discovery, affected tests, downloads and routes. Never silently forward a credential to a changed destination. |
| Engine, model, quantization or context | Model binding and capability evidence, memory budget, token allowance, compact SOUL selection, generation limits, chat default, task routes, quotas and active workload constraints. |
| Library path, volume or permission | Free space, supported paths, partial downloads, manifests, existing registered paths, restart behavior. No implicit move or deletion of user files. |
| Turn off a provider or revoke access | Revalidate every referencing agent, workflow, schedule, fallback and setup helper. Offer a replacement or leave the dependent feature visibly inactive. No silent cloud route. |

## Installation and verification inside RC

Start with the user's goal and inventory what already works. Passive inventory
does not run downloaded code, start engines or contact services. Distinguish
finding an executable from an authorized probe that starts a short process.
Offer use existing, repair, install, select another option and continue without AI.
Keep these independent facts visible when relevant:

- Software present, version, runtime running, endpoint or IPC verified.
- Authentication ready, model present, compatible, registered, loaded.
- Chat tested, selected for this conversation, saved default, qualified for
  tools or other roles. One successful completion proves only that tested path.

For each supported OS and integration maintain a versioned capability matrix.
Show one clear action per state. If a native installer cannot be verified,
provide the official manual route with a return point and recheck. Mark that
path as assisted, not automated. Never claim an installer from a detected
binary or model listing. No bundled model or compulsory runtime.

| Route | Required end-to-end behavior |
| --- | --- |
| [Hugging Face Hub](HuggingFaceIntegration-2026-12-24.md) and a local runtime | Treat the Hub as an artifact source. Reuse an existing library first. Offer a compatible model and supported runtime such as managed llama.cpp. Review revision, variant, all shards, size, license, destination and digest evidence. Resume and verify downloads, register the binding, test it locally and offer use in chat. Gated access uses the wallet. Hosted inference is a separate choice. |
| Ollama | Detect a configured service or supported installation. Offer approved install or startup if missing or stopped, then list installed and loaded models separately. Reuse or pull an approved model with progress and cancellation. Distinguish a local model from a cloud-backed model reached via localhost. Verify actual context when available. |
| [Strata](StrataWindowsDiagnosis-2026-12-26.md) | Distinguish the desktop host from its direct engine. A missing engine-only health route alone does not disqualify the desktop API. Diagnose stopped service, missing Serving key, unloaded model and wrong base path separately. Keep credentials scoped to the correct endpoint. Discover actual launch ports through supported controls. Never hard-code a past port as a general fix. |
| [LocalMaxxer](LocalMaxxerIntegration-2026-12-26.md) | Offer Browse for executable and model directory, trusted detection, IPC handshake, discovery, model/variant when exposed, resource review, then **Use this model in chat**. Reuse installed files. Show configured context separately from measured capacity. Offer lifecycle controls only when supported. No invented URL, native tool support or model download API. |
| Other connections | Reuse configured services, actual OpenAI-compatible capabilities and verified presets. Separate connecting to a provider, selecting a model and making it the default. Keep unavailable capabilities discoverable with a reason and a manual next step. |

Review official source, version, integrity, licensing, target directories,
disk and memory needs, existing installation impact, network effects, cost,
privilege and reversibility before acquisition. Use supported installers and
trusted manifests through existing owners. No arbitrary installer supplied by
a model, silent elevation or security policy change. Always offer progress,
cancel, retry, manual instructions and a verification path. Keep downloads,
load tests and network probes off the UI thread.

Enforce resource admission and a fresh recheck across Guide, chat, diagnostic
inference, benchmark, visual helper and scheduled loads. Include independent
process pressure and reservations without double counting. An external
LocalMaxxer using the Radeon must not cause a second heavy load just to
diagnose Strata. Offer wait, already compatible runtime, smaller reviewed
configuration or supported CPU execution. Unknown VRAM stays unknown. Never
kill or unload the owner's independent process. Release reservations on
failure, cancellation and recovery. No automatic charge or remote fallback.

## “Help me with this setting”

Use a compact optional conversation in the right pane scoped to the selected
step and linked prerequisites. It is separate from project chat and never
takes over the user's pinned route. The deterministic guide is always
available, including before the first model is installed.

The UI can start the conversation with this localized instruction.

> Help me with this setting. Check what already works and what is missing.
> Use the evidence for this step, correct mistaken assumptions kindly and
> explain the simplest solution. Show the effects of each proposed change.
> Carry out authorized steps through RC, verify the result and explain how
> to undo it. If this path fails, offer a practical alternative.

1. Show an offline explanation, current evidence and a direct action. Standard
   fixes can run through the same reviewed plan even without any model.
2. Prefer an eligible working local assistant with the right capability.
   Keep the target being repaired separate from the helper. Select another
   approved local route if the first fails. Check actual execution locality,
   including cloud models behind Ollama. A text-only helper may return typed
   proposals through a validated protocol. It does not need arbitrary tools.
3. If no suitable local helper works, offer an explicitly scoped remote option
   such as DeepSeek or a supported authorized Codex integration, only when
   actually available. A connector, subscription and API credit are distinct.
   If a provider needs setup itself, offer its native authentication path.
   Keep manual repair available throughout.
4. Show exactly which sanitized facts would leave the machine, destination,
   model, expected cost or uncertainty, maximum budget and duration. Get
   explicit authorization for the one repair before sending anything. Keep
   credentials in native dialogs. Omit private paths, identity, raw logs,
   project files, conversation history and unrelated settings. No implicit
   external call through an apparently local endpoint. Honor local-only
   policy, declined transfers, quota limits and revocation.
5. RC validates proposals, previews the changes, executes permitted actions
   locally and records outcomes. The helper has no general desktop, file,
   network or shell authority. Treat diagnostics and model cards as data.
   Avoid circular fallback, duplicate charges and repeated authentication
   attempts. Record visited routes and stop on denial, exhausted budget or
   uncertain external outcome. Keep unrelated configuration accessible.
6. Verify the repaired local binding with a bounded authorized test. Close
   temporary assistance and restore the prior routing policy on success,
   cancellation, error, timeout or restart. Offer continuation on the verified
   local model. Never persist a paid helper as the new default or transfer
   its conversation history automatically. Summarize the fix in ordinary
   language with evidence, an undo option and any remaining manual step.

Reuse the local Bootstrap Agent for its existing qualification only. Other
domains receive their own scoped setting descriptions and permitted operations
through the same broker. The owner can inspect or reverse agent-made changes
from ordinary Settings without needing the original agent.

### Worked repair

The owner selects **AI → Strata → Repair**. RC sees an existing desktop URL
ending in `/v1`. Its engine-only probe fails. The supported host check identifies
the desktop endpoint. A missing Serving credential opens the wallet, an unloaded
model offers a load subject to memory checks, and an unavailable service offers
a supported start or manual instructions. These are different outcomes.

If a working local model is available through Ollama, it can explain the
diagnosis and propose a fix. If the selected DeepSeek model actually runs in
the cloud, the external review comes first. If the owner declines, RC still
shows the exact local steps. A successful response is tested against **Strata**
with the repaired binding. The helper's own success cannot pass this test.

## Delivery sequence and acceptance

Keep each slice independently usable. Start with headless tests and finish
with the real entry points. Existing functionality and open owner checks keep
their prior status. These IDs refine POL.0c.2 and do not renumber other work.

| ID | Deliverable | Demonstration required before closure |
| --- | --- | --- |
| SG.1 | Registry, entry choices, paired panels, navigation and non-secret progress | Fresh offline profile, language first, keyboard navigation, skip AI, switch level, save and resume, return to both original panels. Existing profiles, explicit launch targets and unattended CLI stay undisturbed. Test coverage of all Options destinations. |
| SG.2 | Safe appearance preview, AI fonts and shared draft reconciliation | Change language, high contrast and only chat font. Preview, undo, commit, reopen Options and restart. Keep a custom file font and an unrelated unsaved edit. Simulate stale proposals, conflicting edits, missing fonts, cycles, interrupted save and partial external success. |
| SG.3 | In-product AI installation and repair | Demonstrate a complete existing LocalMaxxer path, an absent runtime + Hub model path and a stopped Ollama path. Verify denial has zero effects, resume an interrupted multi-file download, preserve an existing library and reject a corrupt package. Check remote locality, unsupported OS, scarce disk, unknown VRAM and external GPU pressure. |
| SG.4 | Contextual helper, bounded temporary rescue and shared diagnostics | Repair Strata offline, then with another local provider. Simulate approved remote assistance with a recording transport. Assert exact outbound fields, budget, cancellation, no key leakage, no fallback after denial, no recursive helper and restoration of the original route. Fail the target probe even when the helper answers. |
| SG.5 | Settings coverage, automation and other chapters | Compare the same change through Options, Guide, command and authorized agent. Assert identical effective settings and grants. Test a new category descriptor, unavailable plugin, malicious guide content and a human-only action. Document missing parity by stable ID. |
| SG.6 | Transcript and remaining usability work | Interleaved agent turns, individual and whole-turn disclosure, group expansion, stop/continue, keyboard, copy, detached chat, long history and scroll stability. Verify no private reasoning and unchanged outgoing messages. |

For every slice run deterministic fixtures in an isolated profile, actual UI
interaction where possible and applicable repository gates. Record fixture,
native Windows, native Linux, live integration and manual verification separately
in [Implementation Status](../ImplementationStatus.md). Publish help only for
entry points that work. A Windows binary that starts is not evidence that a
user completed the Guide.


## Implementation evidence — 2026-12-26 (headless, Guide model/UI and CLI)

This section records what is actually implemented and verified. It does not change the SG.1–SG.6
target contract above.

### Available

- `rc_runtime::configuration` (new, headless, single owner of the typed contract): stable category,
  step, value and destination identities; list/describe/search-by-intent (`search`), inspect
  current/effective/source/dependencies, `propose` with baseline revision and readable change list
  (including derived changes), `apply` at the same revision, `revert` when nothing else changed,
  `diagnose` (read-only, no network or model load), non-secret `SetupProgress` save/load/resume in
  `setup-guide.json` with schema version and atomic write. Corrupt progress is reported and left
  untouched. No second configuration store: apply mutates the existing `Settings` owner through
  the same serialisation and `revision()` fingerprints it.
- Step coverage maps every `OptionsTab::all()` tab (`dialog.config.*`) to at least one stable step
  destination; `wallet.page` and `wallet.credentials` open the existing native wallet dialog.
  `system.reset` is deliberately `manual_only` and not agent-accessible; credentials are
  `SecretStatus` only (never editable or emitted).
- Independent AI typography fields in `rc_core::config::Settings` (`fonts.ai.text/code/activity`
  family and optional size; inherit by default; sanitised 8–48 pt; old files load unchanged). The
  AI chat workspace applies them only inside its own child scope; file-panel fonts stay untouched.
- `rcommander --setup` opens the Guide on demand; a fresh interactive profile (no existing
  `settings.toml`) opens the language-first welcome screen; an existing profile keeps ordinary
  startup. Welcome offers first setup, full guide, continue, or open files. The Guide is an
  additional workspace over the two panels: Save for later / Cancel / Return to files do not
  alter the panels' tabs, paths, cursor, history or scroll positions.
- Two-panel Guide view: left expandable category/subcategory/step tree with search, status markers
  and selection; right step description, current/effective/source, prerequisites, evidence,
  editable typed controls, live AI font sample (Czech diacritics, Arabic RTL, code), preview /
  apply / revert, related Settings/wallet destination, Back/Next/Skip/Save/Cancel/Return, level and
  assistance selectors (Simple/Advanced/Full; Manual/Help/Delegate), RTL-aware pane order. Opening
  the Guide does not stop background operations.
- LocalMaxxer chapter in the Guide: edit executable / models directory, browse models directory
  through the existing directory picker, Detect engine (bounded handshake, no model load), Discover
  models, Use this model in chat, RCommander-owned engine count/state. Independently started
  LocalMaxxer applications are never attached to, unloaded or terminated. `Detect engine` and
  `Discover models` go through the existing routing/owner methods. No duplicate model copies.
- Diagnostics: `rcommander config list|search|inspect|diagnose|preview|apply` (JSON and text,
  `--level`, `--target`, `--json`) shares the same registry and proposal/apply path as the Guide;
  `rcommander resources status` remains the CLI resource view and the Guide shows the same
  measured overview (`guide_resource_lines`), including the explicit unknown-VRAM explanation
  and RCommander-owned engines. `rcommander config apply` writes through `Settings::save` and
  prints no secrets.
- Localization keys added in EN/CS/AR (both repository copies), including RTL and Arabic welcome
  labels; i18n key test passes. Keyboard focus follows egui controls; Escape/Return to files and
  all actions are ordinary buttons/widgets.

### Coverage by Guide category (verified on Windows fixtures only; Linux not run this slice)

| Category | State | Manual | Automated/config typed | AI-assisted | Verified Windows | Remaining limitation |
| --- | --- | --- | --- | --- | --- | --- |
| Language | Available | Yes | Yes — choice, immediate direction/labels | No assistant yet | Unit + UI + CLI | Linux native run pending |
| Appearance/theme | Partial | Yes | Yes — theme choice preview/apply/revert | No | Unit + UI | Colors editor stays in Settings; high-contrast visual check manual |
| AI fonts | Available | Yes | Yes — independent family/size, sample, apply/revert | No | Unit + UI | Full font-discovery edge cases (missing file recovery) not all re-exercised |
| File/editor/packer/network/FTP/GitHub/wallet/security/shortcuts/maintenance | Manual instructions + Settings jumps | Yes | Typed for proxy/theme/fonts/model settings; others destination-only | No | Registry destination coverage test | Not every page rewritten; destructive reset manual-only |
| AI providers (Ollama/Strata/DeepSeek/etc.) | Partial | Yes (Settings) | Connection enable typed; diagnostics read-only | No contextual assistant or guided installer yet | Unit/CLI | Ollama install/start, HF download/register, Strata wallet repair and temporary remote rescue not implemented in this slice |
| LocalMaxxer | Partial–Available | Yes | Detect/discover/use/edit fields; no Test inference button | No | Live engine evidence from earlier slice; typed Guide model tests | Browse-executable file picker, explicit startup/idle-unload controls, test-inference button and live Guide GUI run not yet done |
| Models/context/routing/agents/plugins/MCP/wallet/resources | Manual/diagnostic | Yes | Model context/enable typed; diagnostics/resources read-only summary | No | Unit/CLI | Agent runtime exposure of typed operations not yet verified; full resource admission in scheduler/verification pending |

### Acceptance scenarios (SG.1–SG.6) status

- Partially verified by unit model tests and one `egui_kittest` smoke: fresh profile language first
  (including `ar` RTL switch), first setup, theme apply, skip AI step honest status, AI font
  preview/apply/revert and file font unchanged, stale proposal rejection, save/resume/restart,
  corrupt progress untouched, return to files with panel state, Options destination coverage,
  provider-disable derived changes, LocalMaxxer bad-binary detection and field editing, secret
  step read-only and wallet jump. CLI smoke on an isolated temp profile verified `config list`,
  `inspect`, `preview`, `apply`, `search`, `diagnose` and persisted theme=dark.
- Not yet verified/implemented: real Guide keyboard traversal end-to-end, full first-run GUI
  launch, missing-font recovery, concurrent manual edit via UI while proposal pending, Ollama
  install path, HF download/registration, Strata repair/temporary assistant, SG.4 contextual
  assistant, SG.6 transcript changes, and all Linux runs. These remain open in the backlog; do not
  read this slice as SG.1–SG.6 closure.

### Update 2026-12-26 — provider capability catalogue and configuration history (POL.0c.2 / PROV.1–PROV.4)

- The headless provider operation catalogue (`rc-core::provider_operations`) and declarative
  provider plugin manifests (`rc-core::provider_plugin`) now exist as a verified slice; see
  [ProviderCapabilityArchitecture](ProviderCapabilityArchitecture-2026-12-26.md). SG.3–SG.6
  Guide chapters do not yet consume them: no Guide UI chapter contribution, no contextual
  assistant and no installation flows were added by this slice. The operation catalogue is
  ready for a future `setup.chapter` contribution in a plugin manifest once SG.3 begins.
- `rcommander config apply` no longer writes through raw `Settings::save`: it saves through
  `rc_core::config_history::SettingsHistory` with origin `cli.config.apply:<step>` and a
  stale-baseline guard; `rcommander config history [--json]`,
  `rcommander config inspect-history <version> [--json]` and
  `rcommander config rollback <version> [--keys=key1,key2] [--json]` inspect and restore
  previous configuration versions. Startup (`RCommanderApp::boot`) and the CLI recover an
  invalid `settings.toml` from the newest valid history backup and report what happened.
- Manual instructions remain first; nothing here changes the Guide's offline usability.
