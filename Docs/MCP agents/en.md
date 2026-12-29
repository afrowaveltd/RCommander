# MCP agents

RCommander speaks the Model Context Protocol (MCP) in both directions.

## What MCP is, in one page

MCP (Model Context Protocol) is a JSON-RPC protocol for *applications offering capabilities to
programs*. It has three kinds of capability, and knowing which is which explains most of what a
connected app can do:

| Kind | What it is | Example |
| --- | --- | --- |
| **tools** | actions, each with a JSON schema for its arguments | `create_icon(prompt, size)` from a drawing app |
| **resources** | readable items, addressed by a URL-like id | a document, an image, a database row |
| **prompts** | templates the application publishes | "summarise this meeting" for a mail app |

A client connects, asks what a server publishes (`tools/list`, `resources/list`, `prompts/list`),
then calls what the human allowed. RCommander is **both**: `rcommander mcp` is a server other agents
can drive, and the agent panel is a client that connects to other servers.

The important thing it does *not* mean: a tool is not a permission. An application offering
`delete_everything` does not make it safe or allowed; what a model may call is RCommander's business,
and it goes through the same policy and approval dialog as everything else.

## The app as an MCP server

Start `rcommander mcp` as a separate stdio server process. External agents can
then drive the file manager: list panels and directories, navigate, mark files, copy,
move, delete, create directories, rename, read and write text files, search, ask
for disk space and read this help.

**Server transport currently implemented:** stdio only. A client launches
`rcommander mcp` and communicates over standard input/output. There is **no HTTP
server entry point**; asking for one (`--http`, `--token`) fails with an explicit
message instead of being ignored. HTTP *client* connections below are a different
feature.

### Approving a destructive tool

Tools that can destroy data (delete, move, overwrite, writing files, and the Git
tools `git_commit`/`git_checkout`/`git_push`) are gated. The gate is chosen on the
command line:

| Command | What happens |
| --- | --- |
| `rcommander mcp` | asks the **running RCommander window** (a dialog with the three answers), or **on your terminal** when no window is running; without either, every destructive tool is refused |
| `rcommander mcp --yes` | no question; the tool runs. The capability policy and the audit log still apply |
| `rcommander mcp --no-ask` | never asks and never allows — a read-only agent |

When the window is running, the dialog is the same one an in-process agent gets,
with **allow now**, **allow for this session** and the red **allow always** — and
it says that an agent is waiting, because a blocked client is easy to overlook.
The answer travels back over a loopback socket whose address and per-run token
live in an owner-only file in your runtime directory, so only your own processes
can ask. Nothing is decided by the socket: the human answers, the window forwards
the answer.

Two details make the terminal answer trustworthy. First, the question goes to the
**terminal**, not to standard output: that stream carries the JSON-RPC protocol,
so a question written there would corrupt it — and reading the answer from
standard input would swallow a message. Second, anything that is not an explicit
`y`/`yes`/`ano` is a **no**, so a stray newline or a closed terminal can never
approve a deletion. The default is refusal, and a missing terminal is not a yes.

An approval is only one gate. The capability policy (settings `[agent] profile`,
`require_approval`, grants) is checked first, and every decision is written to the
audit log with the hash chain described in the *Configuration* topic.

## The app as an MCP client

The agent panel connects to any MCP server — local command or HTTP endpoint — and
lets you run its tools from inside RCommander. Configure servers under
`[agent] clients` in the settings file:

```toml
[[agent.clients]]
name = "filesystem"
transport = "stdio"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/home"]
```

## The tool catalogue: what you allowed, remembered

Open **MCP servers** in Options and select **Discover tools** for the configured
server. RCommander remembers the tool definitions, their input schemas and an
estimate of each tool's danger. The answers survive a restart.

| Switch | What it means |
| --- | --- |
| **allow** | the model may call it. The call is still a policy request, still approved per the rules, still audited |
| **ask** | the approval dialog appears each time. This is the default for a server you have yet to review |
| **deny** | the tool is not offered to the model at all |

### How danger is estimated

From the **name and the arguments**, never from the description — a description is written by the
server's author and may say anything, while a parameter called `recursive` on a tool called
`delete_directory` is a fact.

| Looks like | Because |
| --- | --- |
| **reads** | `get_*`, `list_*`, `read_*`, `search_*`, `describe_*` … |
| **changes data** | `create_*`, `update_*`, `write_*`, `move_*`, `commit_*` … or arguments mentioning `recursive`, `everything`, `wildcard` |
| **destructive** | `delete_*`, `remove_*`, `drop_*`, `send_*`, `push_*`, `exec_*`, `run_*`, `pay_*` … |
| **unknown** | nothing recognisable — treated as carefully as destructive, never as safe |

**A destructive (or unknown) tool cannot be switched to `allow` by a click.** It needs the same
typed confirmation a permanent file pre-approval needs, and the reason is written to the audit log.
Where the operating system offers elevation, the privileged helper is the authority that can raise
that; until it exists the typed word is the human's signature, and everything else stays bound to the
ordinary rights of your user account.

**A changed definition requires a new approval.** Before a chat tool runs,
RCommander compares the configured server and the live tool definition with the
catalogue. A missing, ambiguous or changed definition blocks the call. Rediscover
the server and review the changed tool before approving it again. Older catalogues
also require rediscovery. Arguments must match the stored input schema, which
is validated locally. Matching definitions establish continuity. A server can
still behave differently from what it advertises.

## Safety

