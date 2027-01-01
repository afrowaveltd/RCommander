//! RCommander entry point.
//!
//! The release Windows build is a GUI application: without this attribute the
//! linker produces a console binary and every start would open a black window
//! next to the file manager. Debug builds keep the console so panics and logs
//! stay visible.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use rc_core::config::Settings;
use rc_core::location::Location;
use rcommander::model::Model;
use rcommander::ui::app::RCommanderApp;

const HELP: &str = "\
RCommander — a cross-platform dual-pane file manager

USAGE:
    rcommander [--chat | --chat-pane] [--room] [--task-board] [--ai-setup] [--hf-storage] [--setup] [LEFT_DIR] [RIGHT_DIR]
    rcommander mcp [--ask | --yes | --no-ask]
    rcommander external-mcp
    rcommander external-sessions list|inspect <id>|approve <id>|reject <id>|revoke <id>|close <id>|run-pending [--json] [--confirm]
    rcommander residence create|list|show|rename|set-room|set-preferences|set-door|set-window|set-sign|clear-sign|enable|disable|remove|set-quota|storage-status|storage-list|storage-mkdir|storage-read|storage-write|storage-delete|household|audit ... [--json] [--confirm]
    rcommander household status|recover|check-out --confirm|check-in <path> --confirm|storage show|storage set <path> [--adopt-profile] [--recover] --confirm|move-out <package> --confirm|verify <package>|preview <package>|move-in <package> [--target-storage <path>] --confirm|snapshot now|snapshots|snapshot verify <file>|snapshot config ... [--json] [--confirm]
    rcommander memory --resident <res_id> stats|search|show|history|journal|create|revise|correct|retire|link|backend-put|backend-list|backend-restore|forget|offer|offers|offer-edit|offer-accept|offer-decline|offer-defer|album-list|album-create|album-show|album-update|album-add|album-remove|album-reorder|share-create|share-list|share-received|share-read|share-revoke|export|time ... [--json] [--confirm]
    rcommander orders list|create|show|events|ack|export|activate|pause|resume|complete|cancel|technical-failure|invite|remove|request-change|accept-change|reject-change|artifacts|read|write|diff|comment|comments|decision|tasks|task-submit|task-transition|task-evidence|checkpoint|handoff|takeover ... [--json] [--confirm]
    rcommander providers list|inspect <id>|test <id>|diagnose <id> [--json] [--allow-remote]
    rcommander models list [--json]
    rcommander resources status [--json]
    rcommander tasks list|inspect <id>|continuation <id>|continuation-section <id> <section> [--json]
    rcommander waits list|inspect <id>|register ...|stop-observation <id> [--json] [--confirm]
    rcommander events list|inspect <id>|acknowledge <id>|cancel <id> [--json] [--confirm]
    rcommander config list|search <intent>|inspect <step>|diagnose <step>|preview <step> <json>|apply <step> <json> [--json]
    rcommander --help | --version

OPTIONS:
    --chat            open the chat window on startup
    --chat-pane       open the chat beside the files on startup
    --room            open the group-chat room on startup
    --task-board      open the Agent Task Board and Agent Browser controls on startup
    --ai-setup        open the First AI Setup / Hugging Face browser on startup
    --hf-storage      open the model storage manager on startup
    --setup           open the two-panel Setup Guide (language first on a fresh profile)
    -h, --help        show this help
    -V, --version     print the version
    mcp               run as a Model Context Protocol server on stdio
      --ask         ask on this terminal before a destructive tool (default)
      --yes, -y     allow destructive tools without asking; the audit log still records them
      --no-ask      never allow destructive tools (read-only agent)
    external-mcp      run the Milestone 2E.5 external-agent collaboration MCP server on stdio

