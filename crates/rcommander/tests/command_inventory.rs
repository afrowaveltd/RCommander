//! The command inventory, derived from the source rather than maintained by hand (Phase 42.1).
//!
//! Two questions decide whether the toolbox is real, and neither can be answered by reading a list someone
//! typed: **can a person reach this command**, and **does the thing it names actually exist**. This test
//! reads the real sources — the same technique the translation guard uses — and holds two invariants:
//!
//! 1. **No illusion.** Every command a curated surface offers (a menu entry, a default key binding, a
//!    toolbar or context-menu item) is handled by the dispatcher. A menu item or a key that names a command
//!    nothing handles is worse than an absent one: it looks like a feature and does nothing.
//! 2. **No orphans.** Every handled command is reachable from somewhere a person can get to, *or* is named
//!    in the explicit [`INTERNAL`] list with the reason it has no entry point. A command nobody can reach
//!    is dead weight; a new one that arrives unreachable fails this test rather than accumulating quietly.
//!
//! What this deliberately does **not** claim: that a handled command works. Registration is not behaviour —
//! the assignment says so, and the inventory of *verified* operations is in `Docs/CommandInventory.md`,
//! where each entry names the evidence that the operation was exercised.

use std::collections::BTreeSet;

/// The dispatcher: every `cm_…` it knows how to perform.
const DISPATCHER: &str = include_str!("../src/model/commands.rs");
/// The application shell, which handles a few commands before the model sees them.
const SHELL: &str = include_str!("../src/ui/app.rs");
/// The menu bar and its groups.
const MENUS: &str = include_str!("../src/model/actions.rs");
/// The default key bindings.
const KEYMAP: &str = include_str!("../../rc-core/src/keymap.rs");
/// The panel: toolbar, drive buttons, row menus and the function-key row.
const PANEL: &str = include_str!("../src/ui/panel_view.rs");
/// The command → label vocabulary the palette and the help window read.
const SURFACES: &str = include_str!("../src/model/surfaces.rs");
/// The dialogs, which dispatch from their own buttons.
const DIALOGS: &str = include_str!("../src/ui/dialogs.rs");
/// The viewer and editor windows, which own their own keys.
const VIEWER: &str = include_str!("../src/ui/viewer_window.rs");
const EDITOR: &str = include_str!("../src/ui/editor_window.rs");

/// Commands the dispatcher handles but that no surface names directly, each with its reason.
///
/// Two kinds belong here. A **numbered family** (`cm_ActivateTab3`, `cm_SortByCol2`) is dispatched by pattern
/// and offered by the interface as a computed name; a **panel-prefixed family** (`cm_LeftCopy`) is the same.
/// A **compatibility command** is a name the dispatcher accepts from older profiles. Anything else
/// that lands here is a command with no way in, which is worth noticing rather than accumulating.
const INTERNAL: &[(&str, &str)] = &[
    // Numbered and prefixed families, dispatched by pattern rather than by exact literal.
    (
        "cm_activatetab",
        "numbered family: the tab bar asks for cm_ActivateTab<N>",
    ),
    (
        "cm_srcactivatetab",
        "numbered family used by the source panel's tab row",
    ),
    (
        "cm_trgactivatetab",
        "numbered family used by the target panel's tab row",
    ),
    (
        "cm_sortbycol",
        "numbered family: the column header asks for cm_SortByCol<N>",
    ),
    ("cm_srcsortbycol", "numbered family for the source panel"),
    ("cm_trgsortbycol", "numbered family for the target panel"),
    (
        "cm_srcviewmode",
        "numbered family: the view-mode menu asks for cm_SrcViewMode<N>",
    ),
    ("cm_trgviewmode", "numbered family for the target panel"),
    ("cm_viewmode", "numbered family, panel-agnostic spelling"),
    // States the interface shows but nobody types: these are reached through another command's flow.
    (
        "cm_enter",
        "alias of cm_Enter used by the keyboard and by activation",
    ),
    ("cm_chat", "alias of the chat entry point"),
    (
        "cm_model",
        "internal: the chat window asks for the model picker",
    ),
    ("cm_agentchat", "alias of cm_AiChat"),
    (
        "cm_parentrow",
        "compatibility: explains the permanent parent row when an older shortcut is used",
    ),
    // Commands that exist for the surface machinery and are emitted by the shell itself.
    ("cm_resets", "emitted by the reset button, not typed"),
    (
        "cm_themeprevious",
        "emitted by the theme cycler in the other direction",
    ),
    // A dialog answer, not a command a person types: the confirmation dialog dispatches these.
    (
        "cm_startlocalservice",
        "dispatched by the reviewed start dialog's answer",
    ),
    (
        "cm_chatpubliccontext",
        "dispatched by the reviewed public-conversation dialog's answer",
    ),
    // Implemented, reachable through another flow, and recorded as gaps in Docs/CommandInventory.md
    // rather than given a half-considered entry point.
    (
        "cm_srcnegorder",
        "gap: the reverse-order toggle has no entry point yet",
    ),
    (
        "cm_saveselection",
        "gap: saving a selection to a file has no entry point yet",
    ),
    (
        "cm_buttonadd",
        "gap: adding a button-bar button has no entry point yet",
    ),
    (
        "cm_buttonadddirectory",
        "gap: adding a directory to the button bar has no entry point yet",
    ),
    ("cm_srcchat", "alias of the chat pane for the source panel"),
    ("cm_trgchat", "alias of the chat pane for the target panel"),
];

