# Agent chat

The chat is a conversation with a language model *inside* the file manager, so you
can ask about what you are looking at without switching windows. Open it from
**Agent → Agent chat** or **Show → Agent chat**, or with the `cm_AiChat` command.

## What it does

- The answer is **streamed into its message** in the transcript: text appears
  where it will stay while the model is still generating. An analysis answer is
  marked *Being read now — not yet verified* until its range is accepted; accepted
  reports stay in the same message. *Stop* or a failure keeps the text already
  shown and adds the reason below it.
- If a turn fails or you stop it, its exact prompt returns to the box when the
  box is empty. A newer draft is never overwritten: the failed prompt waits
  beside the box, and one click swaps the two so you can continue with either.
  The swap sends nothing.
- Follow-up questions can recall earlier eligible messages. When a configured
  model has a known context limit, RCommander fits relevant history around the
  current turn and may quote excerpts of earlier exchanges. The transcript
  stays intact. Private panel and original-file content stays local by default.
- *New conversation* clears the transcript and starts from scratch.
- `Enter` sends, `Shift+Enter` adds a line — so multi-line questions work.

## Copy code and bring terminal output back

After an answer finishes, select **Copy code** on a fenced block to copy its
contents with the original spacing and line breaks. **Copy response** copies
that message's Markdown. **Copy response to clipboard**, beside **Paste clipboard
text**, copies the latest answer in Markdown. When original analysis produces a
consolidated answer, the footer copies that answer. Until then, the incomplete
response copies confirmed range findings. A failed consolidation leaves those
findings available to copy. The operating system manages the copied text.
Review commands before using your terminal, especially
when the chat flags multiple lines or hidden control characters. Copying is a
desktop action that works with agent execution denied.

Run the reviewed command yourself if appropriate, then copy its output. Select
**Paste clipboard text** beside the chat input to append up to 16 KiB of text to
your draft. The inserted section is labeled as untrusted data. Review and edit
it, then select **Send** to analyze it with a verified local model.

If [ToClipboardTool](https://github.com/afrowaveltd/ToClipboardTool) is already
installed, run an example from your own Bash terminal to print and copy output
in the same step.

```bash
printf '%s\n' 'service=demo status=ok' | to-clipboard
```

In PowerShell, an equivalent pipeline is:

```powershell
Write-Output 'service=demo status=ok' | Out-String | to-clipboard
```

The helper replaces the desktop clipboard contents. Return to the chat and
select **Paste clipboard text** to review the captured output.

## In a panel, beside the files

The chat can live **in a panel** instead of in its own window, which is what you
want when the conversation is about the directory you are looking at:

- *Agent → Chat in the other panel* or *Show → Chat in the other panel* (`cm_ChatPane`) puts the chat in the
  **passive** panel, so the files you were reading stay on screen. The panel that
  showed the chat takes the focus. Both chat opening actions are also in the
  file panel's background context menu. Repeating the panel action from the
  chat itself keeps the file list visible.
- `cm_SrcChat` / `cm_TrgChat` toggle it in one named panel.
- **Show files** in the pane's header, Agent or Show menu (while a pane shows
  chat), or `cm_ChatFiles`, puts the listing back —
  in both panels at once, because two chat panes would leave no file list at all.

The listing is never thrown away while the chat is shown: switching back restores
the same directory, the same cursor row and the same selection, so a question
about "the third file" does not cost you your place. Both arrangements can be
open at once; the window and the pane share one conversation and one model.

## Automatic panel context

For an Ollama model with local weights on a loopback connection, each question
can include a fresh snapshot of the opposite panel, or both panels from the
separate window. It covers permitted local directories, the cursor and marked
names, plus up to 24 visible entries per panel with name, kind and size.
RCommander checks the active read policy, skips links and shortens long names.
When the snapshot would exceed the routed model's context or quota, the
question can still go through on its own. The snapshot uses metadata from the
listing and grants no file permissions.

If Ollama cannot confirm local weights, or the provider runs elsewhere,
RCommander withholds the snapshot and earlier answers that might contain its
metadata. If you share a chat export, review its replies for sensitive names.


Panel metadata covers names and attributes. A verified local, tool-capable
model can also request a guarded read of one selected original. If the model
prints a call as text, RCommander uses the existing structured-call retry.