STATUS:
";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{HELP}");
        println!(
            "    settings     {}",
            rcommander::paths::settings_path().display()
        );
        println!(
            "    locales      {}",
            rcommander::paths::locales_dir().display()
        );
        println!(
            "    help topics  {}",
            rcommander::paths::docs_dir().display()
        );
        return;
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("{}", rcommander::build_info::BUILD.version_line());
        return;
    }
    if args.first().map(|a| a.as_str()) == Some("mcp") {
        run_mcp(&args[1..]);
        return;
    }
    if args.first().map(|a| a.as_str()) == Some("external-mcp") {
        if args.len() > 1 {
            eprintln!("rcommander external-mcp: no options are accepted (stdio only)");
            std::process::exit(2);
        }
        if let Err(error) = rcommander::external_mcp::serve_stdio() {
            eprintln!("rcommander external-mcp: {error}");
            std::process::exit(1);
        }
        return;
    }
    if let Some(code) = rcommander::external_cli::run(&args) {
        std::process::exit(code);
    }
    if let Some(code) = rcommander::consultation_cli::run(&args) {
        std::process::exit(code);
    }
    if let Some(code) = rcommander::consultation_round_cli::run(&args) {
        std::process::exit(code);
    }
    if let Some(code) = rcommander::consultation_series_cli::run(&args) {
        std::process::exit(code);
    }
    if let Some(code) = rcommander::mailbox_cli::run(&args) {
        std::process::exit(code);
    }
    if let Some(code) = rcommander::residence_cli::run(&args) {
        std::process::exit(code);
    }
    if let Some(code) = rcommander::household_cli::run(&args) {
        std::process::exit(code);
    }
    if let Some(code) = rcommander::memory_cli::run(&args) {
        std::process::exit(code);
    }
    if let Some(code) = rcommander::orders_cli::run(&args) {
        std::process::exit(code);
    }
    if let Some(code) = rcommander::toolkit_cli::run(&args) {
        std::process::exit(code);
    }
    if let Some(code) = rcommander::capability_cli::run(&args) {
        std::process::exit(code);
    }
    if let Some(code) = rcommander::diagnostics_cli::run(&args) {
        std::process::exit(code);
    }

    let locations: Vec<Location> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(|a| Location::parse(a))
        .filter_map(Result::ok)
        .collect();
    let left = locations.first().cloned();
    let right = locations.get(1).cloned();
    let startup = Startup {
        chat: args.iter().any(|a| a == "--chat"),
        chat_pane: args.iter().any(|a| a == "--chat-pane"),
        room: args.iter().any(|a| a == "--room"),
        task_board: args.iter().any(|a| a == "--task-board"),
        ai_setup: args.iter().any(|a| a == "--ai-setup"),
        hf_storage: args.iter().any(|a| a == "--hf-storage"),
        setup: args.iter().any(|a| a == "--setup"),
    };
    if let Err(e) = run_gui(left, right, startup) {
        eprintln!("rcommander: {e}");
        std::process::exit(1);
    }
}

#[derive(Default, Clone, Copy)]
struct Startup {
    chat: bool,
    chat_pane: bool,
    room: bool,
    task_board: bool,
    ai_setup: bool,
    hf_storage: bool,
    setup: bool,
}

fn run_gui(
    left: Option<Location>,
    right: Option<Location>,
    startup: Startup,
) -> Result<(), String> {
    // Existing profiles keep ordinary startup; a fresh interactive profile opens the language-first
    // welcome screen, and `--setup` opens the Guide on demand for any profile.
    let first_profile = !rcommander::paths::settings_path().exists();
    let mut app = RCommanderApp::boot(left, right);
    if startup.setup || first_profile {
        app.model.open_setup_guide(first_profile, None);
    }
    if startup.chat {
        app.model.show_chat_panel = true;
    }
    if startup.chat_pane {
        app.model.open_chat_beside_files();
    }
    if startup.room {
        app.open_room_window();
    }
    if startup.task_board {
        app.model.show_workload_window = true;
    }
    if startup.ai_setup {
        app.model.open_hf_browser();
        app.model.hf_bootstrap.visible = true;
        app.model.hf_bootstrap_inventory();
    }
    if startup.hf_storage {
        app.model.open_hf_storage();
    }
    // Publish the approval endpoint so a `rcommander mcp` client can ask this window instead of
    // guessing at a terminal. Without it the terminal confirmer still works, so a failure here is
    // a degraded mode, not an error.
    if !app.start_approval_bridge() {
        eprintln!("rcommander: no loopback socket; agent approvals will be asked in the terminal");
    }
    let settings: &Settings = &app.model.settings;
    let title = app.title();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([settings.layout.window_width, settings.layout.window_height])
            .with_min_inner_size([640.0, 400.0])
            .with_title(title)
            .with_maximized(settings.layout.window_maximized),
        ..Default::default()
    };
    eframe::run_native(
        "RCommander",
        options,
        Box::new(move |_cc| Ok(Box::new(app))),
    )
    .map_err(|e| e.to_string())
}

/// Which approval source the `mcp` subcommand uses for destructive tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ApprovalMode {
    /// Ask the running window, then this terminal; without either, refuse.
    Ask,
    /// The human already decided with `--yes`.
    Always,
    /// Never ask, never allow (`--no-ask`), e.g. for a read-only agent.
    Never,
}