/// One source with its test modules cut off.
///
/// A command named inside `#[cfg(test)]` is a fixture, not an entry point: counting it would let a test's
/// made-up command satisfy an invariant, or let a test fixture look like an offered feature.
fn production(source: &str) -> &str {
    match source.find("#[cfg(test)]") {
        Some(at) => &source[..at],
        None => source,
    }
}

/// Every `cm_…` literal in one source, lowercased.
///
/// The dispatcher compares case-insensitively, so the inventory does too: `cm_Copy` in a menu and `cm_copy`
/// in a match arm are the same command.
fn commands_in(source: &str) -> BTreeSet<String> {
    let bytes = source.as_bytes();
    let mut found = BTreeSet::new();
    let mut index = 0;
    while index + 3 < bytes.len() {
        if &bytes[index..index + 3] == b"cm_" {
            // A command starts after a quote and ends at the next quote.
            let starts_after_quote = index > 0 && bytes[index - 1] == b'"';
            if starts_after_quote {
                let mut end = index;
                while end < bytes.len() && bytes[end] != b'"' {
                    end += 1;
                }
                let candidate = &source[index..end];
                // A bare prefix (`cm_`, `cm_left`, `cm_right`) is a fragment of the dispatcher's own
                // prefix handling, not a command anybody can name: a real one has a body after `cm_`.
                let body = &candidate["cm_".len()..];
                if !body.is_empty()
                    && candidate
                        .chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
                    && body != "left"
                    && body != "right"
                {
                    found.insert(candidate.to_ascii_lowercase());
                }
                index = end;
                continue;
            }
        }
        index += 1;
    }
    found
}

/// The default bindings, as `("f5", "cm_copy")` pairs.
fn default_bindings() -> Vec<(String, String)> {
    let mut bindings = Vec::new();
    for line in production(KEYMAP).lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed.strip_prefix("bind(\"") else {
            continue;
        };
        let Some((shortcut, tail)) = rest.split_once("\", \"") else {
            continue;
        };
        let Some((command, _)) = tail.split_once('"') else {
            continue;
        };
        bindings.push((shortcut.to_string(), command.to_ascii_lowercase()));
    }
    bindings
}

/// Every command the application can actually perform.
fn handled() -> BTreeSet<String> {
    let mut handled = commands_in(production(DISPATCHER));
    handled.extend(commands_in(production(SHELL)));
    // The dispatcher also answers numbered and panel-prefixed families by pattern.
    handled
}

/// Every command a person can reach from the interface.
fn reachable() -> BTreeSet<String> {
    let mut reachable = BTreeSet::new();
    for source in [MENUS, PANEL, SURFACES, DIALOGS, VIEWER, EDITOR] {
        reachable.extend(commands_in(production(source)));
    }
    reachable.extend(default_bindings().into_iter().map(|(_, command)| command));
    reachable
}

#[test]
fn no_surface_offers_a_command_the_dispatcher_does_not_handle() {
    // The illusion check, per curated surface: a menu item or a key that names nothing is a defect that
    // looks like a feature.
    let handled = handled();
    let mut missing: Vec<String> = Vec::new();
    for (source, name) in [
        (MENUS, "the menu bar"),
        (KEYMAP, "the default key bindings"),
        (PANEL, "the panel's toolbar and menus"),
        (DIALOGS, "the dialogs"),
        (VIEWER, "the viewer window"),
        (EDITOR, "the editor window"),
    ] {
        for command in commands_in(production(source)) {
            if !handled.contains(&command) && !is_family(&command) {
                missing.push(format!("{name}: {command}"));
            }
        }
    }
    // The command *palette* vocabulary may name a command the model handles in a family form.
    assert!(
        missing.is_empty(),
        "these surfaces offer commands nothing handles:\n  {}",
        missing.join("\n  ")
    );
}