When a local model uses the selected-document tool, long pages, sections, sheet
ranges or slides can arrive in fragments of up to 8 KiB. Each fragment carries
the document revision and byte offsets in the extracted text. The tool gives
the model a cursor to continue within the same unit.

## Analyze a large original

Select one local UTF-8 file and choose **Analyze with agent**. Send a question
such as “Which errors recur in this log?” or “Where are the service settings
defined?” For files over 8 KiB, RCommander reads and analyzes up to eight
consecutive excerpts per batch with a verified local model. This workflow also
supports text-only models.

The chat shows the local-only status and how many bytes have been reviewed.
Open **Analysis details** for the pinned source, text encoding and **Return to
chat**. The details close when a question or continuation starts. You can reopen
them during analysis. Each report shows its source span. A small overlap helps with records split
across excerpts. Each request carries a short summary of earlier work. The
reports are model interpretations, and the displayed byte spans let you check
the original. Full coverage means every byte was supplied to a completed
request. Accuracy and exact counts still depend on the analysis.

Use **Continue analysis** after a batch or after **Stop** to return to the last
confirmed byte. You can navigate elsewhere while it runs. The source stays
pinned and continuation keeps the current chat draft. A changed, replaced,
deleted, or newly denied source stops progression. To analyze the new version,
select it and send a new question. Continuation lasts for the current chat
session. The original stays read-only.

For a selected PDF, RCommander uses Poppler to extract text and reports
coverage in pages. It checks the PDF's contents against the recorded revision
before sending page text or using its findings in a chat summary. A detected
change drops its saved page coverage and findings from the active analysis.
Other selected sources can finish. Select the revised PDF and start a new
analysis to include it.

For a selected DOCX or ODT, chat reports coverage by heading-based section.
For XLSX or ODS it uses named cell ranges, and for PPTX or ODP it uses slide
numbers. RCommander extracts their text locally. ODS analysis can cite stored
cell values and formula expressions. It leaves the formulas unevaluated.

A page, section, sheet range or slide whose extracted text is larger than one
request is read in parts. Each finding names the part and its byte span, the
unit is counted as covered only after its last byte was supplied, and a
changed source still stops the analysis.

While unread content remains, **Summarize what has been read** combines the
confirmed findings and labels the answer with its verified coverage.
You can continue reading after a partial answer. The transcript keeps the
earlier answer with its original coverage. **End analysis** stops further
reading and synthesis for that question and retains the available findings.

When reading settles, the chat combines the findings into one answer to your
original question. The combined answer is written live into its message with a
**Composing the answer…** label while it is produced, and the finished text
replaces that same line. If one report already covers the only selected source,
that report is the answer. If consolidation fails, **Retry synthesis** checks
the sources again and reuses the confirmed findings when the sources and
provider authorization are still valid. The range reports remain in the
transcript for inspection.

Marks take precedence over the highlighted file. When you select a new source
and send another question, the chat shows the exact paths for **Add** or
**Replace**. Your choice applies to those paths even if you navigate again
while the question is open. **Keep existing** remembers the reviewed
selection. Removing a source from Analysis details removes it from future
requests and document composition. You can still continue the other sources
from their confirmed positions.

Choose **Send** to analyze the selected files on this device. To use the
remembered remote model, check **Use a remote model** before sending. The
confirmation lists the destination, selected files and question. Choose **Yes**
to send the same task, or **No** to keep the draft. Leave the checkbox clear
and send again to process it locally. Decline if you are unsure whether the
material is sensitive.

For original analysis, the provider receives file excerpts and the findings
needed to continue the same analysis. A small text workspace can be sent in
one request. For a larger workspace, one approval covers successive batches of
the reviewed question, including findings needed by later batches. The
confirmation shows the files, provider, time limit and maximum number of
requests. Changes to the files, question or destination require a fresh
review. Resuming after the approval expires or after reopening RCommander
also asks again before sending more. **Stop** cancels the running request.
**Revoke remote analysis access** ends approval for further requests.

On Linux and Windows, workspace analysis reads PDF, DOCX/ODT, XLSX/ODS
and PPTX/ODP working copies using their own pages, sections, sheet ranges or
slides. It reports text-file coverage in bytes and counts sources when the
selection has different units. PDF text requires Poppler. Remote review covers
disclosure of the extracted text. Document reading is available in analysis.
The workspace edit workflow accepts text copies.

