//! Implemented actions shared by the menu, toolbar and future frontends.
use super::Model;
use rc_core::config::BarButton;

/// Localized menu groups and implemented command/label pairs.
/// A command may occur in several groups for discoverability; each group is unique.
pub const ACTION_GROUPS: &[(&str, &[(&str, &str)])] = &[
    (
        "menu.file",
        &[
            ("cm_Return", "cmd.open"),
            ("cm_List", "cmd.view"),
            ("cm_Edit", "cmd.edit"),
            ("cm_EditNewFile", "cmd.new_file"),
            ("cm_Copy", "cmd.copy"),
            ("cm_RenMov", "cmd.move"),
            ("cm_MkDir", "cmd.mkdir"),
            ("cm_Delete", "cmd.delete"),
            ("cm_RenameOnly", "cmd.rename"),
            ("cm_CopyNamesToClip", "cmd.copy_name"),
            ("cm_CopyFullNamesToClip", "cmd.copy_path"),
            ("cm_PackFiles", "cmd.pack"),
            ("cm_UnpackFiles", "cmd.unpack"),
            ("cm_TestArchive", "cmd.test_archive"),
            ("cm_Split", "cmd.split_file"),
            ("cm_Combine", "cmd.combine_files"),
            ("cm_Encode", "cmd.encode"),
            ("cm_Decode", "cmd.decode"),
            ("cm_SetAttrib", "cmd.attributes"),
            ("cm_VersionInfo", "cmd.properties"),
            ("cm_Exit", "cmd.quit"),
        ],
    ),
    (
        "menu.mark",
        &[
            ("cm_SelectAll", "cmd.select_all"),
            ("cm_Clearall", "cmd.deselect_all"),
            ("cm_ExchangeSelection", "cmd.invert_selection"),
            ("cm_SaveSelectionToFile", "cmd.save_selection"),
            ("cm_LoadSelectionFromFile", "cmd.restore_selection"),
        ],
    ),
    (
        "menu.commands",
        &[
            ("cm_SearchFor", "cmd.search"),
            ("cm_FindDuplicates", "cmd.duplicates"),
            ("cm_CompareDirs", "cmd.compare_dirs"),
            ("cm_CompareFilesByContent", "cmd.compare_by_content"),
            ("cm_SynchronizeDirs", "cmd.sync_dirs"),
            ("cm_MultiRename", "cmd.multi_rename"),
            ("cm_CRCcreate", "cmd.checksums"),
            ("cm_CRCcheck", "cmd.verify_checksums"),
            ("cm_GoBack", "cmd.go_back"),
            ("cm_GoForward", "cmd.go_forward"),
            ("cm_GoToParent", "cmd.go_up"),
            ("cm_DirectoryHotlist", "cmd.hotlist"),
            ("cm_DirectoryHistory", "cmd.history"),
            ("cm_OpenTransferManager", "dialog.copy.background"),
            ("cm_GetFileSpace", "cmd.calculate_size"),
            ("cm_TerminalHere", "cmd.terminal_here"),
        ],
    ),
    (
        "menu.show",
        &[
            ("cm_RereadSource", "cmd.refresh"),
            ("cm_SrcShort", "cmd.view_short"),
            ("cm_SrcLong", "cmd.view_long"),
            ("cm_SrcThumbs", "toolbar.thumbnails"),
            ("cm_SrcTree", "cmd.tree"),
            ("cm_SrcQuickView", "toolbar.quick_view"),
            ("cm_CustomColumnViewMenu", "cmd.custom_columns"),
            ("cm_NewTab", "cmd.new_tab"),
            ("cm_CloseTab", "cmd.close_tab"),
            ("cm_PrevTab", "cmd.prev_tab"),
            ("cm_NextTab", "cmd.next_tab"),
            ("cm_SrcByName", "col.name"),
            ("cm_SrcByExt", "cmd.sort_ext"),
            ("cm_SrcBySize", "col.size"),
            ("cm_SrcByDateTime", "col.date"),
            ("cm_SrcUnsorted", "cmd.sort_unsorted"),
            ("cm_BranchView", "cmd.branch_view"),
            ("cm_SrcAllFiles", "cmd.all_files"),
            ("cm_ChatPane", "agent.pane.menu"),
            ("cm_Room", "room.title"),
            ("cm_AiChat", "ai.chat.title"),
            ("cm_ChatFiles", "agent.pane.files"),
            ("cm_WorkloadPane", "workload.pane.menu"),
            ("cm_WorkloadWindow", "workload.window.menu"),
            ("cm_WorkloadFiles", "agent.pane.files"),
            ("cm_WorkplacePane", "workplace.pane.menu"),
            ("cm_WorkplaceWindow", "workplace.window.menu"),
            ("cm_WorkplaceFiles", "agent.pane.files"),
            ("cm_TokenHouseWindow", "residence.window.menu"),
            ("cm_LibraryPane", "library.pane.menu"),
            ("cm_LibraryWindow", "library.window.menu"),
            ("cm_LibraryFiles", "library.pane.files"),
            ("cm_ProvidersPane", "providers.pane.menu"),
            ("cm_ProvidersWindow", "providers.window.menu"),
            ("cm_ProvidersFiles", "providers.pane.files"),
            ("cm_BillingPane", "billing.pane.menu"),
            ("cm_BillingWindow", "billing.window.menu"),
            ("cm_BillingFiles", "billing.pane.files"),
            ("cm_NewWorkload", "workload.proposal.menu"),
            ("cm_ThemeToggle", "toolbar.theme_toggle"),
            ("cm_ThemeNext", "cmd.themenext"),
            ("cm_VisKeyButtons", "cmd.vis_keybuttons"),
            ("cm_VisStatusBar", "cmd.vis_statusbar"),
            ("cm_VisCmdLine", "cmd.vis_cmdline"),
            ("cm_VisDirtabs", "cmd.vis_dirtabs"),
            ("cm_VisButtonBar", "cmd.vis_buttonbar"),
            ("cm_VisDriveButtons", "cmd.vis_drivebuttons"),
        ],
    ),
    (
        "menu.agent",
        &[
            ("cm_ChatPane", "agent.pane.menu"),
            ("cm_AiChat", "ai.chat.title"),
            ("cm_ChatFiles", "agent.pane.files"),
            ("cm_LibraryPane", "library.pane.menu"),
            ("cm_LibraryWindow", "library.window.menu"),
            ("cm_LibraryFiles", "library.pane.files"),
            ("cm_ProvidersPane", "providers.pane.menu"),
            ("cm_ProvidersWindow", "providers.window.menu"),
            ("cm_ProvidersFiles", "providers.pane.files"),
            ("cm_BillingPane", "billing.pane.menu"),
            ("cm_BillingWindow", "billing.window.menu"),
            ("cm_BillingFiles", "billing.pane.files"),
            ("cm_NewWorkload", "workload.proposal.menu"),
            ("cm_WorkloadPane", "workload.pane.menu"),
            ("cm_WorkloadWindow", "workload.window.menu"),
            ("cm_WorkplacePane", "workplace.pane.menu"),
            ("cm_WorkplaceWindow", "workplace.window.menu"),
            ("cm_WorkplaceFiles", "agent.pane.files"),
            ("cm_TokenHouseWindow", "residence.window.menu"),
            ("cm_RoutingSettings", "dialog.config.models"),
            ("cm_McpSettings", "dialog.config.mcp"),
            ("cm_AiModel", "cmd.aimodel"),
            ("cm_QuickAiSetup", "ai.quick.title"),
            ("cm_AiDiagnostics", "ai.diag.title"),
            ("cm_Prompts", "prompt.page.manage"),
            ("cm_PromptPicker", "prompt.pick"),
            ("cm_AnalyzeWithAgent", "workspace.analyze"),
            ("cm_ProcessWithAgent", "toolbar.process_agent"),
            ("cm_RecoverWorkspace", "workspace.checkpoint.title"),
            ("cm_ReviewWorkspace", "toolbar.review_workspace"),
            ("cm_OpenWorkspace", "toolbar.open_workspace"),
            ("cm_DiscardWorkspace", "toolbar.discard_workspace"),
            ("cm_McpTools", "toolbar.mcp_tools"),
            ("cm_AgentProject", "dev.scope.grant"),
            ("cm_RevokeAgentProject", "dev.scope.revoke"),
        ],
    ),
    (
        "menu.git",
        &[
            ("cm_GitPanel", "cmd.gitpanel"),
            ("cm_GitClone", "cmd.gitclone"),
            ("cm_GitBranches", "cmd.gitbranches"),
            ("cm_GitRemote", "cmd.gitremote"),
            ("cm_GitCopyOut", "cmd.gitcopyout"),
            ("cm_GitStage", "cmd.gitstage"),
            ("cm_GitUnstage", "cmd.gitunstage"),
            ("cm_GitCommit", "cmd.gitcommit"),
            ("cm_GitConfig", "cmd.gitconfig"),
        ],
    ),
    (
        "menu.net",
        &[
            ("cm_FtpConnect", "ftp.connect"),
            ("cm_FtpDisconnect", "ftp.disconnect"),
            ("cm_ProxySettings", "cmd.menu.proxy"),
        ],
    ),
    (
        "menu.configuration",
        &[
            ("cm_Config", "cmd.config"),
            ("cm_SetupGuide", "cmd.setup_guide"),
            // Every account, network and wallet page has its own way in, matching the page title.
            ("cm_ProxySettings", "cmd.menu.proxy"),
            ("cm_GitHubSettings", "cmd.menu.github"),
            ("cm_RoutingSettings", "dialog.config.models"),
            ("cm_McpSettings", "dialog.config.mcp"),
            ("cm_WalletPage", "dialog.config.wallet"),
            ("cm_Shortcuts", "cmd.menu.shortcuts"),
            ("cm_AgentSettings", "cmd.menu.agent"),
            ("cm_EditorSettings", "cmd.menu.editor"),
            ("cm_PackerSettings", "cmd.menu.packer"),
            ("cm_ConfigQuickAiSetup", "ai.quick.title"),
            ("cm_ConfigAiDiagnostics", "ai.diag.title"),
            ("cm_Language", "dialog.config.language"),
            ("cm_ButtonConfig", "cmd.button_bar"),
            ("cm_Plugins", "dialog.config.plugins"),
            ("cm_ReloadPlugins", "toolbar.reload_plugins"),
            ("cm_Colors", "dialog.config.colors"),
            ("cm_Fonts", "dialog.config.fonts"),
            ("cm_Security", "dialog.config.security"),
            ("cm_Dangerous", "dialog.config.dangerous"),
            ("cm_Secrets", "cmd.secrets"),
            ("cm_GitConfig", "cmd.gitconfig"),
            ("cm_ThemeToggle", "toolbar.theme_toggle"),
            ("cm_ThemeNext", "cmd.themenext"),
            ("cm_SaveSettings", "toolbar.save_settings"),
        ],
    ),
    (
        "menu.help",
        &[("cm_HelpIndex", "cmd.help"), ("cm_About", "cmd.about")],
    ),
];