#[test]
fn every_default_binding_names_a_command_that_exists() {
    // Tighter than the surface check: a key is the one entry point a person presses without reading
    // anything, so a dead binding is the least discoverable defect of all.
    let handled = handled();
    let dead: Vec<String> = default_bindings()
        .into_iter()
        .filter(|(_, command)| !handled.contains(command) && !is_family(command))
        .map(|(shortcut, command)| format!("{shortcut} → {command}"))
        .collect();
    assert!(
        dead.is_empty(),
        "these keys are bound to commands nothing handles:\n  {}",
        dead.join("\n  ")
    );
}

/// The command spellings that share one dispatcher arm.
///
/// An alias shares its arm with the command it duplicates (`cm_BillingFiles | cm_CloseBillingPane => …`), so
/// a person who can reach either one can reach the operation. That is what makes an alias legitimate rather
/// than an orphan, and it is derived from the source rather than claimed here.
fn arm_groups() -> Vec<BTreeSet<String>> {
    let text = production(DISPATCHER);
    let mut groups = Vec::new();
    for arm in text.split("=>") {
        let commands = commands_in(arm);
        if !commands.is_empty() {
            groups.push(commands);
        }
    }
    groups
}

/// True when this command shares a dispatcher arm with one a person can reach.
fn shares_an_arm_with_a_reachable(command: &str, reachable: &BTreeSet<String>) -> bool {
    arm_groups()
        .into_iter()
        .any(|group| group.contains(command) && group.iter().any(|name| reachable.contains(name)))
}

#[test]
fn every_handled_command_is_reachable_or_declared_internal() {
    let reachable = reachable();
    let internal: BTreeSet<&str> = INTERNAL.iter().map(|(command, _)| *command).collect();
    let mut orphans: Vec<String> = handled()
        .into_iter()
        .filter(|command| !reachable.contains(command))
        .filter(|command| !internal.contains(command.as_str()))
        .filter(|command| !is_family(command))
        .filter(|command| !shares_an_arm_with_a_reachable(command, &reachable))
        .collect();
    orphans.sort();
    assert!(
        orphans.is_empty(),
        "these commands are handled but nothing can reach them; give one an entry point or declare it in \
         INTERNAL with the reason:\n  {}",
        orphans.join("\n  ")
    );
    // An allow-list entry that has become reachable is stale bookkeeping, and a stale allow-list is how a
    // real orphan hides. It is reported rather than tolerated.
    let stale: Vec<&str> = INTERNAL
        .iter()
        .map(|(command, _)| *command)
        .filter(|command| reachable.contains(*command))
        .collect();
    assert!(
        stale.is_empty(),
        "these INTERNAL entries are now reachable and should be removed from the list: {stale:?}"
    );
}

#[test]
fn every_internal_entry_states_a_reason() {
    for (command, reason) in INTERNAL {
        assert!(
            command.starts_with("cm_"),
            "{command} is not a command identifier"
        );
        assert!(
            reason.chars().count() > 10,
            "{command} needs a real reason, not a placeholder"
        );
    }
}

#[test]
fn the_inventory_is_a_meaningful_size() {
    // A guard against the extraction silently breaking: if the scanner stops finding commands, the
    // invariants above would all pass vacuously.
    let handled = handled();
    let reachable = reachable();
    let bindings = default_bindings();
    assert!(
        handled.len() > 200,
        "the dispatcher should offer hundreds of commands, found {}",
        handled.len()
    );
    assert!(
        reachable.len() > 150,
        "the interface should offer well over a hundred commands, found {}",
        reachable.len()
    );
    assert!(
        bindings.len() > 60,
        "the default keymap should bind more than sixty shortcuts, found {}",
        bindings.len()
    );
    // The Commander conventions a keyboard user relies on.
    for (shortcut, command) in &bindings {
        let expected = match shortcut.as_str() {
            "f3" => Some("cm_list"),
            "f4" => Some("cm_edit"),
            "f5" => Some("cm_copy"),
            "f6" => Some("cm_renmov"),
            "f7" => Some("cm_mkdir"),
            "f8" => Some("cm_delete"),
            "tab" => Some("cm_switchpanel"),
            _ => None,
        };
        if let Some(expected) = expected {
            assert_eq!(
                command, expected,
                "{shortcut} must keep the Commander meaning it has always had"
            );
        }
    }
}

/// True for the command families the dispatcher answers by pattern rather than by exact name.
fn is_family(command: &str) -> bool {
    const PREFIXES: [&str; 5] = [
        "cm_activatetab",
        "cm_sortbycol",
        "cm_viewmode",
        "cm_srcviewmode",
        "cm_srcby",
    ];
    // A trailing number on a family prefix, or a `cm_left…`/`cm_right…` spelling of another command.
    if let Some(rest) = command
        .strip_prefix("cm_left")
        .or_else(|| command.strip_prefix("cm_right"))
    {
        return !rest.is_empty();
    }
    PREFIXES.iter().any(|prefix| {
        command
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()))
    })
}
