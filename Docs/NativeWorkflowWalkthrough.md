# Finding, reading, editing, copying and verifying one file

This is the ordinary two-pane workflow RCommander is for, written the way a person uses it. Everything below
works with no AI provider configured, no network access and no plugins, and it is verified by the
`native_workflow` fixture in `crates/rcommander/tests/native_workflow.rs`.

## 1. Find a file

Press **Ctrl+F** (or use the menu) to search from the panel you are standing in. Type part of the name — a mask
like `report.md` or `*report*` — and press **Start**.

Results arrive while you keep working. Leave the mode on **Intelligent** and they come back in ranked order:
an exact name first, then a name that starts with what you typed, then names that contain it elsewhere.

## 2. Show the result in a panel

Click a result. RCommander shows the *file itself* — not merely its folder — and it does so in the panel you
are **not** working in, so your own panel keeps its place. If one of the panels is already in that folder, that
panel is used instead: moving a panel that is already there would be work for no reason.

Saving a result for later is not a thing you have to do: the search dialog closes and the file is in front of
you, under the cursor, selected.

## 3. Preview it (F3)

Press **F3**. The viewer opens on the file under the cursor and closes with **Esc**. When it closes, the same
panel is active and the same file is under the cursor — a preview is a look, not a visit.

## 4. Edit it (F4)

Press **F4** to open the same file in the editor. Edit, then **Ctrl+S** to save. The next **F3** shows what you
saved, because the viewer reads the file when it opens rather than remembering an older copy.

## 5. Copy it (F5)

Mark the file, press **F5**, and check the destination: it is the other panel's folder. **Enter** starts the
copy.

If a file of that name is already there, RCommander asks rather than replacing it. Choosing **Rename** keeps
both, which is what this walkthrough does. A copy leaves the original exactly as it was — copying is not
moving.

## 6. Verify what arrived

Two ways, both using the application's own machinery rather than a visual guess:

- **Checksums** (*Files → Checksums*): create a `.sha256` file beside the original, then verify it against the
  copy's folder. The verification reports every file it compared and every mismatch it found.
- **Compare directories** (*Commands → Compare directories*): marks the differences between the two panels'
  folders, so a copy that is complete shows none.

## 7. What that proves

The fixture behind this walkthrough drives the same entry points these keys drive, over a temporary tree with
nested folders, similar names, a Unicode name and an occupied destination — and it runs with
`model.settings.agent.model_catalog.connections.is_empty()` asserted, so a provider cannot be involved.

What the fixture asserts about the preview is the model's half of it: that **F3 hands the file that was found
to the view layer**, and that the panel and the row under the cursor are unchanged afterwards. Opening a
viewer window and restoring keyboard focus is the desktop's half, and it is what the manual checklist is for.

It does **not** prove the desktop. Focus, key handling and window behaviour on a real Linux or Windows
session are separate acceptance, and the checklist for it is in
[ManualAcceptance-NativeWorkflow.md](ManualAcceptance-NativeWorkflow.md).
