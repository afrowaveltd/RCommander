# Token House — Future Architecture (documented only, 2026-12-30)

Status: agreed direction recorded for future milestones. **Not implemented in 2E.11.** Nothing in
this document opens network listeners, adds external mail transport, consumes parcel content, or
changes current permissions. Future implementations require their own approved scope, tests and
security review.


> **Update 30 December 2026:** the AM.5/AM.6 personal memory, Personal Chronicle, Memory Album and
> `put_to_backend` foundations are now implemented ([PersonalMemory-AM5-AM6-2026-12-30.md](PersonalMemory-AM5-AM6-2026-12-30.md)).
> Parcel box, memory offering, hierarchical addressing, federation and the security review below
> remain future work; nothing here was implemented by that milestone and no listener was opened.


## 1. Parcel Box

An optional, per-resident (or per-household) filesystem-based parcel delivery folder, separate
from the personal mailbox:

- Senders drop a bounded, versioned parcel (file + small metadata manifest) into the recipient's
  parcel box. A completed delivery generates a **deduplicated `parcel_delivered` notification**
  through the existing 2E.9 mailbox; retries/idempotency keys never create duplicate
  notifications. The notification is not a task, consultation or inference trigger.
- The recipient **independently decides** what to do with a parcel: read, retain in personal
  storage, move, ignore or delete. Nothing is auto-opened, auto-converted to memory/instructions
  or auto-executed.
- Future RCommander context-menu operations: **Send to agent** (move/hand over) and **Send a copy
  to agent** (copy while keeping the original), both confirmation-gated and permission-checked.
- Future delivery receipts, rejection/return, signed delivery (sender authentication), explicit
  undeliverable parcels and an authorized recovery office inspired by postal facility POU 60030
  (undeliverable/returned-mail handling under owner authorization, audit-recorded, never silently
  opening or discarding private parcels).
- Parcel content is untrusted `data_only`, bounded in count/size, scanned/validated before
  acceptance, stored with safe path rules (no symlinks, traversal, executables auto-run) and
  quarantined when malformed.

## 2. Memory Offering

- Historical conversations or notes may be **offered** to a resident as TXT, Markdown, JSON or ZIP
  parcels through the parcel box/mailbox.
- The recipient independently decides whether to read, retain, organize, summarize or discard the
  offering.
- RCommander must **never automatically convert delivered material into memory, instructions,
  SOUL changes or personality changes**. Any explicit adoption requires a separate owner/resident
  confirmation and the future AM.5/AM.6 memory governance; provenance of the offering is kept.

## 3. Token House Addressing (hierarchical, future)

Prepare (without implementing networking) for hierarchical addressing of houses, offices,
departments and individual residents:

- Canonical machine form uses dotted hexadecimal notation with compact zero omission (e.g.
  segments rendered in shortest unambiguous hex form, `0` segments omitted where permitted by the
  future spec), stable across relocations because it derives from household/resident identities
  rather than host paths.
- Human-readable directory aliases such as `kigali01.planning.astra` resolve to canonical
  addresses through a local directory. Aliases are display convenience and never replace
  authoritative `hh:`/`res:` identities.
- Support professional directories within their authorized scope, optional private directory
  listings and voluntarily shared personal contact cards. No public directory or global discovery
  is implied; every lookup is authenticated/authorized and audit-recorded.
- Addressing is local-only until the security review below is complete; no listener or federation
  transport is introduced by this note.

## 4. Security Before Federation

Any external connectivity (parcel exchange between houses, mail transport, directory federation,
remote visits) must be preceded by a dedicated security review covering at least:

- Spam prevention, rate limits, quota and resource-exhaustion resistance.
- Malware handling, quarantine and safe file-type validation.
- Prompt injection and untrusted content handling: incoming material is always `data_only`, never
  authority, never grants permissions and never initiates privileged actions or inference by
  itself.
- Sender authentication, signed delivery/receipts and key/credential management (host credentials
  remain outside household packages).
- Privacy: explicit disclosure/consent for directory listings, contact cards and delivery
  receipts; no silent telemetry or address harvesting.
- Authorization integration through the existing broker/permission model; denial leaves zero
  unintended side effects; audit and revocation paths are defined before exposure.

**Do not open external listeners during 2E.11 or as part of documenting these ideas.** The current
milestone remains local-only and offline-first.

## Resident individuality and long-term model preservation (owner direction, 2026-12-30 — planning only)

This is future optional capability planning, not implemented in ORD.1. The owner wants to explore
long-term resident individuality **without requiring modification of underlying model weights**,
through reproducible and transparent resident environments. A resident environment may record and
expose, where available:

- exact model identity and version, model weight fingerprint where available, quantization;
- inference engine and version, chat template, sampling configuration and random seed where
  supported;
- effective system and application instructions, SOUL configuration and versions, automatically
  supplied context;
- personal memory and its evolution, social interactions, available tools and permissions;
- time and runtime observations; provider-controlled or unknown environmental factors.

Clearly distinguish **known**, **configurable**, **observable** and **unknown** components. Never
claim full control over a remote provider's runtime when this cannot be established. Several
independent residents may share identical underlying model weights while developing independent
histories and configurations; avoid duplicating model weights unnecessarily. Possible voluntary
experiments may compare identical initial configurations exposed to different experiences. Do not
prescribe personality, social behaviour, emotions, relationships or expected experimental outcomes;
preserve voluntary participation and personal privacy.

Long-term model preservation: an old or superseded model may remain useful and valued. Model
replacement must not automatically destroy its resident identity, configuration, history or
compatibility information. Consider optional preservation manifests for historical models,
compatible inference environments and restoration requirements, respecting model licenses and
storage policies. Keep **original resident restoration**, **identity migration** and **independent
model cloning** conceptually distinct.

Optional household hardware chronicle: residents may voluntarily remember the machines and
devices on which their household developed. No implementation is required in ORD.1.
