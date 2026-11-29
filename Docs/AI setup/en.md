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