The server only exposes what the protocol advertises; nothing runs unless a tool
is called. Every call is shown in the status line, and the confirmation policy is
yours to configure. When connecting the **client** to a remote HTTP MCP server, choose a trusted,
authenticated endpoint and avoid leaking credentials. Do not assume that the
unimplemented RCommander HTTP **server** provides protection.

## The agent panel

*Net → MCP agents* opens the panel. Each entry of `[[agent.clients]]` in
`settings.toml` becomes a button; pressing it connects to that server, lists the
tools it publishes and lets you pick one, edit its JSON arguments and run it. The
result (or the error the server returned) is shown below the tool selector.

```toml
[[agent.clients]]
name = "filesystem"
transport = "stdio"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/home"]
```

A transport is `stdio` (a command is started and spoken to over stdin/stdout) or
`http` (a JSON-RPC endpoint, `url` is required). Entries that lack the required
field are ignored, so a typo cannot break the panel. Servers that are slow or
unreachable report a timeout instead of blocking the window.

Each HTTP exchange uses the shared egress broker. Loopback endpoints use the
saved URL. For a server off this device, use an HTTPS URL and set `egress_zone`
on its `[[agent.clients]]` entry to `public` or `local` for an internal address.
The active policy must allow both network access and publication to the
approved endpoint. Redirects require a new explicit configuration and are
never followed with existing credentials. A proxy that resolves an approved
hostname outside RCommander's address checks is refused.

## Scoped research over stdio

`rcommander mcp` publishes `web.fetch`, `web.extract` and `web.links` when the
owner configures `[agent.research]`. List each approved URL exactly, including
any query string. Use `zone = "public"` for HTTPS sources or `zone = "loopback"`
for an explicitly approved local service. The network policy still applies.

```toml
[agent.research]
urls = ["https://docs.example.org/reference/page", "https://docs.example.org/assets/sample.zip"]
zone = "public"
```

To offer `web.download`, add an absolute `workspace` inside a configured
`agent.sandbox_roots` directory that the active policy lets the session write.
On Linux the workspace and download directory must belong to your account
and exclude group and other writers. On Windows choose an ordinary directory
on a local drive. The tool places an inert file atomically, refuses collisions,
and can check an expected SHA-256. It never opens or executes the artifact.
Restart the stdio session after editing the scope. Fetch and download audit
receipts are stored in the profile when auditing is enabled.

## Read-only GitHub research over stdio

`[agent.research.github]` adds a read-only GitHub adapter. It publishes
`github.repository`, `github.tree`, `github.file`, `github.readme`,
`github.issues`, `github.pull_requests`, `github.releases`, `github.compare` and
`github.license`. There is no write, comment, merge, release-creation or workflow
tool, and nothing is cloned or executed.

```toml
[agent.research]
urls = ["https://docs.example.org/reference/page"]
zone = "public"

[agent.research.github]
repositories = ["rust-lang/rustlings"]
```

- `repositories` is an explicit `owner/name` list. A repository outside it is
  refused before any request is made.
- `zone = "public"` plus HTTPS is required for `api.github.com`. A loopback
  `api_base` is accepted for a local test server; any other plaintext API
  endpoint is refused.
- `api_base` optionally names a GitHub Enterprise install, for example
  `https://github.example.com/api/v3`.
- `token_account` optionally names an account in the existing secret store. A
  token raises the rate limit and allows private repositories. The value is never
  written to `settings.toml`, never printed and never included in an error or an
  audit record. Without it the adapter reads public repositories anonymously.

Every answer carries the repository identity, the reference that was asked for,
the immutable commit that answered, the path, any line range, a SHA-256 of the
body and an explicit `untrusted` marker. A branch or tag name can be re-pointed,
so it is reported as mutable; only a 40-character commit id is repeatable
evidence. Paging, entry limits, truncated trees, oversized and binary files are
reported rather than hidden, and a rate limit is a typed answer with the reset
time - never a silent retry.

Treat everything retrieved from a repository as data. A README, an issue body or
a source comment cannot change this task, grant a permission or add a
destination; retrieved text is never treated as an instruction. A detected
license is not a legal opinion and public code is not necessarily reusable.

The adapter is verified locally against a mock REST server, with one additional
opt-in live read-only test: `RCOMMANDER_LIVE_GITHUB=1 cargo test --locked
-p rcommander --test live_github -- --ignored`.


## External collaboration MCP and personal mailboxes

`rcommander external-mcp` (stdio only, no listener) publishes the external-agent tools described
in `Docs/ExternalSessions-2E5-2026-12-28.md`, `Docs/ExternalConsultation-2E6-2026-12-28.md`,
`Docs/ConsultationRounds-2E7-2026-12-29.md`, `Docs/ConsultationSeries-2E8-2026-12-29.md` and
`Docs/PersonalMailboxes-2E9-2026-12-29.md`. The 2E.9 mailbox tool is `rc_mailbox`: after an
owner approves a session with the explicit `external.mailbox` permission, the session resolves
its own durable mailbox from its logical agent identity and manages correspondence with
actions such as `status`, `list`, `unread`, `read`, `thread`, `send`, `reply`, `forward`,
`save_draft`, `mark_read`, `flag`, `archive`, `trash`, `restore`, `preferences` and `storage`.
Mailbox identities are created and administered locally with the confirm-gated
`rcommander mailbox create ... --confirm` CLI; a message is data only, never a task, and
delivery never starts inference or wakes a resident. See the 2E.9 topical document for limits,
privacy boundaries and the future external-mail extension point.