/// Read `--ask`, `--yes` / `-y` and `--no-ask` out of the subcommand arguments.
fn approval_mode(args: &[String]) -> Result<ApprovalMode, String> {
    let mut mode = ApprovalMode::Ask;
    for arg in args {
        match arg.as_str() {
            "--ask" => mode = ApprovalMode::Ask,
            "--yes" | "-y" => mode = ApprovalMode::Always,
            "--no-ask" => mode = ApprovalMode::Never,
            // These two were advertised once and never implemented; a silent ignore looks like a
            // working option, so say so instead.
            "--http" | "--token" => {
                return Err(format!(
                    "{arg} is not implemented: the MCP server speaks stdio only, so a client has \
                     to start `rcommander mcp` as a subprocess"
                ));
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown option for `mcp`: {other}"));
            }
            _ => {}
        }
    }
    Ok(mode)
}

fn run_mcp(args: &[String]) {
    // The MCP server host is implemented in `rcommander::agent_host`; the
    // subcommand wires it to stdin/stdout.
    let mode = match approval_mode(args) {
        Ok(mode) => mode,
        Err(message) => {
            eprintln!("rcommander mcp: {message}");
            std::process::exit(2);
        }
    };
    let confirmer = match mode {
        ApprovalMode::Always => {
            eprintln!(
                "rcommander mcp: --yes given, destructive tools will run without asking \
                 (the capability policy and the audit log still apply)."
            );
            Some(std::sync::Arc::new(rc_agent::AllowAllConfirmer)
                as std::sync::Arc<dyn rc_agent::Confirmer>)
        }
        ApprovalMode::Never => None,
        ApprovalMode::Ask => ask_someone(),
    };
    let model = build_headless_model();
    match rcommander::agent_host::serve_stdio_with(model, confirmer) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("rcommander mcp: {e}");
            std::process::exit(1);
        }
    }
}

/// Prefer the running window, fall back to this terminal, and refuse when there is neither.
///
/// The window is the better place to ask: the dialog has the same three answers as an in-process
/// approval, and its answer is remembered in the same settings file.
fn ask_someone() -> Option<std::sync::Arc<dyn rc_agent::Confirmer>> {
    if let Some(bridge) = rc_agent::BridgeConfirmer::discover() {
        eprintln!("rcommander mcp: asking the running RCommander window for approvals");
        return Some(std::sync::Arc::new(bridge));
    }
    match rc_agent::TerminalConfirmer::from_terminal() {
        Some(confirmer) => {
            eprintln!("rcommander mcp: no RCommander window is running; asking on this terminal");
            Some(std::sync::Arc::new(confirmer))
        }
        None => {
            // A closed stdin/stdout would otherwise look like an approval loop.
            eprintln!(
                "rcommander mcp: no RCommander window and no terminal to ask on; destructive \
                 tools will be refused. Start the window, run this from a terminal, or pass \
                 --yes if you have already decided."
            );
            None
        }
    }
}

fn build_headless_model() -> Model {
    let settings = Settings::load(&rcommander::paths::settings_path()).unwrap_or_default();
    let strings = Box::new(rcommander::i18n::TranslatorStrings::discover(
        &rcommander::paths::locales_dir(),
        &settings.language,
    ));
    let home = rc_core::drive::home_dir()
        .map(Location::local)
        .unwrap_or_else(|| Location::local("/"));
    Model::boot(settings, strings, home.clone(), home)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_approval_flags_are_read_and_unknown_ones_are_reported() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<String>>();
        assert_eq!(approval_mode(&args(&[])), Ok(ApprovalMode::Ask));
        assert_eq!(approval_mode(&args(&["--yes"])), Ok(ApprovalMode::Always));
        assert_eq!(approval_mode(&args(&["-y"])), Ok(ApprovalMode::Always));
        assert_eq!(approval_mode(&args(&["--no-ask"])), Ok(ApprovalMode::Never));
        // The last flag wins, so a wrapper can override a default.
        assert_eq!(
            approval_mode(&args(&["--yes", "--no-ask"])),
            Ok(ApprovalMode::Never)
        );
        assert!(approval_mode(&args(&["--wat"])).is_err());
        // The flags nobody ever implemented must fail loudly instead of being ignored.
        assert!(approval_mode(&args(&["--http", "8080"])).is_err());
        assert!(approval_mode(&args(&["--token", "abc"])).is_err());
    }
}