const DEFAULT_CAPTIONS: &[(&str, &str, &str)] = &[
    ("Brief", "cm_SrcShort", "toolbar.brief"),
    ("Full", "cm_SrcLong", "toolbar.full"),
    ("Search", "cm_SearchFor", "toolbar.search"),
    ("Pack", "cm_PackFiles", "cmd.pack"),
    ("Unpack", "cm_UnpackFiles", "cmd.unpack"),
    ("Multi-rename", "cm_MultiRenameFiles", "cmd.multi_rename"),
    ("Compare", "cm_CompareDirs", "toolbar.compare"),
    ("Synchronize", "cm_FileSync", "toolbar.sync"),
    ("Hotlist", "cm_DirectoryHotlist", "toolbar.hotlist"),
    ("Size", "cm_GetFileSpace", "toolbar.size"),
    ("Options", "cm_Config", "cmd.config"),
];

/// Localize factory captions and automatically labelled shortcuts without
/// modifying stored user captions or migrating settings destructively.
pub fn button_caption(model: &Model, button: &BarButton) -> String {
    for &(caption, command, key) in DEFAULT_CAPTIONS {
        if button.caption == caption && button.command.eq_ignore_ascii_case(command) {
            let translated = model.t(key);
            return if translated == key {
                caption.to_owned()
            } else {
                translated
            };
        }
    }
    if button.caption.trim().is_empty() {
        for &(_, actions) in ACTION_GROUPS {
            for &(command, key) in actions {
                if button.command.eq_ignore_ascii_case(command) {
                    return model.t(key);
                }
            }
        }
    }
    button.label()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_menu_and_factory_toolbar_labels_exist_in_shipped_locales() {
        for (code, text) in [
            ("en", include_str!("../../../../locales/en.toml")),
            ("cs", include_str!("../../../../locales/cs.toml")),
            ("ar", include_str!("../../../../locales/ar.toml")),
        ] {
            let locale = rc_i18n::Locale::parse(code, text).expect("valid locale");
            for &(group, actions) in ACTION_GROUPS {
                assert!(locale.contains(group), "{code}: {group}");
                for &(_, key) in actions {
                    assert!(locale.contains(key), "{code}: {key}");
                }
            }
            for &(_, _, key) in DEFAULT_CAPTIONS {
                assert!(locale.contains(key), "{code}: {key}");
            }
        }
    }

    #[test]
    fn common_actions_are_discoverable_in_each_relevant_menu() {
        for (group, command) in [
            ("menu.show", "cm_ChatPane"),
            ("menu.show", "cm_AiChat"),
            ("menu.show", "cm_ChatFiles"),
            ("menu.show", "cm_WorkloadPane"),
            ("menu.show", "cm_WorkloadWindow"),
            ("menu.agent", "cm_NewWorkload"),
            ("menu.agent", "cm_ProvidersPane"),
            ("menu.agent", "cm_ProvidersWindow"),
            ("menu.agent", "cm_BillingPane"),
            ("menu.agent", "cm_BillingWindow"),
            ("menu.agent", "cm_WorkloadPane"),
            ("menu.agent", "cm_WorkloadWindow"),
            ("menu.agent", "cm_ChatPane"),
            ("menu.agent", "cm_AiChat"),
            ("menu.agent", "cm_ChatFiles"),
            ("menu.show", "cm_ThemeToggle"),
            ("menu.configuration", "cm_ThemeToggle"),
            ("menu.configuration", "cm_ProxySettings"),
            ("menu.configuration", "cm_GitHubSettings"),
            ("menu.configuration", "cm_RoutingSettings"),
            ("menu.configuration", "cm_McpSettings"),
            ("menu.configuration", "cm_WalletPage"),
            ("menu.configuration", "cm_Shortcuts"),
            ("menu.configuration", "cm_AgentSettings"),
            ("menu.configuration", "cm_EditorSettings"),
            ("menu.configuration", "cm_PackerSettings"),
            ("menu.net", "cm_ProxySettings"),
            ("menu.agent", "cm_RoutingSettings"),
            ("menu.agent", "cm_McpSettings"),
            ("menu.git", "cm_GitConfig"),
            ("menu.show", "cm_LibraryFiles"),
            ("menu.show", "cm_ProvidersFiles"),
            ("menu.show", "cm_BillingFiles"),
            ("menu.agent", "cm_LibraryFiles"),
            ("menu.agent", "cm_ProvidersFiles"),
            ("menu.agent", "cm_BillingFiles"),
            ("menu.commands", "cm_GoBack"),
            ("menu.commands", "cm_GoForward"),
            ("menu.commands", "cm_GoToParent"),
            ("menu.show", "cm_NextTab"),
            ("menu.show", "cm_PrevTab"),
            ("menu.file", "cm_Return"),
            ("menu.file", "cm_CopyNamesToClip"),
            ("menu.file", "cm_CopyFullNamesToClip"),
        ] {
            assert!(
                ACTION_GROUPS.iter().any(|(name, actions)| {
                    *name == group && actions.iter().any(|(action, _)| *action == command)
                }),
                "{group}: {command} is missing"
            );
        }
    }

    #[test]
    fn settings_menu_commands_open_the_page_they_name() {
        use crate::model::dialogs::OptionsTab;
        use crate::model::{CommandOutcome, Dialog, Model};
        use rc_core::config::Settings;
        use rc_core::location::Location;
        let dir = tempfile::tempdir().unwrap();
        let mut model = Model::for_test(
            Settings::default(),
            Location::local(dir.path()),
            Location::local(dir.path()),
        );
        model.config_dir_override = Some(dir.path().join("config"));
        for (command, tab) in [
            ("cm_ProxySettings", OptionsTab::Proxy),
            ("cm_GitHubSettings", OptionsTab::GitHub),
            ("cm_RoutingSettings", OptionsTab::Models),
            ("cm_McpSettings", OptionsTab::Mcp),
            ("cm_WalletPage", OptionsTab::Wallet),
            ("cm_Shortcuts", OptionsTab::Shortcuts),
            ("cm_AgentSettings", OptionsTab::Agent),
            ("cm_EditorSettings", OptionsTab::Editor),
            ("cm_PackerSettings", OptionsTab::Packer),
        ] {
            model.dialogs.clear();
            assert_eq!(model.execute(command), CommandOutcome::Ok, "{command}");
            assert!(
                matches!(model.top_dialog(), Some(Dialog::Options(state)) if state.tab == tab),
                "{command} opens {tab:?}"
            );
        }
    }

    #[test]
    fn action_catalogue_has_unique_commands_within_each_menu() {
        for &(group, actions) in ACTION_GROUPS {
            let mut seen = std::collections::HashSet::new();
            for &(command, key) in actions {
                assert!(
                    seen.insert(command.to_ascii_lowercase()),
                    "{group}: {command}"
                );
                assert!(!key.is_empty());
            }
        }
    }
}
