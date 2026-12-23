# Trying the live agent workflow in desktop RCommander

1. **Configure a model** in Settings → AI model catalogue (for example a local Ollama
   model). The scheduler uses the selected model catalogue binding and the same quota
   ledger/transport as chat.
2. Open the workload status view (`Tools/Show → Workload` or the workload panel/window).
3. At the top **Agent tasks** form enter:
   - Project: `demo`
   - Agent: `marvin`
   - Binding: the model profile id from the catalogue (e.g. `tiny`)
   - Conversation: `demo-chat` (optional; defaults to `conversation:demo`)
   - Prompt (test assignment):
     > Ask me which branch or option to use before writing the result, then finish with a short summary.
4. Press **Start task**. The agent starts one scheduler step. If the model returns the
   `ask` action (the scheduler protocol prompt teaches it to answer with JSON), the task
   shows **Waiting** and **Waiting for: user: …**; the top bar shows the localized
   **Inbox (N)** button. No further model requests are made while waiting.
5. Click **Inbox (N)** or the task's **Answer question** button. Type a natural reply,
   for example:
   > Use branch `feature/demo` and keep the summary to three bullets.
   Press **Send reply**. The reply is saved, connected to that task's context, the
   scheduler rechecks revision/scope/authorization/binding and runs the next step; the
   task moves to **Completed** and the **Result** appears in the task detail.
6. Try the task detail actions: **Pause**, **Resume**, **Cancel**, priority −/+, and
   **Update assignment** (e.g. change the task to “Draft release notes only”). Updating
   the assignment invalidates the old pending question; answering a stale question is
   refused.
7. Conditional replies such as “Ano, můžeš pokračovat, ale zatím nic nepublikuj.” are
   intentionally not treated as approval: the dialog stays open and asks for a clear
   yes/no or option choice.

Notes: speed/runtime/waiting time show `—` when no real value is recorded; the task list
is virtualized and cached, so rendering does not rescan the journal.
