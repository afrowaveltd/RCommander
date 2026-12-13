# AI setup

Open **Agent → Quick AI Setup** or **Configuration → Quick AI Setup**.
The wizard looks for Ollama on this computer. If Ollama is unavailable, start
the Ollama app or run `ollama serve`, then select **Next** to try again.
Download a local chat model in Ollama if the list is empty.

Choose an installed model and select **Next** to send a short test message.
The wizard checks for local model weights and displays the provider's advertised
features in the review. It tests with a fixed message and uses the same model
limits and quota ledger as Chat. The review shows the address, tested model and
Chat model order. Select **Apply** to make the tested model the first Chat
choice, then select **Open Chat** to start a conversation.

Use **Back** to change the selection or **Cancel** to close the wizard and
keep your settings. A completed test may count towards the selected model's
quota. Existing permissions, limits and disabled entries are respected.
Use **Configuration → Options → Models and routing** for advanced settings.

The model picker can test the highlighted model before saving it. Finding a
model in Ollama establishes that the provider lists it. The test checks model
details, reports whether the model is already loaded when Ollama can say, and
waits for an actual text reply. Quick Setup and the picker use the configured
response wait interval for generation. Provider activity can extend the
wait up to twice the interval. Use **Stop test** in the picker or **Cancel**
in Quick Setup to stop. Testing a saved catalogue binding counts towards
its configured quota. Testing an unregistered model uses the legacy probe.

## AI Environment Diagnostics

Open **Agent → AI Environment Diagnostics** or **Configuration → AI Environment
Diagnostics**. The wizard can inspect settings, limits and the quota ledger
with no model available. Provider checks request installed model lists.
Enable MCP checks to verify each eligible server's handshake and advertised
tools. This can start configured MCP programs. Enable remote checks to include
permitted endpoints. These checks use the configured transports and do not
send a chat message or call an MCP tool.

Each finding shows its status, evidence and a repair or manual next step.
Select individual repairs or **Select safe repairs**, then select **Next**.
After reviewing the changes, select **Apply** to save them and run
verification again. **Verify again** also runs the checks without making
changes. Unchecked endpoints are reported as unknown when evidence is missing.

Use **Copy sanitized report** to share the findings. The copied report contains
status labels and counts. Provider addresses, model and server names, commands,
credentials and server error messages are omitted.

### Recovering an existing configuration

If a selected local model or its connection is disabled, Quick AI Setup offers an explicit enable-and-test action and a shortcut to Models and routing. Returning from settings preserves the model selection. The test verifies downloaded local weights; review and Apply are required to save changes. Enabling a shared connection can make other previously enabled models available, as shown in the review. Other model settings and remote permissions are unchanged. Ambiguous connections require manual review.

## Starting a local inference service

A local engine — Strata or Ollama — is not always running, and a request to it
then fails at the connection. **Show → Providers** now reports what the last
check found for each local connection and offers **Check service** and
**Start service**.

**Check service** sends one short read-only request to the configured address
and reports one of: not running, starting up, running, another service answers
on this port, not on this machine, or could not be checked. Opening the view
sends nothing; only this action does.

**Start service** prepares the exact command and shows it before anything runs:
the program, its arguments and the run configuration it will use. Only **Yes**
starts it. The program is found on your search path and the run configuration
comes from the engine's own listing, so a missing program or a configuration
that matches no installed model is refused with the reason instead of started
with guessed arguments. Nothing is downloaded, installed, loaded or unloaded.

RCommander supervises a service it started: it waits, bounded and cancellable,
until the address answers as that engine, and it stops the service when it
exits or when you select **Stop the started service**. A service you started
yourself is never adopted, stopped or restarted — this view simply reports that
it is running and lets you use it.

### Automatic locality and automatic startup

RCommander works out where inference runs instead of asking. The status line under a
conversation names the answering model's location — **Local computer**, **Local
network**, **Remote or cloud**, or **Not yet verified** — and the same answer appears
in the Providers view and beside each model in Options.

There is no local/remote checkbox. The answer comes from evidence, strongest first: a
hosted provider is remote whatever address reaches it; a model the provider marks as
cloud stays remote even through a local server; what the provider says about its own
weights outranks the address; a loopback address means this computer; a private address
means your network, which is not the same thing; and a plain host name is not resolved,
so it stays unverified. Hover a status to see the reason.

"Remote model permission" in Agent settings stays a separate switch: it says what is
allowed in general, never what a particular request did. Private files and clipboard
content are handled separately and still require a model whose local weights were
verified for that exact request.

**Check model capabilities** in the generation settings asks the provider one read-only
question and reports what it can measure. The result is kept beside the model in
**Models and Routing**, with the date of the check: the model's architecture maximum, the
effective window the runtime reported, and the provider's output ceiling where it states
one. A check that reports nothing still records that it ran. The record is evidence, not a
setting: it never raises a limit, and a changed artifact or a rebound connection clears it.

When you approve starting a local engine you can also allow it to start automatically
when a request needs it. RCommander then starts exactly the command you reviewed,
without asking again, and asks again if the program, run configuration, arguments or
endpoint change. Your question is kept while the engine starts and is sent once it is
ready, so you do not have to type it twice. The reviewed command is shown on the
provider it belongs to, and stopping an engine RCommander started is always available
without closing the application.

An engine you started yourself is never started, stopped or restarted by RCommander. A
provider registered as an operating-system service is recognised as running and used;
RCommander does not install, enable or reconfigure services.

### The window keeps working while a model does

A model can take seconds, minutes or hours to answer, including a long progressive
analysis of one large file. The window stays usable throughout: you can browse either
panel, scroll the transcript, cancel the request, open **Configuration** and switch
between its tabs, and read the routing previews, while the model is still working.

The accounting that pays for a request is taken in two short steps rather than held for
the whole answer: the allowance is checked and reserved before anything is sent, the
request then runs without holding it, and the result is booked when it comes back. That
is why **Models and Routing** does not have to wait for a running request.

One consequence is visible rather than hidden: while a request is between those two
steps, the routing previews say they are paused while a model is answering. They appear
again as soon as it settles. No number is guessed in the meantime — an allowance that
cannot be read is not shown as if it were full.

Saving configuration re-reads the allowances **in place**, so a request that is already
running still settles against the reservation it took. A change of model, generation
settings or destination never applies to a request that has already been sent; it
applies to the next one.