RCommander reads large workspaces in ranges sized for the selected local or
reviewed remote model. It advances automatically and saves each confirmed
range. **Pause** lets the active range finish and saves it before pausing. **Stop** cancels the active
request and keeps the last confirmed range. Use **Continue analysis** to
resume after a pause, stop or provider interruption. If a copy changes,
restart the analysis to review the new version. **Create a document** brings
findings from the workspace copies into one draft. It combines reports by
file, checks relationships across files and prepares a project summary in
requests sized for the local model. The draft lists confirmed source ranges
so you can check the model's findings and assumptions against the copies.
Review the draft, its source coverage and the destination before saving it.

Progressive workspace analysis saves each confirmed range. After reopening
RCommander, choose **Agent → Recover workspace analysis** to inspect saved
findings, resume, restart from the beginning, or discard the saved analysis.
Resume checks the workspace manifest and the complete contents of its copies
before it asks a model for more. If a copy changed, restart to analyze the new
version. Discarding the saved analysis keeps the working copies.
If a request was interrupted before its result could be saved, RCommander
shows the affected range. Continuing can resend that range.

Use **Return to chat** to ask follow-up questions about earlier reports in the
same conversation with a verified local model. The history includes the source
path and excerpt spans. Returning closes the continuation for that analysis.
Start a new analysis when you need coverage for a new question or a newer
version of the file.

To make a document from reviewed sources, type the objective and choose
**Create a document**. Check the draft, exact destination and source coverage
before creating it. Continuing the analysis does not change the coverage of
a draft already in review. Use a destination within an authorized write root.
On Linux, the output folder must belong to you and exclude other writes. A
group-writable folder is refused as well, because another member could replace
the file while it is being written. The folder must be a regular local
directory without symbolic links in its path. If a folder is refused,
RCommander names the obstacle and the next step: use a folder you own that
nobody else can write to, or — on Windows — map a network share to a drive
letter instead of choosing a `\\server\share` path directly.

If something is already at the destination, the review offers four answers:
**Overwrite (keeps a backup)**, **Rename automatically**, **Do not overwrite**,
or a name you type in the destination field. Overwriting replaces only the file
the review recorded: RCommander writes a verified copy beside it as
`name.backup` (or `name_1.backup`, and so on, if a backup already exists there),
reads the copy back to prove it, and replaces the file atomically. An existing
backup is never replaced. If the destination changed or disappeared after the
review, nothing is overwritten and the review asks again.

## Chat placement

Use **Open chat in a separate window** to move the conversation from its
panel or workspace window. The separate window supports your desktop's
window controls. Closing it or choosing **Return chat to RCommander**
restores the previous placement. Your draft and active requests stay with
the conversation while you move it.

## Models

Use the model selector under the draft to choose the exact connection and
model for your next question. It lists every known model in four groups, in
this order: on this computer, remote, on this computer but switched off, and
remote but switched off. Each entry names its provider, model and locality, so
two models with the same name on different connections stay distinct. A
switched-off model is subdued but still selectable: one click switches it on
and selects it. A model that is genuinely unavailable — no text capability,
not installed or incompatible — is disabled and explains why; clicking it does
not install, repair or grant anything.

Chat remembers a local choice and a separate remote choice across conversations
and restarts. Check **Use a remote model** to select the remote provider and
model. That choice stays active while the application is open, including
after a Send or a declined disclosure. RCommander starts in local mode when
you relaunch. The chat shows the request's model while it runs, and the
identity supplied by Ollama when it answers. If Ollama supplies no identity,
the answering model is shown as unknown.

**Automatic** follows the configured route within the selected locality.
With a specific local model, **Allow model fallback** lets the application
try another verified local model when the selected one cannot answer. If the
stored selection becomes unavailable, choose a replacement. Changes to
the selection apply to new requests. A pending review or continued analysis
keeps its task's chosen binding.

The remote choice is a preference. A new remote text request sends the typed
question. Prior chat, clipboard imports, local files and derived findings
are withheld. Sharing files requires the separate confirmation listing those
files. An existing setting permitting ordinary remote chat can cover a new
typed question while **Use a remote model** is active. One confirmation
for a file task covers its permitted chunks and synthesis while the grant is
valid. A denied or revoked transfer cannot proceed under that grant.

