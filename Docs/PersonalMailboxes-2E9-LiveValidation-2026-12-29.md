# Live local-model validation — personal mailboxes (Milestone 2E.9)

Date: 2026-12-29
Scope: optional live validation with already-installed local inference only; no paid/cloud
provider, no Hermes profile change, no model download, no new service, no external email, DNS or
network listener.

## Environment and procedure

- Windows 11, existing local Ollama daemon at `127.0.0.1:11434`, model `granite4.1:8b`
  (`think: false`, temperature 0.25, fixed seed); isolated temporary `RCOMMANDER_CONFIG_DIR`;
  real debug `rcommander` binary, real `external-mcp` stdio child process and real `mailbox` /
  `external-sessions` CLI processes; synthetic identities `owner` (human) and `agent.alpha`
  (resident).
1. Owner CLI created both durable mailboxes with `--confirm`.
2. While **no resident process or session existed**, the human sent the synthetic welcome letter
   (“Hello, welcome home. When you have a free moment, please tell me what kind of projects
   interest you.”) to `agent.alpha@tokenhouse.local`.
3. A new resident process appeared later, requested a session with logical identity
   `agent.alpha` and only `external.mailbox`, and the owner approved it.
4. The resident called `rc_mailbox status since=1`, `unread limit=1` (headers only), then
   explicitly `read` the message. Only then a local Ollama completion generated a short reply
   (2–3 sentences), which the resident voluntarily sent through `rc_mailbox reply`.
5. The process shut down; the human CLI listed the inbox, read the thread with bodies and exported
   the mailbox.

## Observed result (sanitized)

- Delivery while offline: `delivered: true`, message `msg:592ba1bf1c6baaac`, thread
  `thread:8384af6b17bfe48e`; no resident session existed at send time.
- Activation discovery: `unread_count = 1`, `total_messages = 1`, `new_messages_since = 1`,
  mailbox address `agent.alpha@tokenhouse.local`.
- Headers-only unread/list: `total = 1`, serialized response did **not** contain the body text;
  explicit read returned `content_trust: "data_only"`.
- Voluntary local-model reply (real model text, 40 eval tokens, ~60 s on local hardware):
  “Hello! I'm thrilled to hear from you. Projects that interest me include developing innovative
  AI applications that enhance user experiences and creating sustainable technology solutions to
  address environmental challenges. Looking forward to our conversation!” — sent as a reply in
  the same thread (`thread_id_preserved: true`).
- Durable thread after resident process shutdown: human inbox total 1, thread entries 2 with
  subjects `Hello, welcome home` and `Re: Hello, welcome home`; portable export contained 2
  messages and excluded credentials.

## Limits

This runs a small synthetic human→resident→human exchange with one local model; it verifies
real-process offline delivery, deliberate discovery, context-efficient headers, real local-model
voluntary reply and durable thread continuity. It does not test multiple residents, attachments,
external mail transports or GUI clicks (covered by deterministic tests where applicable). No
paid inference, cloud model, download, external email or configuration of the active Hermes
profile was involved.
