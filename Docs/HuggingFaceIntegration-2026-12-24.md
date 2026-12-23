# Hugging Face in RCommander

Owner direction, 2026-12-24. Planned contract and acceptance cases. All HF steps are open.
[Roadmap](../ImplementationPlan.md) · [Evidence](../ImplementationStatus.md) · [Next work](../DevelopmentHandoff.md)

## User journey

In Model Library choose Hugging Face, search or paste a Hub model URL, select a
variant and choose a destination in either panel. Show what RC will download,
where it will go, which installed engine could run it and what remains unknown.
Offer **Download**, **Download and register** and **Test locally** as distinct
actions. An archive-only download is valid. For a runnable model, return the
local test result and make the verified binding selectable in chat or a media
task. Switching to a hosted provider requires its own review.

First reference case: inspect TrevorJS/gemma-4-26B-A4B-it-uncensored-GGUF, select
Q8_0 and show its real dependencies, bytes and hardware constraints. Use a tiny
fixture for automation. No particular architecture, size, performance, license
or availability is assumed. The user need not learn GGUF or Python to get a
plain explanation of compatibility. Advanced details remain available.

## Placement and ownership

- Extend phases 39.2–39.5, 39.7 and 39.9–39.11. Hub is a source of artifacts.
  A local Ollama, Strata or llama.cpp binding and an Inference Providers route
  are separate execution choices. A local endpoint may still forward remotely.
  Only offer verified capabilities. Keep ordinary file operations independent.
- Put Hub contracts in a headless library (candidate rc-huggingface after the
  reuse review). Use the existing owner profile, wallet, network broker,
  approved filesystem access, audit, workload journal, WaitService, Inbox,
  scheduler, model catalogue, quota and receipts. No second credential store,
  task queue or unrestricted downloader. No inference slot while waiting for
  access, bytes or review. UI and agent calls use the same validated actions.
- Persist an owner-scoped manifest with repository type and ID, immutable commit,
  selected variant, relative file paths, sizes, available verified hashes and
  provenance, dependency revisions, license evidence, chosen root, install
  state, runtime/version and separately observed test results. Never persist
  credentials, signed download URLs or private prompt contents there.
- Separate remote discovery, local presence, verified integrity, engine
  registration, successful execution and loaded state. Recheck live authority
  on resume and before effects. Sharing bytes must never share private metadata,
  credentials, acceptance decisions or permissions between users.
- Background operations report actual progress, allow cancellation and survive
  restart. All UI strings in EN/CS/AR in both locale trees. Test RTL, keyboard,
  narrow views, screen reader labels and profile changes. No network, journal
  scans, file hashing or model execution on the render thread.

## Delivery steps and acceptance

### HF.1 — Accounts and authorization

Support anonymous public discovery, browser OAuth with PKCE for a registered
public application, device authorization for headless use and a fine-grained
token fallback. Never embed a client secret in a distributed binary. Display
account, granted capabilities, expiry when available and stored-key status.
Allow multiple accounts per owner, connection check, switch, reconnect, revoke
and logout. Keep local removal distinct from verified remote revocation.
Separate gated content, private and organization reads, paid inference and
writes. Request only the scopes required by the chosen action. A user opens
the official page for gated access and RC rechecks the result. Never accept
terms silently. Missing credentials may lead to a legitimate access request
or a public alternative.

Test wrong OAuth state, expired or reused code, denied device flow, failed
wallet persistence, two owners, token rotation, revoke during pagination or
download and restart. Reject stale replies. Check logs, errors, prompts,
exports and receipts for secrets. Do not silently import a global CLI login.

### HF.2 — Catalogue, account views and model cards

Use Hub API pagination and search, direct ID/URL, personal and accessible
organization repositories, collections and local favorites. Filter by task,
language, author, license, format, quantization, size, popularity, date,
compatible engine, hardware fit and hosted availability when known. Show card,
files, branches/tags, history, examples, base model, restrictions and source
links. Distinguish author claims from RC measurements. Treat cards, file names
and examples as untrusted display data. Never run instructions from them.