On a legacy single-provider profile, the **Model** menu can refresh the
provider's model list. **Model settings** is available from the selectors
when you need to configure a connection.

## Optional Strata connection

With a Strata model already loaded, select **Strata** in **Quick AI setup**
and run its bounded local check, or choose **Add Strata connection** on the
**Models** options page. The preset starts at `http://127.0.0.1:8080`. Set the
address and port to match your server, then use **Discover** to list the
loaded model. Discovery leaves new model entries disabled for your review.
For a loopback server protected by a key, enter the key and select **Remember
key** to use the credential wallet for that exact connection.

Strata's loaded model identity comes from its discovery endpoints. A private
conversation also needs local-engine evidence and a loopback address.
Generation settings use the verified model capabilities. When Strata reports
timings, the panel shows prompt processing and generation separately and
includes the reasoning token count when available.

## Generation settings

Open **Generation settings** beside the chat input. Select a model binding and
choose whether the form applies to the next request, to every request for this
model, or to this model's current task (chat or original-file analysis). A
next-request override is tied to its selected binding. If that model cannot
serve the request, review or clear the override before choosing another one.

**Check model capabilities** fetches metadata for the chosen connection without
sending a chat question or file contents. The editor offers the reasoning and
runtime controls the model advertises. **Inherit** uses the next preference
layer, while **Provider default** delegates to the provider. File analysis
prefers a direct or low-effort answer where supported. An ordinary chat with a
local engine that supports a per-request allocation asks for the model's own
architecture ceiling when this machine's memory can serve it, with a 65,536-token
floor (or the model's smaller ceiling). It no longer inherits the engine's 4,096
default; a provider without that control uses its reported or configured
window.

The working context is RCommander's budget for fitting the input and reserving
output. **Use recommended context** clears only the working/runtime context
overrides for the chosen scope, keeping output, reserve and reasoning settings;
the automatic recommendation then applies again. File analysis uses the known working limit or a conservative allowance
when capacity is unknown. A requested runtime context can reload the model and
consume more memory.

When neither the model nor your settings state a window, a document analysis
pauses once and asks you to choose one (32K to 1M, with smaller options only when
the model's own metadata states a lower ceiling). The chosen value is saved for
that exact connection and model as your working assumption, not as a confirmed
provider maximum; the same analysis then continues. **Not now** keeps the task
and runs it in the conservative allowance the panel named, without saving a
setting.

An ordinary chat turn follows the same rule when there is genuinely no window:
the message is not sent, the draft stays in the composer, and you choose a
working window (or **Not now**, which sends nothing and keeps the draft). A
window the model reports, the catalogue records or you configured is used
without asking, even with no generation profile. A fresh report supersedes an
older recorded one. If the provider stops a turn, the note names its own finish
reason as well as RC's category, so a quota, context, transport or reasoning
limit is distinguishable.

Open **Generation settings** after a chat request to inspect its context budget when
RCommander used a known or configured window. The details name the model, the
source of the limit, the estimated tokens for instructions, the current turn,
retained history and tools, the reservations, and the remaining room. If the
request could not fit, the details identify the component that exceeded the
budget. Provider-reported usage and routed quota reservations have their own
figures in the same dialog.

For progressive analysis and reviewed requests from **Propose edits…**, the budget is
available in **Generation settings** and **Analysis details**. It shows the
working window and its source, the analysis output allowances, and the
latest prepared range's input bytes for instructions, source text, overlap,
and continuity. The remaining context estimate uses the analysis reader's
conservative byte accounting. A consolidation request reports the stage it
belongs to, its exact input bytes split between the instructions and objective
framing and the evidence it carries, the output allowance it reserved, and the
room it left. A reviewed send also shows the prompt text
and encoded request limits. If no range could be prepared, the budget and
the typed refusal are still visible, together with what the attempt measured:
the bytes the instructions already take, the bytes the range wanted to carry,
the room that was actually left, the minimum a range needs, and the reviewed
transport room when one applies. A refusal sends nothing.

## Working in a project

To test file creation in an approved folder, ask the assistant to create
`Hello.ps1` containing only `Write-Output 'Hello'` and read it back without
running it. Look for **File created** with the relative path and byte count.
This line comes from the built-in create tool. A code example in chat leaves
the folder unchanged. Check the folder before retrying after an interruption.
A write can succeed even if the model's next reply fails.

Reviewed remote requests have no file tools. The Chat window you configured
for that model can still limit the text RC sends. It does not allocate memory
on the provider. If reasoning consumes the output limit before an answer
arrives, check the generation settings. If a continuation restarts a code
block, RC keeps the accepted prefix and warns you that the answer is incomplete.

**Let the assistant work in this folder** in the file panel's agent menu gives
one folder to the current task. Review the folder, model and provider endpoint,
then grant access once. The approved local provider can read, search and
change files within that folder. Each edit still needs the file's current
revision. The conversation remains private and bound to that provider after
you take the project back. Start a new conversation to use another provider.

Every change is anchored: the assistant names the exact text it replaces, the
text must appear exactly once, and the file must still be the revision it read.
A verified backup is taken before the write, and the answer includes the diff
and the new revision.

Running the project is a **separate** decision. When the project declares a
build or test command in its own manifest (`Cargo.toml`, `Makefile`,
`package.json`, `pyproject.toml`, `go.mod`), the assistant can ask to run
exactly that command — at the project root, without a shell and without extra
arguments — and the ordinary approval dialog names the command line first.
Allowing a folder for reading and editing does not allow execution, the sandbox
profile never offers it, and the output is bounded with a deadline.
**Take the project back** in the same menu revokes the grant. Clearing or
replacing the conversation, revoking agent grants, and rebuilding the security
policy also end the grant.

## MCP tools in chat

**End session** on the MCP settings page, clearing chat, and quitting prompt
when a live session may contain unsaved work. Choose **Keep working** to save
in the application first. Finish or stop an active answer before ending
its session.

When a known Craft app is missing from the gateway, chat offers the official
ArtCraft Launcher and the app's reviewed release information. **Not now**
dismisses that offer for this run. After making the app available in the
Launcher, select **Check app access**. RCommander confirms before reopening a
live gateway and checks that the application actually publishes tools. You
can also use F3 to preview supported files locally.

For PdfCraft commands, the gateway can list a command's parameter schema for
an open document. RCommander checks required parameters, types and bounds
against that schema and rechecks the same catalogue query before dispatch.
GridCraft currently supplies parameter descriptions. RCommander uses that
catalogue to verify command names and availability.

A model that supports tool calling can request tools from the MCP catalogue.
In routed chat, only a model with the ToolCalling capability receives tool
schemas; a text-only model can still answer ordinary questions.
RCommander checks tool trust and policy, asks for approval when needed, and
records the decision. Before sending a tool call, it checks the configured
server, compares the live tool definition with the catalogue, and validates
the arguments. Use **Discover tools** on the **MCP servers** options page to refresh
a changed definition or a catalogue saved by an older version. See *MCP agents*.

When the catalogue holds more tools than fit in the offered list, or a tool
whose exact definition is not available here, the assistant also receives two
small discovery tools: `find_capabilities` searches the catalogue by what a
tool does and returns short candidates, and `describe_capability` returns one
exact definition. Searching runs nothing, reveals no file contents and changes
no answer; a described definition becomes callable in the next round and still
needs the same trust and policy as any other call. A tool the owner denied is
never offered that way, and a definition that changed since it was described is
refused instead of substituted. Searching with no words lists the families the
catalogue actually has, and a search that matches nothing names them, so the
useful vocabulary is never a guess. An installation whose tools all fit pays nothing
for this: the pair is only offered when something is out of reach.

In routed chat, each model round has its own token reservation. The follow-up
round includes the tool result as data and uses the updated conversation to
estimate tokens. Tool decisions and results record the resolved model and its
provider connection in the audit log.

*Stop* keeps the text already received and blocks further tool admission. A
tool call admitted before *Stop* may still complete and produce effects.

## Continuing after an interruption

RCommander keeps one rolling recovery point for the current conversation. It
holds the draft, the accepted transcript, the answering model and the local
evidence marks; it never holds credentials or the provider's private reasoning.

After a restart, unfinished work is put back for review: a draft, or a question
that was still being answered. The transcript and the composer come back with a
short note saying they were restored, and nothing is sent automatically. A
question that was going to a remote provider goes through its usual review
again, because the earlier approval is not reused. A conversation that finished
cleanly with an empty composer is not reopened on every start. A restored
conversation that contains local evidence stays private. If a saved record cannot
be read, the application says so, leaves the file in place for inspection and
starts a fresh record instead of blocking every send. Finished automatic records
are kept for 90 days (the newest 20 are always kept); drafts, unfinished turns,
unreadable records and named snapshots are never removed by that clean-up.

The **Snapshots…** button keeps a named copy of the current transcript and draft
in the same profile. The window lists named copies from every conversation, so a
snapshot stays reachable after a clean restart starts a new conversation. Names
may use your own language. Restoring a snapshot asks once, replaces the current
transcript and draft (and makes that saved conversation current), and never sends
anything or reuses an earlier approval; deleting one asks once as well. A running
answer must be stopped before a snapshot can be restored. Snapshots are ordinary
local files, like the rolling record, and are not encrypted by the application.
If a tool step was interrupted, the restored transcript names the tool and says
that it was not retried; its arguments and result are never part of the record.
If the conversation used a file workspace, the record keeps a reference with a
revision; a restore says whether that workspace is still open and unchanged,
differs, or is missing, and never reopens it by itself.

## Known limits

- Answers are rendered as Markdown — headings, lists, tables, quotes, inline code
  and fenced code blocks, with **syntax highlighting** in the blocks for Rust,
  C#, C/C++, Go, JavaScript/TypeScript, Python, SQL, TOML, JSON, Markdown,
  HTML/XML, CSS, PowerShell and Windows batch as well as the POSIX shells. Links
  in an answer are drawn as text rather than opened.
- The transcript is kept in memory only. Closing RCommander ends the
  conversation; a local store is planned.
- A half-received answer is rendered as it arrives, so a Markdown table or fence
  can look odd for a moment and settles when the rest of the line arrives.

## Rooms

**Agent → Room** (or `--room`) opens a group chat. The roster holds the owner and
agents with their own role, model and provider. The composer can address one
agent publicly, ask everyone in roster order, send a private message, or choose
**Discuss together**. Mute and pause remove an agent from the next eligible
roster without deleting its history.

**Discuss together** is a readiness gate: every eligible agent must explicitly
agree before shared work starts. A pass, a timeout or silence is not assent, and
a new question starts a fresh gate. Agent answers are generated for **one named
agent** from the configured catalogue: the question is sent as one plain
provider turn with the part of the transcript that agent may read. There are no
tools and no workspace in that turn, and a remote destination still requires the
remote-models setting. Manual agents and an agent without a configured binding
remain pass-based; **Everyone** asks each configured agent in roster order, one
plain turn at a time.

The room is saved locally and restored after a restart: roster, transcript and
rounds, but never provider bindings or credentials. A restored running round
sends nothing until **Continue** is pressed; provider authority is rebuilt only
when the current catalogue has exactly one matching provider and model.

Only the current speaker streams: its answer appears in the transcript while it
arrives and is committed once when the turn finishes. **Interrupt now** cancels
that stream and keeps the text received so far, marked *interrupted*; the round
stops and no later agent is asked. A late completion from the stopped stream is
refused. The interrupted turn is saved with the room.

While a round is running, a public message you send is recorded at once and
queued for the next turn boundary, where the current round closes and your
question opens a fresh round ahead of the remaining agents; the window shows how
many are waiting. A private message is not queued into a running round — finish
or interrupt it first — so a private aside never silently changes the public
goal.

Each agent builds its own working view from the messages it may read: the shared
rules plus that agent's own instructions, its prior replies as assistant turns
and other participants labelled as user turns. Before a turn the room measures
that binding's context window, keeps the current question and reserves room for
the answer; older visible history is shortened or omitted for that agent only
when it does not fit, never removed from the shared transcript or another
agent's view. The roster shows the last request's token use against that model's
window and marks shortened history. If the window is unknown, or the question
and instructions cannot fit, nothing is sent and the room says why so the slot
can be passed or the model configured.

When older visible history still does not fit, the room builds that
participant's own versioned digest: a deterministic extract of the oldest
visible spans, one entry per source message, citing its message number and
author and keeping names, numbers, questions, constraints and decisions while
dropping filler. The most recent exchanges stay verbatim and newer messages are
replayed once, never re-digested. The digest is saved with the room, rebuilt
from the original messages rather than from an earlier digest, and bound to the
provider binding it was built for; a changed binding or a source that is no
longer readable discards it. No other participant receives that digest as room
history. The roster shows the digest version and the last message it covers.
