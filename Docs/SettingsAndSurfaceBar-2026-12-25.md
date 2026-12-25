# Settings grouping, menu doors and the shared surface bar (2026-12-25)

User-experience pass after the native Windows launch: group the Configuration
settings by task, give every settings page and full-panel view a clear way in and
out, and make sure a person can always return to the two file panels.

## 1. Settings dialog: a grouped sidebar instead of 18 flat tabs

*Options* (Configuration → Options / `cm_Config`) now has a left sidebar split into
six task groups, in both the interface and the model:

- **Appearance** — Display, Language, Colors, Fonts
- **Files and tools** — Editor, Packer
- **Network and accounts** — Proxy, FTP, GitHub, Models and routing
- **Wallet and security** — Credential wallet, Security
- **Agent and extensions** — Agent, Prompts, Plugins, MCP servers
- **System** — Keyboard shortcuts, Dangerous

The model owns the grouping (`OptionsTab::GROUPS`, checked against `OptionsTab::all()`
so a new page has to be placed in exactly one group, with Dangerous last).

The wallet state is shown in the sidebar on every page (unlocked with count /
locked / not created); clicking it opens the **Credential wallet** page. That new
page (previously a section at the top of Security) holds the create/unlock/lock
controls and direct buttons to the pages whose secrets it protects: API keys
(Models and routing), GitHub connection, FTP/SFTP settings and the Hugging Face
browser. The Security page keeps the agent policy and links to the wallet page.
The FTP settings page adds a button that opens the saved-connection dialog
stacked above Options (cancel returns to the same page) and a wallet link.

The Options window minimum width is raised to 600 px so the sidebar always has a
readable column next to the page; the sidebar scrolls when the window is short.

## 2. Menus: every settings page has a named door, files entries only when useful

- **Configuration** now lists *Network proxy…*, *GitHub connection…*, *Models and
  routing…*, *MCP servers…*, *Credential wallet…*, *Keyboard shortcuts…*, *Agent
  settings…*, *Editor settings…*, *Archive settings…* next to the existing
  entries. Each menu command is mapped to the exact page (`cm_ProxySettings`,
  `cm_GitHubSettings`, `cm_RoutingSettings`, `cm_McpSettings`, `cm_WalletPage`,
  `cm_Shortcuts`, `cm_AgentSettings`, `cm_EditorSettings`, `cm_PackerSettings`).
- **Net** adds *Network proxy…* beside FTP connect/disconnect.
- **Git** adds *Git settings…* (`cm_GitConfig`) beside the Git panel commands.
- **Agent** adds *Models and routing…* and *MCP servers…* beside the model picker
  and quick setup.
- **Show** and **Agent** add back-to-files entries for the Model Library,
  Providers and Billing panes with distinct labels (*Hide Model Library*, *Hide
  providers*, *Hide billing*), and every files entry is hidden from the menu while
  its view is not open (the chat entry already worked this way; workload,
  library, providers and billing now match).

## 3. The shared surface bar for full-panel views

Chat, workload status, providers, billing and the Model Library replace a panel's
file list. Each now draws the same header through `ui/panel_bar.rs`:

| Control | In a panel | Effect |
| --- | --- | --- |
| Title + subtitle | focused panel title in accent colour | `PanelSurface::title_key` / `subtitle_key` |
| **Files** | yes | hides the view; the panel's listing, cursor, selection and history were never touched |
| **Move** | yes | swaps the view with the other panel (if that panel showed another surface the two swap, so nothing silently disappears) and follows it with focus |
| **Detach** | yes | chat opens its native detachable viewport; the other four set their existing window flags and leave the panel on files |
| **Restore** | in a window | docks the view into the focused panel if free, else the other panel if free, else the focused panel; chat returns from its detached viewport to its origin panel (or from the floating chat window into a free panel) |

Chat's composer no longer carries its own small Detach button and its old header
row is replaced by the shared bar; the floating chat window's own chrome title is
kept and only gains the Restore button. Editor and viewer already had their
document placement controls (workspace / left / right / floating + close) and are
left as they are.

All actions are applied in `model/panel_surfaces.rs` (`panel_surface`,
`set_panel_surface`, `move_panel_surface`, `detach_panel_surface`,
`restore_panel_surface`), so panel and window hosts cannot drift apart and the
behaviour is testable without a display.

## 4. Evidence

Model tests in `crates/rcommander/src/model/panel_surfaces.rs` (5): swap and focus
following, listing preserved behind every surface, detach/restore for the four
window surfaces, chat detach returns to its origin panel, floating chat docks
into a free panel. `OptionsTab` group coverage is asserted in
`model::dialogs::tests::options_state_starts_from_settings_and_commits_shortcuts`,
and `model::actions::tests::settings_menu_commands_open_the_page_they_name` checks
all nine new commands open the exact Options page.

UI tests in `tests/ui_smoke.rs`:

- `settings_are_grouped_and_the_wallet_page_links_to_its_consumers` — group
  headings, wallet state in the sidebar on every page, sidebar navigation, wallet
  page links to Models/GitHub, Security link to the wallet, FTP page opens the
  saved-connection dialog above Options and cancel returns to the FTP page.
- `every_full_panel_view_offers_the_same_surface_bar` — all five surfaces expose
  Files / Move / Detach.
- `the_surface_bar_hides_moves_detaches_and_restores_a_full_panel_view` — full
  workload flow: move swaps panels, detach opens the window and returns files,
  restore docks it and closes the window, Files restores the listing.
- Existing chat pane test now clicks the shared Files button; the chat detach
  test in `ui/chat_window/model_tests.rs` clicks Detach in the bar.

`i18n_keys` passes for both locale trees (new keys added to EN/CS/AR in
`locales/` and `crates/rc-i18n/locales/`); `cargo clippy --locked -p rcommander
--all-targets -- -D warnings` and `cargo fmt --all --check` pass.

## Boundaries

- The sidebar is a navigation change, not a redesign of any page's fields.
- The move/restore model swaps surfaces; it does not persist panel arrangements
  beyond the existing session state.
- Detached windows for providers/billing/library/workload remain the existing
  egui windows; their Restore control is the new addition.
- No real-service network test was needed for this slice.