Test stable pagination, stale searches, restricted or missing fields, malicious
Markdown, 401/403/404/429, offline cached views, conflicting metadata and no
private search results after profile change. Anonymous browsing needs no key.

### HF.3 — Reviewed downloads and storage

Resolve a moving ref to a commit before review. Build a selection manifest for
one file, a complete shard set or a full pipeline. Include necessary configs,
tokenizers, indexes and requested optional components. Show download and
installed bytes, existing verified content, staging space, destination and
license before starting. Avoid unrelated quantizations and duplicate storage.
Disclose unavoidable runtime copies. Support pause, resume, cancel, integrity
verification, update diff, side-by-side versions, rollback and safe removal.

Use authorized destinations including the opposite panel. Reject traversal,
symlink escapes, path collisions and target swaps. Stage partial files on the
target volume. Bind resume to revision, length and validator. Reacquire expired
URLs through the broker, validate each redirect and never forward Hub bearer
tokens to third-party hosts. Account for CDN/Xet delivery, proxies, byte budgets
and retry delays. Verify available authoritative digests using their declared
algorithm. A local checksum alone cannot prove upstream authenticity. Label
unknown integrity. Publish only a complete validated manifest atomically.
Removal must distinguish unlinking an engine binding from deleting shared files.

Test interrupted range and ignored Range, changed ETag, wrong digest, missing
shard, full disk, revoked access, process crash, concurrent same-file requests,
Windows paths and deletion while another binding references the model.

### HF.4 — First working local GGUF route

Start with one supported GGUF variant. Detect architecture, tokenizer/chat
template, split parts and optional projector requirements. Register through
the installed Ollama interface or verified llama.cpp path, preserving the
selected root and disclosing any copies. Detect actual Strata support before
offering it. Never silently convert or requantize. Allow managing an existing
local file without another download.

Test selection among multiple variants, incompatible engine/version, missing
projector, failed import and rollback. Demonstrate search → selected panel →
restart → register → local prompt → recorded response → safe unregister.
Verify the actual local route without hosted fallback. A recording test shows
the contract only. Record a separate authorized native smoke with engine,
revision, OS and hardware before claiming real compatibility.

### HF.5 — Hardware advice and benchmark feedback

Estimate disk, RAM, VRAM, context/KV overhead, concurrency, offload and media
resolution/frame costs separately. Detect OS, GPU backend and runtime version.
Return verified, estimated, incompatible or unknown with reasons. Use phase 45
results keyed by exact model revision, variant, runtime, device and settings.
Keep quality-first evaluations distinct from speed and capacity probes.

Test CPU-only, AMD RX 6600 with 8 GB VRAM and 128 GB host RAM as a reference
profile, insufficient disk, busy GPU and missing readings. Never infer that
host RAM guarantees GPU compatibility. Show measured throughput separately
from estimates and leave user-selected storage unchanged.

### HF.6 — Managed local runtimes

Provide optional isolated, versioned Transformers and ONNX Runtime workers.
Inspect configurations, Safetensors shards and dependencies as data. A file
extension alone cannot determine a loader. Report unsupported legacy GGML or
pickle-based checkpoints explicitly. Keep custom repository code disabled by
default. Dependency installation, executable code and network access require
separate reviewed actions. No mutation of system Python or production runtimes.
Use restricted workers, approved paths and bounded IPC. Record versions for
reproducibility and support repair, rollback and removal.

Test conflicts between environments, malicious config, unavailable wheels,
crashed worker, CPU fallback by choice, offline reload and clean removal.

### HF.7 — Images and video

Use phase 42.5 and isolated Diffusers or a verified external engine. Resolve
pipeline components from model_index.json and referenced configs, including
text encoders, tokenizers, scheduler, VAE and weights where required. Support
text-to-image, image-to-image, text-to-video and image-to-video where available.
Review dimensions, duration, seed, frame rate, memory, output location, inputs
and provenance. Allow background jobs, cancellation, preview and opening the
result in a panel or compatible Craft tool. Link outputs to Chats/Media using
portable relative references when the session owns them.

