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