Test a tiny local pipeline, missing component, unsupported modality, partial
output, cancellation, memory exhaustion and denied upload. Record separate
image and video evidence. A still image alone does not demonstrate video.

### HF.8 — Audio and specialist models

Expose capability-specific tasks for STT, TTS, music/audio, OCR, background
removal, upscaling, embeddings and reranking. Use typed inputs and outputs,
media bounds, supported languages and local tools. Keep unsupported tasks
unavailable with reasons. Test transcript time ranges, output formats, absent
language support, mismatched embedding dimensions and cancellation.

### HF.9 — Hosted Inference Providers

Resolve actual model/task/provider availability at dispatch. Show destination,
account, inputs leaving the machine, provider selection, known prices and
budget. Reuse existing disclosure, transfer, egress, quota and settlement.
No silent local-to-cloud fallback. Downloads never grant inference authority.
Unknown charges require explicit review and a bounded policy. No automatic
replay after an uncertain paid effect. Test unavailable routes, changed price
or provider, revoked scope, timeout after send and duplicate settlement with
recording transports only. No paid tests under the present authorization.

### HF.10 — Agent discovery and use

Give agents scoped discovery, inspection, planning, download, registration,
test and use actions via the existing tool broker. Agents may independently
research public alternatives within approved access. Add an informational
Discovery inbox item with source, usefulness, compatibility, license evidence,
cost and proposed experiment. Distinguish missing access from an explicit
denial. Notify the owner of finds and planned changes. Use existing grants
when sufficient. Otherwise request the specific missing permission and release
the slot while waiting. No implicit account creation, acceptance of terms,
installation, spending, publication or disclosure of private data.

Test discovery without mutation, rejected or narrowed approval, natural reply,
stale manifest, changed destination, restart and isolation of room participants.
A model card cannot authorize its own installation.

### HF.11 — Datasets, adapters and learning

Browse versioned datasets and splits. Track source rights, consent, lineage,
base model compatibility, adapter revisions, validation and rollback. Separate
private notebooks from approved training examples. Link to phase 45 held-out
evaluations. No training on private chats by default. Test mismatched bases,
revoked dataset access, private sample exclusion and regression rollback.

### HF.12 — Repository management and publication

Manage authorized model, dataset and Space repositories where supported.
Provide card edits, file changes, collections, history and preview of publication
with exact owner, visibility, revision, diff, license, attribution and secret
screening. Separate write, publish, visibility change and deletion permissions.
Recheck the remote head and reviewed payload before mutation. Keep receipts
and reconcile uncertain results without duplicate publication. Test stale head,
private-to-public change, denied organization access and repeated confirmation
against a mock Hub. Never publish real artifacts as a test.

## Integration gates

Start HF.1–HF.4 after the P2 desktop worker can run without blocking interaction.
Use a minimal HF.5 preflight from the first download. HF.6 precedes local HF.7/8
workers. HF.9 is optional and independent of local execution. HF.10 consumes
only actions already verified for a human. HF.11/12 add separate data and
write contracts. Track each capability and platform independently. No blanket
claim of support for every repository, model or engine.

For each slice write failing tests first, use isolated profiles and synthetic
Hub/worker fixtures, then verify the thin desktop and agent paths. Record
exact commits, commands, results, skips and remaining gaps. Never require
network credentials for normal CI. Check current upstream contracts before
coding. Public documentation links follow.

- [Hub API](https://huggingface.co/docs/hub/api), [OAuth](https://huggingface.co/docs/hub/oauth),
  [tokens](https://huggingface.co/docs/hub/security-tokens), [gated models](https://huggingface.co/docs/hub/models-gated)
- [Downloads and snapshots](https://huggingface.co/docs/huggingface_hub/guides/download),
  [GGUF with Ollama](https://huggingface.co/docs/hub/ollama), [Ollama import](https://docs.ollama.com/import)
- [Diffusers loading](https://huggingface.co/docs/diffusers/using-diffusers/loading),
  [Inference Providers](https://huggingface.co/docs/inference-providers/index)
