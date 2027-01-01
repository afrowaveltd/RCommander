//! Modal dialogs of the application.
//!
//! A dialog is plain state plus validation logic; the view layer renders it and
//! writes the field values back before calling the matching model action.

use crate::model::ViewerMode;
use crate::model::transfer::TransferSource;
use rc_core::config::SavedConnection;
use rc_core::ops::OverwriteMode;
use rc_runtime::project_transfer::{ProjectEntry, TransferLifecycleRecord};

/// Every dialog the application can show.
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum Dialog {
    WorkspaceRecovery(WorkspaceRecoveryState),
    /// The workspace review: what the agent changed, and whether to send it back.
    WorkspaceReview(WorkspaceReviewState),
    /// "Open with": the system's applications for one file (the context menu entry).
    OpenWith(OpenWithState),
    /// Copy (`F5`) / move (`F6`) with options.
    Transfer(TransferDialogState),
    /// Overwrite confirmation for one file.
    Overwrite(OverwriteDialogState),
    /// Create directory (`F7`).
    MakeDir(MakeDirState),
    /// Rename in place (`Shift+F6`).
    Rename(RenameState),
    /// Delete confirmation (`F8`).
    Delete(DeleteState),
    /// Search (`Alt+F7`).
    Search(SearchState),
    /// Pack (`Alt+F5`).
    Pack(PackState),
    /// Unpack (`Alt+F6`).
    Unpack(UnpackState),
    /// Multi-rename tool (`Ctrl+M`).
    MultiRename(MultiRenameState),
    /// Change attributes (`Files > Change Attributes`).
    Attributes(AttributesState),
    /// Edit the file comment (`Ctrl+Z`).
    Comment(CommentState),
    /// Directory hotlist (`Ctrl+D`).
    Hotlist(HotlistState),
    /// Options (`Configuration > Options`), one tab at a time.
    Options(OptionsState),
    QuickAiSetup(super::ai_wizard::QuickSetup),
    AiDiagnostics(super::ai_diagnostics::AiDiagnostics),
    /// FTP quick connect (`Ctrl+F`).
    FtpConnect(FtpConnectState),
    /// Synchronise directories.
    Synchronize(SyncState),
    /// Directory history of the active panel (`Alt+Down`).
    History(HistoryState),
    /// Ask for a quick filter mask (`Ctrl+F12`).
    MaskPrompt(MaskPromptState),
    /// Result of comparing the two panels (`Shift+F2`).
    Compare(CompareState),
    /// Directory tree browser (`Alt+F10`).
    Tree(TreeState),
    /// Button bar editor (`Configuration ▸ Button Bar`).
    ButtonBar(ButtonBarState),
    /// Columns and view modes editor.
    ViewModes(ViewModeDialogState),
    /// Split a file (`Files ▸ Split File`).
    Split(SplitState),
    /// Combine parts (`Files ▸ Combine Files`).
    Combine(CombineState),
    /// Create checksums (`Files ▸ Create Checksum File`).
    Checksum(ChecksumState),
    /// Verify checksums from a file.
    VerifyChecksum(VerifyChecksumState),
    /// Compare two files by content.
    CompareFiles(CompareFilesState),
    /// Duplicate finder.
    Duplicates(DuplicatesState),
    /// Unlock (or create) the encrypted credential store.
    UnlockSecrets(UnlockSecretsState),
    /// Ask whether the application may read the machine's Git configuration.
    GitConfig(GitConfigState),
    /// Offer to commit (and push) a file the editor just saved.
    GitCommit(GitCommitState),
    /// Pick a branch — or create one — for a repository panel.
    GitBranches(GitBranchesState),
    /// Fetch, pull, push or merge in a repository panel.
    GitRemote(GitRemoteState),
    /// Clone a remote into the panel.
    GitClone(GitCloneState),
    /// Ask the user to allow one side-effecting operation.
    AgentApproval(AgentApprovalState),
    /// Ask the user to allow one consequential operation of a running workload (priority 1).
    WorkloadApproval(WorkloadApprovalState),
    /// A durable agent question/approval from the shared Agent Inbox.
    AgentInbox(AgentInboxState),
    /// Describe the result the owner wants, then review the proposal (priority 2).
    NewWorkload(NewWorkloadState),
    /// Review a recovery proposal for interrupted work (priority 3).
    WorkloadRescue(WorkloadRescueState),
    /// Pick the language model the agent talks to.
    AiModel(AiModelState),
    /// Encode a file as text (MIME/UUE/XXE).
    Encode(EncodeState),
    /// Decode a text file back to binary.
    Decode(DecodeState),
    /// Save the selection to a file.
    SaveSelection(SaveSelectionState),
    /// Load a selection from a file.
    LoadSelection(LoadSelectionState),
    /// Emergency language picker, independent of the current locale.
    LanguagePicker,
    /// About box.
    About,
    /// Ask before ending a connection that may hold unsaved work.
    McpSessionEnd(McpSessionEnd),
    DeveloperScopeReview(super::developer::DeveloperScopeReview),
    /// Generic confirmation (used by the view layer).
    Confirm {
        title_key: String,
        message: String,
        action: ConfirmAction,
    },
    /// Progress of a running transfer (non-modal in spirit, but it blocks input).
    Progress(ProgressState),
    /// A connection worker is waiting to know whether a server's identity may be trusted.
    HostTrust(HostTrustState),
    /// CHAT.3a.1 transfer preview and owner consent.
    TransferPreview(TransferPreviewState),
    /// An interrupted transfer with an unknown outcome; the owner explicitly closes it.
    TransferUncertain(TransferUncertainState),
    /// Paged history browser of what was transferred, omitted and can still be looked up.
    TransferBrowser(TransferBrowserState),
    /// Detailed context-occupancy breakdown opened from the compact chat indicator.
    ContextDetails(ContextDetailsState),
}

/// The question a blocked connection worker is waiting on, and the localisation keys
/// the view needs to phrase it.
///
/// The state deliberately holds no credential: the request carries a host, a port, an
/// algorithm and a fingerprint, and nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostTrustState {
    /// What exactly is being asked.
    pub request: rc_remote::HostTrustRequest,
    /// The decision offered by default, mirroring
    /// [`rc_remote::HostTrustSituation::default_decision`].
    pub default: rc_remote::HostTrustDecision,
}

impl HostTrustState {
    pub fn new(request: rc_remote::HostTrustRequest) -> Self {
        let default = request.default_decision();
        HostTrustState { request, default }
    }

    /// Localisation key for the heading.
    pub fn title_key(&self) -> &'static str {
        match &self.request.situation {
            rc_remote::HostTrustSituation::FirstUse => "trust.title.first_use",
            rc_remote::HostTrustSituation::NewKeyType { .. } => "trust.title.new_type",
            rc_remote::HostTrustSituation::Changed { .. } => "trust.title.changed",
        }
    }

    /// Localisation key for the explanation.
    pub fn body_key(&self) -> &'static str {
        match &self.request.situation {
            rc_remote::HostTrustSituation::FirstUse => "trust.body.first_use",
            rc_remote::HostTrustSituation::NewKeyType { .. } => "trust.body.new_type",
            rc_remote::HostTrustSituation::Changed { .. } => "trust.body.changed",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorkspaceRecoveryState {
    pub(crate) entries: Vec<super::chat::WorkspaceRecoveryInfo>,
    pub(crate) inspected: Option<std::sync::Arc<str>>,
    pub(crate) discard: Option<String>,
    pub(crate) error: Option<String>,
}

/// The Git-configuration approval dialog.
#[derive(Clone, Debug)]
pub struct GitConfigState {
    /// What was found, for the user to judge.
    pub config: rc_git::GitConfig,
    /// The answer is valid for every future start.
    pub remember: bool,
    /// True when the configuration is already in use (re-opened for inspection).
    pub approved: bool,
    /// Problem of the last action, if any.
    pub status: String,
}

impl PartialEq for GitConfigState {
    fn eq(&self, other: &Self) -> bool {
        // Comparing the summary keeps the secrets out of any equality check (and out
        // of a panic message that might print them).
        self.approved == other.approved
            && self.remember == other.remember
            && self.status == other.status
            && self.config.summary == other.config.summary
    }
}

impl GitConfigState {
    /// Ask about a freshly loaded configuration.
    pub fn asking(config: rc_git::GitConfig) -> Self {
        GitConfigState {
            config,
            remember: true,
            approved: false,
            status: String::new(),
        }
    }

    /// Show a configuration that is already active.
    pub fn approved(config: rc_git::GitConfig) -> Self {
        GitConfigState {
            config,
            remember: true,
            approved: true,
            status: String::new(),
        }
    }

    pub fn is_asking(&self) -> bool {
        !self.approved
    }

    /// The summary lines the dialog shows, without any secret value.
    pub fn lines(&self) -> Vec<String> {
        let summary = &self.config.summary;
        let mut lines = Vec::new();
        if let Some(identity) = &summary.identity {
            lines.push(format!(
                "git.identity|{} <{}>",
                identity.name, identity.email
            ));
        }
        if let Some(helper) = &summary.credential_helper {
            lines.push(format!("git.credential_helper|{helper}"));
        }
        for host in &summary.credential_hosts {
            lines.push(format!("git.credential|{host}"));
        }
        for rewrite in &summary.url_rewrites {
            lines.push(format!(
                "git.rewrite|{} -> {}",
                rewrite.instead_of, rewrite.base
            ));
        }
        if let Some(ssh) = &summary.ssh_command {
            lines.push(format!("git.ssh|{ssh}"));
        }
        if let Some(branch) = &summary.default_branch {
            lines.push(format!("git.default_branch|{branch}"));
        }
        for source in &summary.sources {
            lines.push(format!("git.source|{source}"));
        }
        for problem in &summary.problems {
            lines.push(format!("git.problem|{problem}"));
        }
        lines
    }
}

/// The "commit on save" dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct GitCommitState {
    /// Repository root the file belongs to.
    pub root: std::path::PathBuf,
    /// Paths to stage and commit, relative to the root.
    pub paths: Vec<String>,
    /// Commit message, editable.
    pub message: String,
    /// Push after committing.
    pub push: bool,
    /// Commit on every save from now on.
    pub remember: bool,
    /// Result of the last attempt.
    pub status: String,
}

impl GitCommitState {
    /// What the dialog calls the change: one file, or a count.
    pub fn description(&self) -> String {
        match self.paths.len() {
            0 => "nothing".to_string(),
            1 => self.paths[0].clone(),
            count => format!("{count} files"),
        }
    }
}

/// The model picker: which server, which model, and a way to try it.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct AiModelState {
    /// Model selected in the list (a click does not commit until the button is pressed).
    pub selected: Option<usize>,
    /// Result of the last action.
    pub status: String,
}

/// The approval dialog for one side-effecting operation.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentApprovalState {
    /// What the user is being asked about.
    pub pending: super::policy::PendingApproval,
    /// The request the answer applies to.
    pub request: rc_core::policy::Request,
    /// Allow this operation for the rest of the session.
    pub remember_for_session: bool,
    /// The user asked for "allow always", so the confirmation step is showing.
    pub confirming_always: bool,
    /// What the user typed into that confirmation step; must equal [`super::policy::CONFIRM_WORD`].
    pub typed: String,
    /// Result of the last action.
    pub status: String,
    /// Set when the question came from a running `rcommander mcp` client instead of this process.
    pub bridge_id: Option<u64>,
    /// Set when the question came from a chat worker waiting for a tool call (Phase 16.32).
    pub chat_tool: Option<u64>,
    /// Whether this action supports storing a standing approval.
    pub allow_always: bool,
    /// True when the standing approval is the *target* for this session, not a permanent setting.
    ///
    /// A gateway question — Craft's lookups and its reviewed definitions — is answered for an exact
    /// target the tool itself named, kept in memory for the session and never written to settings.
    /// The confirmation screen says which of the two the button will do.
    pub task_scope: bool,
}

/// The New Workload dialog: the owner's objective, the proposal and the decision.
///
/// The two stages are deliberate. First the owner says what they want, in their own words. Then they
/// see the review, the plan and what it would need, and choose one of four answers. Nothing is created
/// before that second answer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewWorkloadState {
    /// What the owner typed.
    pub objective: String,
    /// The proposal, once the review has produced one.
    pub proposal: Option<Box<rc_runtime::workload_proposal::Proposal>>,
    /// The wording the owner is editing, when they chose "edit".
    pub edited: String,
    /// True while the owner is editing the assignment.
    pub editing: bool,
    /// What the last action said.
    pub status: String,
    /// The durable identifier of the workload this dialog created, once it did.
    pub created: Option<String>,
}

/// The recovery proposal for one interrupted workload, as the owner reviews it.
///
/// The inspection is the authoritative half: it is read from the durable record and exists with no
/// model and no network. The outcome adds a model's *proposal*, checked against that record, and a
/// refusal when the model's version did not survive the check. Both are shown together so the owner
/// can tell which evidence is a fact and which is a suggestion.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadRescueState {
    /// The durable workload this proposal is about.
    pub workload: String,
    /// What the record says, read without a model.
    pub inspection: Box<rc_core::rescue::Inspection>,
    /// The proposal and where it came from.
    pub outcome: Box<rc_runtime::workload_rescue::Outcome>,
}

/// One open question from a running workload, as the dialog shows it.
///
/// The request is the runtime's own value rather than a paraphrase: what the owner reads is what the
/// tool will be given, and the answer is bound to the same fingerprint.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkloadApprovalState {
    /// The workload the question belongs to.
    pub workload: String,
    /// The runtime's identifier for this question; the answer goes back to exactly this one.
    pub id: u64,
    /// Everything the owner is being asked about.
    pub request: rc_runtime::workload_approval::ApprovalRequest,
    /// Result of the last action, when one failed.
    pub status: String,
}

/// One Agent Inbox question shown in the desktop dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentInboxState {
    pub workload: String,
    pub request: rc_core::workload::InboxRequestRecord,
    pub reply: String,
    /// Clarification or validation message shown under the reply field.
    pub status: String,
}

/// The clone dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct GitCloneState {
    /// Remote URL to clone.
    pub url: String,
    /// Directory the repository is created in.
    pub target: String,
    /// Folder name inside the target.
    pub folder: String,
    /// Result of the last attempt.
    pub status: String,
}

impl GitCloneState {
    /// Full path the clone would create.
    pub fn destination(&self) -> std::path::PathBuf {
        let folder = if self.folder.trim().is_empty() {
            folder_name(&self.url)
        } else {
            self.folder.trim().to_string()
        };
        std::path::Path::new(self.target.trim()).join(folder)
    }
}

/// The repository name a URL implies: the last path segment without `.git`.
pub fn folder_name(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    let last = trimmed
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("repository")
        .trim_end_matches(".git");
    if last.is_empty() {
        "repository".to_string()
    } else {
        last.to_string()
    }
}

/// The remote operations dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct GitRemoteState {
    pub root: std::path::PathBuf,
    pub branch: String,
    pub upstream: String,
    /// Commits the local branch has that the remote does not.
    pub ahead: usize,
    /// Commits the remote has that the local branch does not.
    pub behind: usize,
    /// Branch name to merge into the current one.
    pub merge_from: String,
    /// Result of the last action.
    pub status: String,
}

/// The branch picker of a repository panel.
#[derive(Clone, Debug, PartialEq)]
pub struct GitBranchesState {
    /// Repository root.
    pub root: std::path::PathBuf,
    /// Branch that is checked out now.
    pub current: String,
    /// Every local branch.
    pub branches: Vec<String>,
    /// Branch selected in the list.
    pub selected: Option<usize>,
    /// Switch even though the working tree has changes.
    pub allow_dirty: bool,
    /// The tree is dirty, so the switch needs the extra confirmation.
    pub dirty: bool,
    /// Name for a new branch.
    pub new_branch: String,
    /// Result of the last action.
    pub status: String,
}

impl GitBranchesState {
    /// The branch the buttons would act on.
    pub fn chosen(&self) -> Option<&String> {
        self.selected
            .and_then(|index| self.branches.get(index))
            .filter(|name| **name != self.current)
    }
}

/// Which tab of the options dialog is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OptionsTab {
    Display,
    Language,
    Colors,
    /// The three text roles: body, heading and monospaced (Phase 14.7).
    Fonts,
    Editor,
    Packer,
    Ftp,
    Agent,
    /// System, environment, direct or manual HTTP proxy for outbound providers (network).
    Proxy,
    /// Owner-scoped read-only GitHub connection and wallet reference.
    GitHub,
    /// The credential wallet: create, unlock, lock and what uses it.
    Wallet,
    /// Capability policy, stored pre-approvals and the audit trail (Phase 16.0d).
    Security,
    /// The prompt catalogue and its editor (Phase 16.17b).
    Prompts,
    /// Installed plugins: which are on, what they may do, where they came from (Phase 18.7).
    Plugins,
    /// Model connections, egress and what discovery found (Phase 16.20).
    Models,
    /// MCP servers, their trust level and what they publish (Phase 16.31).
    Mcp,
    Shortcuts,
    /// Factory resets; the page warns loudly because nothing here can be undone.
    Dangerous,
}

impl OptionsTab {
    /// The pages grouped the way the settings sidebar shows them: network, accounts and the wallet
    /// sit together under one heading, the dangerous reset page stays at the very end.
    pub const GROUPS: &'static [(&'static str, &'static [OptionsTab])] = &[
        (
            "settings.group.appearance",
            &[
                OptionsTab::Display,
                OptionsTab::Language,
                OptionsTab::Colors,
                OptionsTab::Fonts,
            ],
        ),
        (
            "settings.group.files",
            &[OptionsTab::Editor, OptionsTab::Packer],
        ),
        (
            "settings.group.network",
            &[
                OptionsTab::Proxy,
                OptionsTab::Ftp,
                OptionsTab::GitHub,
                OptionsTab::Models,
            ],
        ),
        (
            "settings.group.secrets",
            &[OptionsTab::Wallet, OptionsTab::Security],
        ),
        (
            "settings.group.agent",
            &[
                OptionsTab::Agent,
                OptionsTab::Prompts,
                OptionsTab::Plugins,
                OptionsTab::Mcp,
            ],
        ),
        (
            "settings.group.system",
            &[OptionsTab::Shortcuts, OptionsTab::Dangerous],
        ),
    ];

    /// Every page, in sidebar order.
    pub fn all() -> [OptionsTab; 18] {
        [
            OptionsTab::Display,
            OptionsTab::Language,
            OptionsTab::Colors,
            OptionsTab::Fonts,
            OptionsTab::Editor,
            OptionsTab::Packer,
            OptionsTab::Proxy,
            OptionsTab::Ftp,
            OptionsTab::GitHub,
            OptionsTab::Models,
            OptionsTab::Wallet,
            OptionsTab::Security,
            OptionsTab::Agent,
            OptionsTab::Prompts,
            OptionsTab::Plugins,
            OptionsTab::Mcp,
            OptionsTab::Shortcuts,
            OptionsTab::Dangerous,
        ]
    }

    pub fn key(self) -> &'static str {
        match self {
            OptionsTab::Display => "dialog.config.display",
            OptionsTab::Language => "dialog.config.language",
            OptionsTab::Colors => "dialog.config.colors",
            OptionsTab::Fonts => "dialog.config.fonts",
            OptionsTab::Editor => "dialog.config.editor",
            OptionsTab::Packer => "dialog.config.packer",
            OptionsTab::Ftp => "dialog.config.ftp",
            OptionsTab::Agent => "dialog.config.agent",
            OptionsTab::Proxy => "dialog.config.proxy",
            OptionsTab::GitHub => "dialog.config.github",
            OptionsTab::Wallet => "dialog.config.wallet",
            OptionsTab::Security => "dialog.config.security",
            OptionsTab::Prompts => "dialog.config.prompts",
            OptionsTab::Plugins => "dialog.config.plugins",
            OptionsTab::Models => "dialog.config.models",
            OptionsTab::Mcp => "dialog.config.mcp",
            OptionsTab::Shortcuts => "dialog.config.shortcuts",
            OptionsTab::Dangerous => "dialog.config.dangerous",
        }
    }
}

impl super::Model {
    /// Open the options dialog on a named page.
    ///
    /// The menu offers the pages that became features (fonts, security, colours) directly, so a
    /// user who wants to change a font does not have to remember which page it lives on.
    pub fn open_options_on(&mut self, tab: super::dialogs::OptionsTab) -> super::CommandOutcome {
        let state = super::dialogs::OptionsState::new(&self.settings, tab);
        self.open_dialog(super::Dialog::Options(state));
        super::CommandOutcome::Ok
    }
}

/// The result of one optional check of one candidate.
///
/// The version is the digest of the staged candidate the check looked at. A result whose version no
/// longer matches the item is stale: it describes bytes the review is not showing, and saying
/// "checked" about different bytes would be a lie the owner cannot see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationRecord {
    /// Digest of the candidate the check read.
    pub version: String,
    /// What the check concluded.
    pub outcome: rc_core::validate::Outcome,
}

impl ValidationRecord {
    /// True when this record still describes `item` and the bytes its ticks would write.
    ///
    /// A partial selection assembles different bytes from the candidate the check saw, so the
    /// record cannot vouch for what would actually be written.
    pub fn applies_to(&self, item: &crate::model::workspacereview::ReviewItem) -> bool {
        item.copy_version.as_deref() == Some(self.version.as_str()) && item.all_hunks_taken()
    }
}

/// A check that is running, shared between the dialog and its worker thread.
///
/// The dialog keeps it so the owner can see progress and cancel; the worker owns the flag the
/// cancellation sets and leaves the outcome behind when it finishes.
#[derive(Clone, Default)]
pub struct ValidationJob(Option<std::sync::Arc<ValidationSlot>>);

#[derive(Default)]
struct ValidationSlot {
    relative: String,
    version: String,
    cancel: rc_core::validate::Cancel,
    outcome: std::sync::Mutex<Option<rc_core::validate::Outcome>>,
}

impl std::fmt::Debug for ValidationJob {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(slot) => formatter
                .debug_struct("ValidationJob")
                .field("relative", &slot.relative)
                .finish_non_exhaustive(),
            None => formatter.write_str("ValidationJob(none)"),
        }
    }
}

impl PartialEq for ValidationJob {
    /// Identity, not outcome: the same running check is the same job, and a dialog that is cloned
    /// while a check runs must keep pointing at it.
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(left), Some(right)) => std::sync::Arc::ptr_eq(left, right),
            _ => false,
        }
    }
}

impl ValidationJob {
    /// Start `plan` against `item`'s staged candidate on a worker thread.
    ///
    /// The bytes are read here, once, and the worker proves they are still the reviewed version
    /// before and after the check runs.
    pub fn start(
        relative: String,
        item: &crate::model::workspacereview::ReviewItem,
        plan: rc_core::validate::ValidationPlan,
        limits: rc_core::validate::Limits,
    ) -> ValidationJob {
        let slot = std::sync::Arc::new(ValidationSlot {
            relative,
            version: item.copy_version.clone().unwrap_or_default(),
            cancel: rc_core::validate::Cancel::new(),
            outcome: std::sync::Mutex::new(None),
        });
        let worker = std::sync::Arc::clone(&slot);
        let file = item.copy.clone();
        std::thread::spawn(move || {
            let bytes = std::fs::read(&file).unwrap_or_default();
            let outcome = rc_core::validate::run(&plan, &file, &bytes, &limits, &worker.cancel);
            if let Ok(mut slot) = worker.outcome.lock() {
                *slot = Some(outcome);
            }
        });
        ValidationJob(Some(slot))
    }

    /// The file this job is checking.
    pub fn relative(&self) -> Option<&str> {
        self.0.as_ref().map(|slot| slot.relative.as_str())
    }

    /// The digest of the candidate the job was started for.
    pub fn version(&self) -> Option<&str> {
        self.0.as_ref().map(|slot| slot.version.as_str())
    }

    /// Ask the check to stop. It kills and reaps the child process.
    pub fn cancel(&self) {
        if let Some(slot) = &self.0 {
            slot.cancel.cancel();
        }
    }

    /// The outcome, once the worker has finished.
    pub fn take(&self) -> Option<rc_core::validate::Outcome> {
        let slot = self.0.as_ref()?;
        slot.outcome.lock().ok()?.take()
    }
}

/// A check waiting for the second, explicit approval that starts a program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingValidation {
    /// The file whose candidate would be checked.
    pub relative: String,
    /// The exact plan that will run when the owner approves it.
    pub plan: rc_core::validate::ValidationPlan,
}

impl PendingValidation {
    /// The command line the owner is asked to allow.
    pub fn command(&self) -> Option<String> {
        self.plan.command_line()
    }

    /// Why this check parses rather than runs.
    pub fn reason(&self) -> Option<&'static str> {
        self.plan.parse_only_reason()
    }
}

/// The review of a workspace before anything is sent back.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkspaceReviewState {
    /// The files, their diffs and their ticks.
    pub review: crate::model::workspacereview::WorkspaceReview,
    /// Index of the file whose diff is shown.
    pub selected: usize,
    /// Set when applying failed, so the dialog can say why and stay open.
    pub status: String,
    /// Optional checks the owner asked for, by file name inside the workspace.
    pub validation: std::collections::BTreeMap<String, ValidationRecord>,
    /// A check that is running, with its cancellation.
    pub job: ValidationJob,
    /// A program check waiting for its own approval. Nothing runs while this is set.
    pub pending: Option<PendingValidation>,
}

impl WorkspaceReviewState {
    /// Build the state from a fresh review.
    pub fn new(review: crate::model::workspacereview::WorkspaceReview) -> Self {
        WorkspaceReviewState {
            review,
            selected: 0,
            status: String::new(),
            validation: std::collections::BTreeMap::new(),
            job: ValidationJob::default(),
            pending: None,
        }
    }

    /// Record the outcome of a finished check, if it is still about the same candidate.
    pub fn finish_validation(&mut self) {
        let Some(outcome) = self.job.take() else {
            return;
        };
        let Some(relative) = self.job.relative().map(str::to_string) else {
            return;
        };
        let version = self.job.version().unwrap_or_default().to_string();
        self.validation
            .insert(relative, ValidationRecord { version, outcome });
        self.job = ValidationJob::default();
    }

    /// Drop the record for `relative`, because the candidate it described is gone.
    pub fn drop_validation(&mut self, relative: &str) {
        self.validation.remove(relative);
    }

    /// The record for `relative`, when it still describes what would be written.
    pub fn validation_for(
        &self,
        relative: &str,
        item: &crate::model::workspacereview::ReviewItem,
    ) -> Option<&ValidationRecord> {
        self.validation
            .get(relative)
            .filter(|record| record.applies_to(item))
    }

    /// The file whose diff is on screen.
    pub fn current(&self) -> Option<&crate::model::workspacereview::ReviewItem> {
        self.review.items.get(self.selected)
    }

    /// The same file, for the ticks the user is changing.
    pub fn current_mut(&mut self) -> Option<&mut crate::model::workspacereview::ReviewItem> {
        self.review.items.get_mut(self.selected)
    }
}

/// The "open with" chooser.
///
/// Linux and macOS have no standard dialog for this, so the list comes from the desktop's own
/// `.desktop` files — which is where the system menu gets it from as well. Windows uses its native
/// chooser instead and never shows this dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenWithState {
    /// The file to open.
    pub path: std::path::PathBuf,
    /// Applications offered, already sorted and deduplicated.
    pub apps: Vec<rc_core::desktop::DesktopApp>,
    /// Index of the highlighted application.
    pub selected: usize,
    /// Filter typed by the user.
    pub filter: String,
}

impl OpenWithState {
    /// Build the list for one file.
    pub fn new(path: &std::path::Path, apps: Vec<rc_core::desktop::DesktopApp>) -> Self {
        OpenWithState {
            path: path.to_path_buf(),
            apps,
            selected: 0,
            filter: String::new(),
        }
    }

    /// The applications matching the filter, in display order.
    pub fn visible(&self) -> Vec<&rc_core::desktop::DesktopApp> {
        let needle = self.filter.trim().to_lowercase();
        self.apps
            .iter()
            .filter(|app| needle.is_empty() || app.name.to_lowercase().contains(&needle))
            .collect()
    }

    /// The application the user picked, if any.
    pub fn chosen(&self) -> Option<&rc_core::desktop::DesktopApp> {
        self.visible().get(self.selected).copied()
    }
}

/// Copy/move dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct TransferDialogState {
    pub move_it: bool,
    pub destination: String,
    pub sources: Vec<String>,
    /// Copy in the background queue.
    pub background: bool,
    pub verify: bool,
    pub preserve_times: bool,
    pub overwrite: OverwriteMode,
    /// Previously asked a silent overwrite question; now maps to stop/error when no explicit
    /// mode was chosen.
    pub ask_overwrite: bool,
    /// Stop after the first item failure instead of continuing independent items.
    pub stop_on_error: bool,
    /// Scheduler priority 0..=9 (higher is considered first).
    pub priority: u8,
    /// Optional pacing limit in MiB/s; empty means unlimited.
    pub rate_limit_mib: String,
}

impl TransferDialogState {
    pub fn new(move_it: bool, sources: Vec<String>, destination: impl Into<String>) -> Self {
        TransferDialogState {
            move_it,
            destination: destination.into(),
            sources,
            background: false,
            verify: false,
            preserve_times: true,
            overwrite: OverwriteMode::Fail,
            ask_overwrite: true,
            stop_on_error: false,
            priority: 0,
            rate_limit_mib: String::new(),
        }
    }

    /// Parse the optional rate limit field. Blank means unlimited; an invalid or non-positive
    /// value is refused rather than silently ignored.
    pub fn rate_limit_bytes_per_sec(&self) -> Result<Option<u64>, String> {
        let text = self.rate_limit_mib.trim();
        if text.is_empty() {
            return Ok(None);
        }
        let mib: f64 = text
            .parse()
            .map_err(|_| "invalid rate limit (MiB/s)".to_string())?;
        if !mib.is_finite() || mib <= 0.0 {
            return Err("rate limit must be a positive number".to_string());
        }
        Ok(Some((mib * 1024.0 * 1024.0) as u64))
    }

    /// Validate the dialog before running it.
    pub fn validate(&self) -> Result<(), String> {
        if self.sources.is_empty() {
            return Err("no files selected".to_string());
        }
        if self.destination.trim().is_empty() {
            return Err("empty destination".to_string());
        }
        if self.rate_limit_bytes_per_sec().is_err() {
            return Err("invalid rate limit (MiB/s)".to_string());
        }
        Ok(())
    }

    pub fn title_key(&self) -> &'static str {
        if self.move_it {
            "dialog.move.title"
        } else {
            "dialog.copy.title"
        }
    }

    /// Summary line: `3 files (1.2 MiB)`.
    pub fn summary(&self) -> String {
        format!("{} file(s)", self.sources.len())
    }
}

/// Overwrite question for one destination file.
#[derive(Clone, Debug, PartialEq)]
pub struct OverwriteDialogState {
    pub source: String,
    pub destination: String,
    pub source_size: u64,
    pub destination_size: u64,
    pub source_time: Option<i64>,
    pub destination_time: Option<i64>,
    /// Index of the file in the running batch and the batch size.
    pub index: usize,
    pub total: usize,
}

impl OverwriteDialogState {
    /// True when the new file is newer than the old one.
    pub fn source_is_newer(&self) -> bool {
        match (self.source_time, self.destination_time) {
            (Some(a), Some(b)) => a > b,
            _ => true,
        }
    }

    /// True when the sizes differ.
    pub fn size_differs(&self) -> bool {
        self.source_size != self.destination_size
    }
}

/// `F7` create-directory dialog.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct MakeDirState {
    pub name: String,
    /// Create the directory in the target panel instead of the source.
    pub in_target_panel: bool,
}

impl MakeDirState {
    /// Validate the directory name: rejects empty names and path separators.
    pub fn validate(&self) -> Result<(), String> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err("empty name".to_string());
        }
        if name.contains('/') || name.contains('\\') {
            return Err("name must not contain a path separator".to_string());
        }
        if name == "." || name == ".." {
            return Err("reserved name".to_string());
        }
        Ok(())
    }
}

/// `Shift+F6` rename dialog.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct RenameState {
    pub original: String,
    pub name: String,
    /// Rename the extension only.
    pub keep_extension: bool,
}

impl RenameState {
    pub fn new(original: impl Into<String>) -> Self {
        let original = original.into();
        RenameState {
            name: original.clone(),
            original,
            keep_extension: false,
        }
    }

    /// The effective new name, honouring "keep extension".
    pub fn effective_name(&self) -> String {
        if !self.keep_extension {
            return self.name.trim().to_string();
        }
        let new = self.name.trim();
        if let Some(dot) = self.original.rfind('.')
            && dot > 0
            && !new.contains('.')
        {
            return format!("{new}{}", &self.original[dot..]);
        }
        new.to_string()
    }

    pub fn validate(&self) -> Result<(), String> {
        let name = self.effective_name();
        if name.is_empty() {
            return Err("empty name".to_string());
        }
        if name.contains('/') || name.contains('\\') {
            return Err("name must not contain a path separator".to_string());
        }
        if name == self.original {
            return Err("name unchanged".to_string());
        }
        Ok(())
    }
}

/// Delete confirmation.
#[derive(Clone, Debug, PartialEq)]
pub struct DeleteState {
    pub paths: Vec<String>,
    /// Delete permanently instead of using the recycle bin.
    pub permanent: bool,
}

impl DeleteState {
    pub fn new(paths: Vec<String>, permanent: bool) -> Self {
        DeleteState { paths, permanent }
    }

    pub fn count(&self) -> usize {
        self.paths.len()
    }
}

/// Search dialog (`Alt+F7`).
#[derive(Clone, Debug, PartialEq)]
pub struct SearchState {
    pub root: String,
    /// Which workflow this search belongs to.
    ///
    /// Classical keeps the traditional behaviour byte for byte. Intelligent uses the deterministic
    /// discovery engine: a bounded, cancellable walk whose results are ranked by how well the name answers
    /// the query, and whose accepted result is revealed in the panel the owner is not working in. Neither
    /// mode uses a provider.
    pub mode: SearchMode,
    pub name_mask: String,
    pub content: String,
    pub case_sensitive: bool,
    pub whole_words: bool,
    pub regex: bool,
    pub subdirs: bool,
    pub search_archives: bool,
    pub search_hidden: bool,
    pub follow_links: bool,
    pub max_results: usize,
    /// Results collected so far: (path, matched line).
    pub results: Vec<SearchHit>,
    pub running: bool,
    pub truncated: bool,
}

/// The two search workflows (Phase 42.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchMode {
    /// Traditional: the initiating panel, unranked streaming results.
    #[default]
    Classical,
    /// Discovery: ranked results, accepted through the intelligent reveal policy.
    Intelligent,
}

impl SearchMode {
    /// Which reveal policy accepts a result from this workflow.
    ///
    /// The mode and the policy are one decision, not two: a search that ranks results by how well they
    /// answer the query is useless if acceptance then puts the answer where the owner was working.
    pub fn reveal_policy(self) -> rc_core::reveal::RevealPolicy {
        match self {
            SearchMode::Classical => rc_core::reveal::RevealPolicy::Classical,
            SearchMode::Intelligent => rc_core::reveal::RevealPolicy::Intelligent,
        }
    }
}

/// One search result row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub path: String,
    pub line: Option<String>,
    pub size: u64,
}

impl SearchState {
    pub fn new(root: impl Into<String>) -> Self {
        SearchState {
            root: root.into(),
            mode: SearchMode::Classical,
            name_mask: "*.*".to_string(),
            content: String::new(),
            case_sensitive: false,
            whole_words: false,
            regex: false,
            subdirs: true,
            search_archives: false,
            search_hidden: false,
            follow_links: false,
            max_results: 10_000,
            results: Vec::new(),
            running: false,
            truncated: false,
        }
    }

    /// True when the search also looks inside file contents.
    pub fn is_content_search(&self) -> bool {
        !self.content.is_empty()
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.root.trim().is_empty() {
            return Err("empty start directory".to_string());
        }
        if self.name_mask.trim().is_empty() && self.content.trim().is_empty() {
            return Err("nothing to search for".to_string());
        }
        Ok(())
    }
}

/// Pack dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct PackState {
    pub archive_name: String,
    /// `zip`, `tar.gz`, `7z`, `tar`.
    pub format: String,
    pub level: u8,
    pub password: String,
    pub sources: Vec<String>,
    pub delete_after: bool,
}

impl PackState {
    pub fn new(sources: Vec<String>, default_name: impl Into<String>) -> Self {
        PackState {
            archive_name: default_name.into(),
            format: "zip".to_string(),
            level: 6,
            password: String::new(),
            sources,
            delete_after: false,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.sources.is_empty() {
            return Err("no files selected".to_string());
        }
        if self.archive_name.trim().is_empty() {
            return Err("empty archive name".to_string());
        }
        if self.level > 9 {
            return Err("compression level must be 0-9".to_string());
        }
        Ok(())
    }
}

/// Unpack dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct UnpackState {
    pub archive: String,
    pub destination: String,
    /// Only these members (empty = everything).
    pub members: Vec<String>,
    pub password: String,
    pub extract_paths: bool,
}

impl UnpackState {
    pub fn new(archive: impl Into<String>, destination: impl Into<String>) -> Self {
        UnpackState {
            archive: archive.into(),
            destination: destination.into(),
            members: Vec::new(),
            password: String::new(),
            extract_paths: true,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.archive.trim().is_empty() {
            return Err("no archive selected".to_string());
        }
        if self.destination.trim().is_empty() {
            return Err("empty destination".to_string());
        }
        Ok(())
    }
}

/// Multi-rename tool state.
#[derive(Clone, Debug, PartialEq)]
pub struct MultiRenameState {
    /// Name pattern with the supported placeholders.
    pub pattern: String,
    /// Extension pattern (`[E]` keeps the original extension).
    pub extension_pattern: String,
    pub search_for: String,
    pub replace_with: String,
    pub use_regex: bool,
    pub counter_start: u64,
    pub counter_step: u64,
    pub counter_digits: usize,
    pub sources: Vec<String>,
    /// Rows previewed in the dialog: (original, new).
    pub preview: Vec<(String, String)>,
}

impl MultiRenameState {
    pub fn new(sources: Vec<String>) -> Self {
        MultiRenameState {
            pattern: "[N]".to_string(),
            extension_pattern: "[E]".to_string(),
            search_for: String::new(),
            replace_with: String::new(),
            use_regex: false,
            counter_start: 1,
            counter_step: 1,
            counter_digits: 0,
            sources,
            preview: Vec::new(),
        }
    }

    /// Recompute the preview rows.
    pub fn refresh_preview(&mut self) {
        self.preview = self
            .sources
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let counter = self.counter_start as i64 + self.counter_step as i64 * i as i64;
                let new = crate::model::commands::apply_rename_pattern(
                    name,
                    &self.pattern,
                    &self.extension_pattern,
                    counter.max(0) as u64,
                    self.counter_digits,
                    &self.search_for,
                    &self.replace_with,
                );
                (name.clone(), new)
            })
            .collect();
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.sources.is_empty() {
            return Err("no files selected".to_string());
        }
        if self.pattern.trim().is_empty() {
            return Err("empty name pattern".to_string());
        }
        Ok(())
    }
}

/// Change-attributes dialog.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct AttributesState {
    pub readonly: Option<bool>,
    pub hidden: Option<bool>,
    pub system: Option<bool>,
    pub archive: Option<bool>,
    pub unix_mode: Option<u32>,
    pub recursive: bool,
    pub paths: Vec<String>,
}

impl AttributesState {
    pub fn validate(&self) -> Result<(), String> {
        if self.paths.is_empty() {
            return Err("no files selected".to_string());
        }
        if self.readonly.is_none()
            && self.hidden.is_none()
            && self.system.is_none()
            && self.archive.is_none()
            && self.unix_mode.is_none()
        {
            return Err("no attribute changed".to_string());
        }
        if let Some(mode) = self.unix_mode
            && mode > 0o7777
        {
            return Err("invalid mode".to_string());
        }
        Ok(())
    }
}

/// File-comment dialog.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct CommentState {
    pub path: String,
    pub name: String,
    pub text: String,
    pub original: String,
}

impl CommentState {
    pub fn new(path: impl Into<String>, name: impl Into<String>, text: impl Into<String>) -> Self {
        let text = text.into();
        CommentState {
            path: path.into(),
            name: name.into(),
            text: text.clone(),
            original: text,
        }
    }

    pub fn is_modified(&self) -> bool {
        self.text != self.original
    }
}

/// Directory hotlist dialog/editor.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct HotlistState {
    pub selected: Option<usize>,
    pub edit_title: String,
    pub edit_path: String,
    pub adding: bool,
}

/// FTP/SFTP quick-connect dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct FtpConnectState {
    pub connection: SavedConnection,
    pub save_password: bool,
    pub status: String,
    /// A saved-profile credential prompt, not an editable connection form.
    pub password_session: Option<rc_core::sessions::Session>,
    /// Optional existing-wallet unlock form within the saved-session prompt.
    pub wallet_passphrase: Option<String>,
    pub target_side: Option<super::Side>,
    pub password_rejected: bool,
    /// Session selected in the "saved sessions" list of the dialog.
    pub session_choice: String,
    /// Name to store the current settings under.
    pub session_name: String,
    /// `ssh_config` file to import sessions from.
    pub ssh_config_path: String,
    /// Result of the last session action, shown in the dialog.
    pub session_status: String,
}

impl Default for FtpConnectState {
    fn default() -> Self {
        FtpConnectState {
            // Pre-filled and pre-ported: `localhost` on the protocol's default
            // port, so a local server can be reached without typing anything
            // beyond a user name.
            connection: SavedConnection::with_defaults("ftp"),
            save_password: false,
            status: String::new(),
            password_session: None,
            wallet_passphrase: None,
            target_side: None,
            password_rejected: false,
            session_choice: String::new(),
            session_name: String::new(),
            ssh_config_path: rc_core::sessions::expand_home("~/.ssh/config"),
            session_status: String::new(),
        }
    }
}

impl FtpConnectState {
    pub fn for_password(profile: rc_core::sessions::Session, status: String) -> Self {
        Self {
            connection: profile.to_connection(),
            session_choice: profile.name.clone(),
            session_name: profile.name.clone(),
            password_session: Some(profile),
            status,
            ..Self::default()
        }
    }

    pub fn profile_for_connect(&self) -> rc_core::sessions::Session {
        if let Some(profile) = &self.password_session {
            return profile.clone();
        }
        let name = if self.session_name.trim().is_empty() {
            self.connection.host.clone()
        } else {
            self.session_name.trim().to_string()
        };
        rc_core::sessions::Session::from_connection(name, &self.connection)
    }

    /// Keep the exact saved account and settings; only the typed password can
    /// come from the focused prompt.
    pub fn connection_for_connect(&self) -> SavedConnection {
        if let Some(profile) = &self.password_session {
            let mut connection = profile.to_connection();
            connection.password.clone_from(&self.connection.password);
            connection
        } else {
            self.connection.clone()
        }
    }

    /// True when the SSH-specific fields should be shown.
    pub fn is_ssh(&self) -> bool {
        matches!(
            self.connection
                .protocol
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "sftp" | "sftp4" | "sftp5"
        ) || self
            .connection
            .protocol
            .trim()
            .to_ascii_lowercase()
            .starts_with("sftp")
    }

    /// Validation that also covers the SSH-specific choices.
    pub fn validate(&self) -> Result<(), String> {
        if self.password_session.is_some() && self.connection.password.is_empty() {
            return Err("session.password_required".into());
        }
        if self.is_ssh() {
            if self.connection.user.trim().is_empty() {
                return Err("SFTP needs a user name".to_string());
            }
            if self
                .connection
                .auth_method
                .trim()
                .eq_ignore_ascii_case("key")
                && self.connection.key_path.trim().is_empty()
            {
                return Err("key authentication needs a key file".to_string());
            }
        }
        if self.connection.host.trim().is_empty() {
            return Err("empty host".to_string());
        }
        Ok(())
    }

    /// Move the port when the protocol changes, but only while the user has not
    /// typed a port of their own.
    pub fn set_protocol(&mut self, protocol: &str) {
        let was_default = self.connection.port_is_default();
        self.connection.protocol = protocol.to_string();
        if was_default {
            self.connection.port = SavedConnection::default_port(protocol);
        }
    }

    /// `user@host:port` summary.
    pub fn summary(&self) -> String {
        let user = if self.connection.user.is_empty() {
            "anonymous"
        } else {
            self.connection.user.as_str()
        };
        format!("{user}@{}:{}", self.connection.host, self.connection.port)
    }
}

/// Synchronise-directories dialog.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct SyncState {
    pub left: String,
    pub right: String,
    pub ignore_dates: bool,
    pub asymmetric: bool,
    pub by_content: bool,
    pub dry_run: bool,
    pub rows: Vec<SyncRow>,
}

/// One comparison row of the synchronise dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct SyncRow {
    pub name: String,
    pub left_size: Option<u64>,
    pub right_size: Option<u64>,
    pub left_time: Option<i64>,
    pub right_time: Option<i64>,
    /// Direction: `->`, `<-`, `=`, `!=`, `newer`.
    pub status: String,
}

impl SyncState {
    pub fn validate(&self) -> Result<(), String> {
        if self.left.trim().is_empty() || self.right.trim().is_empty() {
            return Err("both directories are required".to_string());
        }
        Ok(())
    }

    /// Count rows that need a copy in either direction.
    pub fn pending(&self) -> usize {
        self.rows.iter().filter(|r| r.status != "=").count()
    }
}

/// Directory history list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HistoryState {
    pub entries: Vec<HistoryRow>,
    pub selected: Option<usize>,
}

/// One row of the history list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryRow {
    pub path: String,
    pub cursor_name: Option<String>,
}

impl HistoryState {
    pub fn new(rows: Vec<HistoryRow>) -> Self {
        HistoryState {
            entries: rows,
            selected: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The mask entry used by `Ctrl+F12` (only selected files / quick filter).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MaskPromptState {
    pub mask: String,
    pub hide_non_matching: bool,
}

impl MaskPromptState {
    pub fn new(mask: impl Into<String>) -> Self {
        MaskPromptState {
            mask: mask.into(),
            hide_non_matching: false,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.mask.trim().is_empty() {
            return Err("empty mask".to_string());
        }
        rc_core::mask::MaskSet::parse(self.mask.trim()).map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Comparison of the two panels.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompareState {
    pub rows: Vec<CompareRow>,
    /// Mark entries that differ in the source panel.
    pub mark_different: bool,
}

/// One compared name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompareRow {
    pub name: String,
    /// `=`, `!=`, `<` (only left), `>` (only right), `<DIR>` markers.
    pub status: String,
    pub left_size: Option<u64>,
    pub right_size: Option<u64>,
}

impl CompareState {
    pub fn different(&self) -> usize {
        self.rows.iter().filter(|r| r.status != "=").count()
    }

    pub fn summary(&self) -> String {
        format!("{} of {} entries differ", self.different(), self.rows.len())
    }
}

/// A browsable directory tree.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TreeState {
    /// Directory the tree was built from.
    pub root: String,
    pub entries: Vec<String>,
    pub selected: Option<usize>,
    pub include_files: bool,
}

impl TreeState {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Button bar editor state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ButtonBarState {
    pub selected: Option<usize>,
    pub edit_caption: String,
    pub edit_command: String,
    pub edit_parameters: String,
    pub adding: bool,
}

impl ButtonBarState {
    pub fn new() -> Self {
        ButtonBarState::default()
    }

    /// Start editing the button at `index`.
    pub fn edit(&mut self, index: usize, button: &rc_core::config::BarButton) {
        self.selected = Some(index);
        self.adding = false;
        self.edit_caption = button.caption.clone();
        self.edit_command = button.command.clone();
        self.edit_parameters = button.parameters.clone();
    }

    /// Start adding a new button.
    pub fn start_add(&mut self) {
        self.adding = true;
        self.selected = None;
        self.edit_caption = String::new();
        self.edit_command = String::new();
        self.edit_parameters = String::new();
    }

    /// The button described by the editor fields.
    pub fn draft(&self) -> rc_core::config::BarButton {
        rc_core::config::BarButton {
            caption: self.edit_caption.trim().to_string(),
            command: self.edit_command.trim().to_string(),
            parameters: self.edit_parameters.trim().to_string(),
            separator: false,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.edit_command.trim().is_empty() {
            return Err("a button needs a command".to_string());
        }
        Ok(())
    }
}

/// Columns / view modes editor state.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewModeDialogState {
    pub name: String,
    pub kind: String,
    pub mask: String,
    pub sort_field: String,
    pub sort_reversed: bool,
    /// Column ids the mode shows (empty = keep the panel's columns).
    pub columns: Vec<String>,
    pub selected_mode: Option<usize>,
}

impl Default for ViewModeDialogState {
    fn default() -> Self {
        ViewModeDialogState {
            name: String::new(),
            kind: "full".to_string(),
            mask: "*.*".to_string(),
            sort_field: "name".to_string(),
            sort_reversed: false,
            columns: Vec::new(),
            selected_mode: None,
        }
    }
}

impl ViewModeDialogState {
    /// Build the state from an existing mode.
    pub fn from_mode(mode: &rc_core::config::ViewModeSpec, index: usize) -> Self {
        ViewModeDialogState {
            name: mode.name.clone(),
            kind: mode.kind.clone(),
            mask: mode.mask.clone(),
            sort_field: mode.sort_field.clone(),
            sort_reversed: mode.sort_reversed,
            columns: mode.columns.iter().map(|c| c.id.clone()).collect(),
            selected_mode: Some(index),
        }
    }

    /// Convert the editor fields into a validated view mode.
    pub fn to_mode(&self) -> rc_core::config::ViewModeSpec {
        rc_core::config::ViewModeSpec {
            name: self.name.trim().to_string(),
            kind: self.kind.clone(),
            columns: self
                .columns
                .iter()
                .enumerate()
                .map(|(index, id)| {
                    rc_core::config::ColumnSpec::new(
                        id.clone(),
                        if index == 0 { 0.0 } else { 90.0 },
                    )
                })
                .collect(),
            sort_field: self.sort_field.clone(),
            sort_reversed: self.sort_reversed,
            mask: if self.mask.trim().is_empty() {
                "*.*".to_string()
            } else {
                self.mask.trim().to_string()
            },
        }
    }
}

/// Split-file dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct SplitState {
    pub source: String,
    pub part_size: u64,
    pub destination: String,
    /// Number of parts reported by the last run.
    pub parts_created: usize,
}

impl SplitState {
    pub fn new(source: impl Into<String>, destination: impl Into<String>) -> Self {
        SplitState {
            source: source.into(),
            part_size: rc_core::split::DEFAULT_PART_SIZE,
            destination: destination.into(),
            parts_created: 0,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.source.trim().is_empty() {
            return Err("no file selected".to_string());
        }
        if self.part_size == 0 {
            return Err("part size must be greater than zero".to_string());
        }
        Ok(())
    }

    /// Part size in a human readable form.
    pub fn size_label(&self) -> String {
        rc_core::format::format_size_unit(self.part_size)
    }
}

/// Combine-parts dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct CombineState {
    /// The first part (`.001`) whose siblings are combined.
    pub first_part: String,
    pub destination: String,
    pub discovered: usize,
}

impl CombineState {
    pub fn new(first_part: impl Into<String>, destination: impl Into<String>) -> Self {
        CombineState {
            first_part: first_part.into(),
            destination: destination.into(),
            discovered: 0,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.first_part.trim().is_empty() {
            return Err("no part selected".to_string());
        }
        if self.destination.trim().is_empty() {
            return Err("empty destination".to_string());
        }
        Ok(())
    }
}

/// Create-checksums dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct ChecksumState {
    pub algorithm: String,
    pub file_name: String,
    pub sources: Vec<String>,
    pub base: String,
}

impl ChecksumState {
    pub fn new(sources: Vec<String>, base: impl Into<String>) -> Self {
        let algorithm = rc_core::checksum::Algorithm::Md5;
        let paths: Vec<std::path::PathBuf> = sources.iter().map(std::path::PathBuf::from).collect();
        ChecksumState {
            algorithm: algorithm.id().to_string(),
            file_name: rc_core::checksum::suggested_name(&paths, algorithm),
            sources,
            base: base.into(),
        }
    }

    pub fn parsed_algorithm(&self) -> Option<rc_core::checksum::Algorithm> {
        rc_core::checksum::Algorithm::parse(&self.algorithm)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.sources.is_empty() {
            return Err("no files selected".to_string());
        }
        if self.parsed_algorithm().is_none() {
            return Err(format!("unknown checksum algorithm {:?}", self.algorithm));
        }
        if self.file_name.trim().is_empty() {
            return Err("empty checksum file name".to_string());
        }
        Ok(())
    }
}

/// Verify-checksums dialog.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct VerifyChecksumState {
    pub checksum_file: String,
    pub base: String,
    pub checked: usize,
    pub ok: usize,
    pub failures: Vec<(String, String)>,
}

impl VerifyChecksumState {
    pub fn new(checksum_file: impl Into<String>, base: impl Into<String>) -> Self {
        VerifyChecksumState {
            checksum_file: checksum_file.into(),
            base: base.into(),
            ..Default::default()
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.checksum_file.trim().is_empty() {
            return Err("no checksum file selected".to_string());
        }
        Ok(())
    }

    pub fn summary(&self) -> String {
        if self.checked == 0 {
            "no checksums read yet".to_string()
        } else {
            format!(
                "{} ok, {} failed of {}",
                self.ok,
                self.failures.len(),
                self.checked
            )
        }
    }
}

/// Compare-two-files dialog.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct CompareFilesState {
    pub left: String,
    pub right: String,
    /// `None` = not compared yet, `Some(None)` = identical, `Some(Some(n))` = differ at n.
    pub result: Option<Option<u64>>,
}

impl CompareFilesState {
    pub fn new(left: impl Into<String>, right: impl Into<String>) -> Self {
        CompareFilesState {
            left: left.into(),
            right: right.into(),
            result: None,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.left.trim().is_empty() || self.right.trim().is_empty() {
            return Err("both files are required".to_string());
        }
        Ok(())
    }

    /// Text describing the comparison result.
    pub fn result_text(&self) -> String {
        match self.result {
            None => "not compared yet".to_string(),
            Some(None) => "the files are identical".to_string(),
            Some(Some(offset)) => format!("the files differ at byte {offset}"),
        }
    }
}

/// Duplicate finder dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct DuplicatesState {
    pub root: String,
    pub min_size: u64,
    pub algorithm: String,
    pub include_hidden: bool,
    pub groups: Vec<rc_core::dupes::DuplicateGroup>,
    pub scanned: u64,
}

impl DuplicatesState {
    pub fn new(root: impl Into<String>) -> Self {
        DuplicatesState {
            root: root.into(),
            min_size: 1,
            algorithm: rc_core::checksum::Algorithm::Md5.id().to_string(),
            include_hidden: false,
            groups: Vec::new(),
            scanned: 0,
        }
    }

    pub fn parsed_algorithm(&self) -> Option<rc_core::checksum::Algorithm> {
        rc_core::checksum::Algorithm::parse(&self.algorithm)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.root.trim().is_empty() {
            return Err("empty directory".to_string());
        }
        if self.parsed_algorithm().is_none() {
            return Err(format!("unknown checksum algorithm {:?}", self.algorithm));
        }
        Ok(())
    }

    pub fn summary(&self) -> String {
        let files: usize = self.groups.iter().map(|g| g.paths.len()).sum();
        let wasted: u64 = self.groups.iter().map(|g| g.wasted_bytes()).sum();
        format!(
            "{} group(s), {} file(s), {}",
            self.groups.len(),
            files,
            rc_core::format::format_size_unit(wasted)
        )
    }
}

/// Encode dialog state.
#[derive(Clone, Debug, PartialEq)]
pub struct EncodeState {
    pub sources: Vec<String>,
    /// `MIME`, `UUE` or `XXE`.
    pub encoding: String,
}

impl EncodeState {
    pub fn new(sources: Vec<String>) -> Self {
        EncodeState {
            sources,
            encoding: "MIME".to_string(),
        }
    }

    pub fn parsed_encoding(&self) -> Option<rc_core::encode::TextEncoding> {
        rc_core::encode::TextEncoding::parse(&self.encoding)
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.sources.is_empty() {
            return Err("no files selected".to_string());
        }
        if self.parsed_encoding().is_none() {
            return Err(format!("unknown encoding {:?}", self.encoding));
        }
        Ok(())
    }
}

/// Decode dialog state.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodeState {
    pub source: String,
    /// File name to restore; taken from the envelope when empty.
    pub target_name: String,
    pub decoded_bytes: u64,
}

impl DecodeState {
    pub fn new(source: impl Into<String>) -> Self {
        DecodeState {
            source: source.into(),
            target_name: String::new(),
            decoded_bytes: 0,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.source.trim().is_empty() {
            return Err("no file selected".to_string());
        }
        Ok(())
    }
}

/// Save-selection dialog state.
#[derive(Clone, Debug, PartialEq)]
pub struct SaveSelectionState {
    pub file_name: String,
    pub count: usize,
}

impl SaveSelectionState {
    pub fn new(count: usize) -> Self {
        SaveSelectionState {
            file_name: "selection.txt".to_string(),
            count,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.count == 0 {
            return Err("nothing is selected".to_string());
        }
        if self.file_name.trim().is_empty() {
            return Err("empty file name".to_string());
        }
        Ok(())
    }
}

/// Load-selection dialog state.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadSelectionState {
    pub file_name: String,
    pub loaded: usize,
}

impl LoadSelectionState {
    pub fn new() -> Self {
        LoadSelectionState {
            file_name: "selection.txt".to_string(),
            loaded: 0,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.file_name.trim().is_empty() {
            return Err("empty file name".to_string());
        }
        Ok(())
    }
}

impl Default for LoadSelectionState {
    fn default() -> Self {
        LoadSelectionState::new()
    }
}

/// Unlock/create dialog for the encrypted credential store.
#[derive(Clone, Debug, PartialEq)]
pub struct UnlockSecretsState {
    /// The store file already exists, so the passphrase must be entered. When the
    /// user cannot remember it, `force_create` switches to creating a new store
    /// (which discards the old secrets after an explicit confirmation).
    pub existing: bool,
    /// Create a fresh store even though an old one exists.
    pub force_create: bool,
    pub passphrase: String,
    /// Confirmation field, used when creating a new store.
    pub confirm: String,
    pub error: Option<String>,
    /// Why the form was opened (a translation key shown above the fields), so a form
    /// opened directly from a locked feature explains what it is for.
    pub reason: Option<&'static str>,
}

impl UnlockSecretsState {
    pub fn new(existing: bool) -> Self {
        UnlockSecretsState {
            existing,
            force_create: false,
            passphrase: String::new(),
            confirm: String::new(),
            error: None,
            reason: None,
        }
    }

    /// True when the dialog creates a store (missing file, or the user asked to
    /// start over because the passphrase is lost).
    pub fn is_create(&self) -> bool {
        !self.existing || self.force_create
    }

    /// Switch to creating a new store, discarding the old one.
    pub fn start_over(&mut self) {
        self.force_create = true;
        self.passphrase.clear();
        self.confirm.clear();
        self.error = None;
    }

    /// Minimum passphrase length; enforced only when creating.
    pub const MIN_LENGTH: usize = 8;

    pub fn validate(&self) -> Result<(), String> {
        if self.passphrase.is_empty() {
            return Err("the passphrase must not be empty".to_string());
        }
        if self.is_create() {
            if self.passphrase.chars().count() < Self::MIN_LENGTH {
                return Err(format!("use at least {} characters", Self::MIN_LENGTH));
            }
            if self.passphrase != self.confirm {
                return Err("the two passphrases differ".to_string());
            }
        }
        Ok(())
    }

    pub fn title(&self) -> &'static str {
        if self.is_create() {
            "dialog.secrets.create"
        } else {
            "dialog.secrets.unlock"
        }
    }
}

/// Generic confirmation action ids.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmAction {
    Quit,
    DeletePermanent,
    Overwrite,
    CloseWithTransfers,
    SaveSettings,
    DiscardEditorChanges,
    /// Leave a private conversation behind and start a clean public one.
    MakeChatPublic,
    /// Start the local inference service whose exact command the owner just reviewed (LIS.4).
    StartLocalService,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum McpSessionEnd {
    Server(String),
    RefreshCraft(super::toolchat::CraftOffer),
    ClearChat,
    Quit,
}

/// Progress of a long running operation shown in a modal dialog.
#[derive(Clone, Debug, PartialEq)]
pub struct ProgressState {
    pub title_key: String,
    pub current_file: String,
    pub bytes_done: u64,
    pub bytes_total: u64,
    pub files_done: u64,
    pub files_total: u64,
    pub cancellable: bool,
}

impl Default for ProgressState {
    fn default() -> Self {
        ProgressState {
            title_key: "status.copying".to_string(),
            current_file: String::new(),
            bytes_done: 0,
            bytes_total: 0,
            files_done: 0,
            files_total: 0,
            cancellable: true,
        }
    }
}

impl ProgressState {
    pub fn fraction(&self) -> f32 {
        if self.bytes_total == 0 {
            if self.files_total == 0 {
                0.0
            } else {
                (self.files_done as f32 / self.files_total as f32).clamp(0.0, 1.0)
            }
        } else {
            (self.bytes_done as f32 / self.bytes_total as f32).clamp(0.0, 1.0)
        }
    }

    pub fn percent(&self) -> u8 {
        (self.fraction() * 100.0).round() as u8
    }
}

/// The proxy choice edited on the Proxy page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProxyMode {
    #[default]
    System,
    Environment,
    Direct,
    Manual,
}

impl ProxyMode {
    pub fn key(self) -> &'static str {
        match self {
            Self::System => "settings.proxy.mode.system",
            Self::Environment => "settings.proxy.mode.environment",
            Self::Direct => "settings.proxy.mode.direct",
            Self::Manual => "settings.proxy.mode.manual",
        }
    }
}

/// Draft state for the Agent personality (SOUL) section of Settings > Agent.
#[derive(Clone, Debug, PartialEq)]
pub struct SoulOptionsState {
    pub loaded: bool,
    pub owner: String,
    pub agent: String,
    pub profile_id: String,
    pub name: String,
    pub values: String,
    pub personality: String,
    pub professional_role: String,
    pub status: String,
    pub status_ok: bool,
    pub compact_preview: bool,
}

impl Default for SoulOptionsState {
    fn default() -> Self {
        Self {
            loaded: false,
            owner: String::new(),
            agent: "chat".into(),
            profile_id: rc_core::agent_soul::FACTORY_SOUL_ID.into(),
            name: String::new(),
            values: String::new(),
            personality: String::new(),
            professional_role: String::new(),
            status: String::new(),
            status_ok: true,
            compact_preview: false,
        }
    }
}

impl SoulOptionsState {
    pub(crate) fn load_profile(&mut self, profile: &rc_core::agent_soul::SoulProfile) {
        self.profile_id = profile.id.clone();
        self.name = profile.name.clone();
        self.values = profile.values.clone();
        self.personality = profile.personality.clone();
        self.professional_role = profile.professional_role.clone();
    }

    /// Unsaved editor view of the current draft (for preview and cost estimation).
    pub fn draft_profile(&self) -> rc_core::agent_soul::SoulProfile {
        rc_core::agent_soul::SoulProfile {
            id: self.profile_id.clone(),
            name: self.name.clone(),
            owner: if self.profile_id == rc_core::agent_soul::FACTORY_SOUL_ID {
                None
            } else {
                Some(self.owner.clone())
            },
            values: self.values.clone(),
            personality: self.personality.clone(),
            professional_role: self.professional_role.clone(),
            created_at: 0,
            updated_at: 0,
        }
    }
}

/// Owner-facing form for scoped provider-tool grants (Milestone 2C.1).
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderToolGrantForm {
    pub permissions: std::collections::BTreeSet<rc_core::agent_tools::AgentToolPermission>,
    pub all_connections: bool,
    pub connections: std::collections::BTreeSet<String>,
    pub all_agents: bool,
    pub agents: std::collections::BTreeSet<String>,
    pub custom_agent: String,
    /// 0 = no expiry; otherwise hours (1, 24, 168).
    pub expiry_hours: u64,
    pub status: String,
    pub status_ok: bool,
}

impl Default for ProviderToolGrantForm {
    fn default() -> Self {
        Self {
            permissions: std::collections::BTreeSet::new(),
            all_connections: false,
            connections: std::collections::BTreeSet::new(),
            all_agents: false,
            agents: std::collections::BTreeSet::new(),
            custom_agent: String::new(),
            expiry_hours: 0,
            status: String::new(),
            status_ok: true,
        }
    }
}

/// Options dialog state: the settings are edited in a copy so Cancel works.
#[derive(Clone, Debug, PartialEq)]
pub struct OptionsState {
    pub tab: OptionsTab,
    /// Agent personality editor draft; loaded lazily on the Agent settings page.
    pub soul: SoulOptionsState,
    pub draft: rc_core::config::Settings,
    pub language_choice: String,
    pub shortcuts_edit: Vec<(String, String)>,
    /// Reset the user asked for and has not confirmed yet. A reset is only ever
    /// one click away from a second click that actually wipes something.
    pub pending_reset: Option<super::ResetScope>,
    /// Scopes that were already reset in this dialog, so the page can show a
    /// "done" mark instead of leaving the button looking untouched.
    pub applied_resets: Vec<super::ResetScope>,
    /// Theme being edited on the Colors page (a complete copy).
    pub theme_edit: rc_core::theme::Theme,
    /// Name the theme is saved under.
    pub theme_name: String,
    /// Result of the last theme action.
    pub theme_status: String,
    /// Result of the last model-routing action (discovery, a refused edit).
    pub routing_status: String,
    /// Cached provider-key storage status by connection id; refreshed only on explicit
    /// open/rebind/wallet/key-change events, never on every repaint.
    pub provider_key_statuses: std::collections::BTreeMap<String, super::ProviderKeyStatus>,
    pub provider_key_generation: u64,
    pub provider_key_slots: Vec<(String, String)>,
    /// Selected declarative definition in the "add from definition" picker.
    pub provider_definition_choice: String,
    /// Per-connection model identifier being typed in the manual-add row.
    pub manual_model_inputs: std::collections::BTreeMap<String, String>,
    /// Proxy selection being edited; committed into `draft.proxy` on OK.
    pub proxy_mode: ProxyMode,
    pub proxy_endpoint: String,
    pub proxy_bypass: String,
    pub proxy_status: String,
    /// GitHub connection editor; the token field is write-only and cleared after saving.
    pub github_label: String,
    pub github_api_base: String,
    pub github_repositories: String,
    pub github_token_account: String,
    pub github_token: String,
    pub github_reads: std::collections::BTreeSet<rc_core::github_connection::GitHubRead>,
    pub github_status: String,
    pub github_view: Option<rc_research::ConnectionView>,
    /// Confirmation typed by the owner before raising MCP trust.
    pub mcp_confirmation: String,
    /// Scoped provider-tool grant form (2C.1): explicit permissions, connections, agents,
    /// optional expiry and status; never widens an existing grant.
    pub provider_tool_form: ProviderToolGrantForm,
}

impl OptionsState {
    pub fn new(settings: &rc_core::config::Settings, tab: OptionsTab) -> Self {
        let mut shortcuts_edit: Vec<(String, String)> = settings
            .shortcuts
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        shortcuts_edit.sort();
        let (proxy_mode, proxy_endpoint, proxy_bypass) = match &settings.proxy {
            rc_core::network::ProxySettings::System => {
                (ProxyMode::System, String::new(), String::new())
            }
            rc_core::network::ProxySettings::Environment => {
                (ProxyMode::Environment, String::new(), String::new())
            }
            rc_core::network::ProxySettings::Direct => {
                (ProxyMode::Direct, String::new(), String::new())
            }
            rc_core::network::ProxySettings::Manual { endpoint, bypass } => {
                (ProxyMode::Manual, endpoint.to_string(), bypass.clone())
            }
        };
        let github = settings
            .agent
            .research
            .as_ref()
            .and_then(|research| research.github.as_ref());
        let github_reads = github
            .and_then(|scope| scope.reads.clone())
            .unwrap_or_else(rc_core::github_connection::all_github_reads)
            .into_iter()
            .collect();
        OptionsState {
            tab,
            soul: SoulOptionsState::default(),
            draft: settings.clone(),
            language_choice: settings.language.clone(),
            shortcuts_edit,
            pending_reset: None,
            applied_resets: Vec::new(),
            theme_edit: theme_edit(settings),
            theme_name: settings.colors.theme.clone(),
            theme_status: String::new(),
            routing_status: String::new(),
            provider_key_statuses: std::collections::BTreeMap::new(),
            provider_key_generation: u64::MAX,
            provider_key_slots: Vec::new(),
            provider_definition_choice: String::new(),
            manual_model_inputs: std::collections::BTreeMap::new(),
            proxy_mode,
            proxy_endpoint,
            proxy_bypass,
            proxy_status: String::new(),
            github_label: github
                .map(|scope| scope.label.clone())
                .unwrap_or_else(|| "GitHub".into()),
            github_api_base: github
                .and_then(|scope| scope.api_base.clone())
                .unwrap_or_default(),
            github_repositories: github
                .map(|scope| scope.repositories.join("\n"))
                .unwrap_or_default(),
            github_token_account: github
                .and_then(|scope| scope.token_account.clone())
                .unwrap_or_default(),
            github_token: String::new(),
            github_reads,
            github_status: String::new(),
            github_view: None,
            mcp_confirmation: String::new(),
            provider_tool_form: ProviderToolGrantForm::default(),
        }
    }

    /// Validate and write the edited proxy choice into the draft settings. Invalid manual
    /// endpoints never leave the old valid choice in place while pretending the new one saved.
    pub fn commit_proxy(&mut self) -> Result<(), &'static str> {
        self.draft.proxy = match self.proxy_mode {
            ProxyMode::System => rc_core::network::ProxySettings::System,
            ProxyMode::Environment => rc_core::network::ProxySettings::Environment,
            ProxyMode::Direct => rc_core::network::ProxySettings::Direct,
            ProxyMode::Manual => rc_core::network::ProxySettings::manual(
                self.proxy_endpoint.trim(),
                self.proxy_bypass.trim(),
            )
            .map_err(|_| "settings.proxy.invalid")?,
        };
        self.proxy_status.clear();
        Ok(())
    }

    /// Write the shortcut table back into the draft settings.
    pub fn commit_shortcuts(&mut self) {
        self.draft.shortcuts = self.shortcuts_edit.iter().cloned().collect();
    }
}

/// The active theme as an editable copy, without needing the model: the dialog
/// state is built from the settings alone, and the built-ins cover the names that
/// can appear there.
fn theme_edit(settings: &rc_core::config::Settings) -> rc_core::theme::Theme {
    let resolved = rc_core::theme::Resolved::builtin(&settings.colors.theme)
        .unwrap_or_else(rc_core::theme::Resolved::light);
    let base = if resolved.is_dark() { "dark" } else { "light" };
    rc_core::theme::Theme::complete(settings.colors.theme.clone(), base, &resolved)
}

/// Which viewer mode a dialog asks for (used by the open-viewer command).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewerRequest {
    Auto,
    Internal,
    External,
}

impl From<ViewerRequest> for ViewerMode {
    fn from(r: ViewerRequest) -> ViewerMode {
        match r {
            ViewerRequest::Auto => ViewerMode::Auto,
            ViewerRequest::Internal => ViewerMode::Auto,
            ViewerRequest::External => ViewerMode::Auto,
        }
    }
}

#[cfg(test)]
mod validation_tests {
    use super::*;
    use crate::model::workspacereview::{ReviewHunk, ReviewItem, WorkspaceReview};
    use rc_core::validate::{Outcome, ValidationPlan};

    fn item(copy_version: &str, hunks_taken: bool) -> ReviewItem {
        ReviewItem {
            relative: "deploy.sh".to_string(),
            original: std::path::PathBuf::from("/tmp/deploy.sh"),
            copy: std::path::PathBuf::from("/tmp/staged/deploy.sh"),
            diff: rc_core::diff::Diff::default(),
            binary: false,
            stale: false,
            approved: true,
            hunks: vec![ReviewHunk {
                index: 0,
                header: "@@ -1 @@ +1 -1".to_string(),
                lines: Vec::new(),
                taken: hunks_taken,
            }],
            syntax: rc_core::validate::Verdict::Unknown,
            blocked: None,
            original_version: Some("original".to_string()),
            copy_version: Some(copy_version.to_string()),
        }
    }

    fn review_of(item: ReviewItem) -> WorkspaceReview {
        WorkspaceReview {
            items: vec![item],
            ..WorkspaceReview::default()
        }
    }

    #[test]
    fn a_record_only_applies_to_the_candidate_it_read() {
        let record = ValidationRecord {
            version: "candidate-a".to_string(),
            outcome: Outcome::Passed {
                detail: "bash -n".to_string(),
            },
        };
        assert!(record.applies_to(&item("candidate-a", true)));
        // A different candidate: the verdict describes bytes nobody is looking at.
        assert!(!record.applies_to(&item("candidate-b", true)));
        // A partial selection assembles different bytes from the checked candidate.
        assert!(!record.applies_to(&item("candidate-a", false)));
    }

    #[test]
    fn the_review_hands_out_a_record_only_while_it_still_describes_the_selection() {
        let mut state = WorkspaceReviewState::new(review_of(item("candidate-a", true)));
        state.validation.insert(
            "deploy.sh".to_string(),
            ValidationRecord {
                version: "candidate-a".to_string(),
                outcome: Outcome::Passed {
                    detail: "bash -n".to_string(),
                },
            },
        );
        let current = state.review.items[0].clone();
        assert!(state.validation_for("deploy.sh", &current).is_some());
        // Unticking a hunk changes what would be written, so the check no longer applies.
        state.review.items[0].hunks[0].taken = false;
        let current = state.review.items[0].clone();
        assert!(state.validation_for("deploy.sh", &current).is_none());
        // A candidate with a new digest has the same effect.
        state.review.items[0].hunks[0].taken = true;
        state.review.items[0].copy_version = Some("candidate-b".to_string());
        let current = state.review.items[0].clone();
        assert!(state.validation_for("deploy.sh", &current).is_none());
    }

    #[test]
    fn a_program_check_is_offered_only_with_the_command_it_would_run() {
        let plan = ValidationPlan::External(&rc_core::validate::EXTERNAL_CHECKS[0]);
        assert!(plan.needs_approval());
        let command = plan.command_line().expect("a command is shown");
        assert!(command.starts_with(rc_core::validate::EXTERNAL_CHECKS[0].program));
        let pending = PendingValidation {
            relative: "deploy.sh".to_string(),
            plan,
        };
        assert!(pending.command().is_some());
        assert_eq!(
            pending.reason(),
            Some("reads the script without running it")
        );
        // An in-process parse starts no program and needs no second approval.
        let built_in = ValidationPlan::BuiltIn { kind: "json" };
        assert!(!built_in.needs_approval());
        assert!(built_in.command_line().is_none());
    }

    #[test]
    fn a_finished_check_is_recorded_against_the_candidate_it_read() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("settings.json");
        std::fs::write(&staged, "{\"a\": 1}").unwrap();
        let version = rc_core::transaction::hash_file(&staged).unwrap();
        let mut file_item = item(&version, true);
        file_item.copy = staged.clone();
        file_item.relative = "settings.json".to_string();
        let mut state = WorkspaceReviewState::new(review_of(file_item.clone()));
        state.job = ValidationJob::start(
            "settings.json".to_string(),
            &file_item,
            ValidationPlan::BuiltIn { kind: "json" },
            rc_core::validate::Limits::default(),
        );
        // The worker is a thread even when the check is a parse; wait for it the way the dialog
        // does, one frame at a time.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !state.validation.contains_key("settings.json") {
            state.finish_validation();
            assert!(
                std::time::Instant::now() < deadline,
                "the check must finish"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let record = state
            .validation
            .get("settings.json")
            .expect("the result is kept");
        assert_eq!(record.version, version);
        assert!(record.outcome.is_passed(), "{:?}", record.outcome);
        // A cancelled or unsupported check is never stored as a pass.
        assert!(!Outcome::Cancelled.is_passed());
        assert!(!Outcome::Unsupported { reason: "x".into() }.is_passed());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_dialog_validation_and_title() {
        let mut d = TransferDialogState::new(false, vec!["a".into()], "/tmp");
        assert!(d.validate().is_ok());
        assert_eq!(d.title_key(), "dialog.copy.title");
        d.move_it = true;
        assert_eq!(d.title_key(), "dialog.move.title");
        d.destination = "  ".to_string();
        assert!(d.validate().is_err());
        let empty = TransferDialogState::new(false, vec![], "/tmp");
        assert!(empty.validate().is_err());
        assert_eq!(d.summary(), "1 file(s)");
    }

    #[test]
    fn overwrite_dialog_reports_newer_and_size_difference() {
        let d = OverwriteDialogState {
            source: "a".into(),
            destination: "b".into(),
            source_size: 10,
            destination_size: 5,
            source_time: Some(20),
            destination_time: Some(10),
            index: 0,
            total: 1,
        };
        assert!(d.source_is_newer());
        assert!(d.size_differs());
        let older = OverwriteDialogState {
            source_time: Some(1),
            destination_time: Some(2),
            ..d.clone()
        };
        assert!(!older.source_is_newer());
        let unknown = OverwriteDialogState {
            source_time: None,
            destination_time: None,
            ..d
        };
        assert!(unknown.source_is_newer());
    }

    #[test]
    fn mkdir_validation_rejects_bad_names() {
        let mut d = MakeDirState::default();
        assert!(d.validate().is_err());
        d.name = "newdir".into();
        assert!(d.validate().is_ok());
        for bad in ["a/b", "a\\b", ".", "..", "  "] {
            d.name = bad.into();
            assert!(d.validate().is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn rename_dialog_keeps_extension_when_asked() {
        let mut d = RenameState::new("report.txt");
        assert_eq!(d.name, "report.txt");
        d.name = "summary".into();
        assert_eq!(d.effective_name(), "summary");
        d.keep_extension = true;
        assert_eq!(d.effective_name(), "summary.txt");
        d.name = "summary.md".into();
        assert_eq!(d.effective_name(), "summary.md");
        assert!(d.validate().is_ok());
        d.name = "report.txt".into();
        assert!(d.validate().is_err(), "unchanged name is rejected");
        d.name = "a/b.txt".into();
        assert!(d.validate().is_err());
    }

    #[test]
    fn search_state_defaults_and_validation() {
        let mut s = SearchState::new("/tmp");
        assert!(!s.is_content_search());
        assert!(s.validate().is_ok());
        s.name_mask = " ".into();
        assert!(s.validate().is_err());
        s.content = "needle".into();
        assert!(s.is_content_search());
        assert!(s.validate().is_ok());
        let empty = SearchState::new("");
        assert!(empty.validate().is_err());
        assert!(SearchState::new("/x").subdirs);
    }

    #[test]
    fn pack_and_unpack_validation() {
        let mut p = PackState::new(vec!["a.txt".into()], "out.zip");
        assert!(p.validate().is_ok());
        p.level = 12;
        assert!(p.validate().is_err());
        p.level = 6;
        p.sources.clear();
        assert!(p.validate().is_err());
        let mut u = UnpackState::new("a.zip", "/tmp");
        assert!(u.validate().is_ok());
        u.destination = "".into();
        assert!(u.validate().is_err());
        assert!(UnpackState::new("", "/tmp").validate().is_err());
    }

    #[test]
    fn multi_rename_preview_uses_the_counter() {
        let mut m = MultiRenameState::new(vec!["a.txt".into(), "b.txt".into()]);
        m.pattern = "file[C]".into();
        m.counter_start = 5;
        m.counter_digits = 3;
        m.refresh_preview();
        assert_eq!(m.preview.len(), 2);
        assert_eq!(m.preview[0].1, "file005.txt");
        assert_eq!(m.preview[1].1, "file006.txt");
        assert!(m.validate().is_ok());
        let mut empty = MultiRenameState::new(vec![]);
        assert!(empty.validate().is_err());
        empty.pattern = "".into();
        empty.sources = vec!["x".into()];
        assert!(empty.validate().is_err());
    }

    #[test]
    fn attributes_requires_a_change() {
        let mut a = AttributesState {
            paths: vec!["x".into()],
            ..Default::default()
        };
        assert!(a.validate().is_err());
        a.readonly = Some(true);
        assert!(a.validate().is_ok());
        a.unix_mode = Some(0o7777);
        assert!(a.validate().is_ok());
        a.unix_mode = Some(0o10000);
        assert!(a.validate().is_err());
        let no_paths = AttributesState {
            readonly: Some(true),
            ..Default::default()
        };
        assert!(no_paths.validate().is_err());
    }

    #[test]
    fn comment_state_tracks_modification() {
        let c = CommentState::new("/tmp/a", "a", "hello");
        assert!(!c.is_modified());
        let mut c2 = c.clone();
        c2.text = "changed".into();
        assert!(c2.is_modified());
    }

    #[test]
    fn password_prompt_preserves_saved_profile_and_requires_explicit_secret() {
        let mut profile = rc_core::sessions::Session::new("work", "example.test", "sftp");
        profile.user = "alice".into();
        profile.port = 2222;
        profile.remote_dir = "/data".into();
        profile.use_mlsd = false;
        let mut state = FtpConnectState::for_password(profile.clone(), "missing".into());
        assert!(state.connection.password.is_empty());
        assert!(!state.save_password);
        assert_eq!(state.password_session.as_ref(), Some(&profile));
        assert!(state.validate().is_err());
        state.connection.password = "typed-secret".into();
        assert!(state.validate().is_ok());
        assert_eq!(state.profile_for_connect(), profile);
        assert!(FtpConnectState::default().password_session.is_none());
    }

    #[test]
    fn ftp_dialog_summary_and_validation() {
        let mut f = FtpConnectState::default();
        // The defaults are complete enough to connect; only an explicitly
        // cleared host is refused.
        assert!(f.validate().is_ok());
        f.connection.host = String::new();
        assert!(f.validate().is_err());
        f.connection.host = "example.com".into();
        f.connection.port = 21;
        assert!(f.validate().is_ok());
        assert_eq!(f.summary(), "anonymous@example.com:21");
        f.connection.user = "bob".into();
        assert_eq!(f.summary(), "bob@example.com:21");
        f.connection.port = 0;
        f.connection.host = String::new();
        assert!(f.validate().is_err());
    }

    #[test]
    fn sync_state_counts_pending_rows() {
        let mut s = SyncState::default();
        assert!(s.validate().is_err());
        s.left = "/a".into();
        s.right = "/b".into();
        assert!(s.validate().is_ok());
        s.rows = vec![
            SyncRow {
                name: "a".into(),
                left_size: Some(1),
                right_size: Some(1),
                left_time: None,
                right_time: None,
                status: "=".into(),
            },
            SyncRow {
                name: "b".into(),
                left_size: Some(1),
                right_size: None,
                left_time: None,
                right_time: None,
                status: "->".into(),
            },
        ];
        assert_eq!(s.pending(), 1);
    }

    #[test]
    fn progress_percentage_math() {
        let mut p = ProgressState::default();
        assert_eq!(p.percent(), 0);
        p.bytes_total = 100;
        p.bytes_done = 50;
        assert_eq!(p.percent(), 50);
        assert!((p.fraction() - 0.5).abs() < 1e-6);
        p.bytes_total = 0;
        p.files_total = 4;
        p.files_done = 1;
        assert_eq!(p.percent(), 25);
        p.bytes_done = 999;
        assert_eq!(
            p.percent(),
            25,
            "byte progress is ignored when the total is unknown"
        );
    }

    #[test]
    fn options_state_starts_from_settings_and_commits_shortcuts() {
        let mut settings = rc_core::config::Settings::default();
        settings
            .shortcuts
            .insert("ctrl+f3".into(), "cm_SrcByName".into());
        let mut o = OptionsState::new(&settings, OptionsTab::Display);
        assert_eq!(o.language_choice, "en");
        assert_eq!(o.shortcuts_edit.len(), 1);
        o.shortcuts_edit.push(("f9".into(), "cm_Test".into()));
        o.commit_shortcuts();
        assert_eq!(o.draft.shortcuts.len(), 2);
        assert_eq!(
            o.draft.shortcuts.get("f9").map(|s| s.as_str()),
            Some("cm_Test")
        );
        assert_eq!(OptionsTab::all().len(), 18, "a new page must be counted");
        assert!(
            OptionsTab::all().contains(&OptionsTab::Wallet),
            "the wallet page is reachable"
        );
        assert!(
            OptionsTab::all().contains(&OptionsTab::Security),
            "the security page is reachable"
        );
        // Every page appears in exactly one sidebar group, and the groups cover all() in order.
        let grouped: Vec<OptionsTab> = OptionsTab::GROUPS
            .iter()
            .flat_map(|(_, tabs)| tabs.iter().copied())
            .collect();
        assert_eq!(grouped, OptionsTab::all().to_vec());
        for (key, _) in OptionsTab::GROUPS {
            assert!(key.starts_with("settings.group."));
        }
        let network = OptionsTab::GROUPS
            .iter()
            .find(|(key, _)| *key == "settings.group.network")
            .map(|(_, tabs)| *tabs)
            .expect("network and accounts are grouped together");
        for page in [
            OptionsTab::Proxy,
            OptionsTab::GitHub,
            OptionsTab::Models,
            OptionsTab::Ftp,
        ] {
            assert!(
                network.contains(&page),
                "{page:?} belongs to network and accounts"
            );
        }
        let secrets = OptionsTab::GROUPS
            .iter()
            .find(|(key, _)| *key == "settings.group.secrets")
            .map(|(_, tabs)| *tabs)
            .expect("the wallet has its own group next to security");
        assert!(secrets.contains(&OptionsTab::Wallet));
        assert!(secrets.contains(&OptionsTab::Security));
        assert!(
            OptionsTab::all().contains(&OptionsTab::Plugins),
            "the plugin manager is reachable"
        );
        assert!(
            OptionsTab::all().contains(&OptionsTab::Models),
            "the model registry is reachable"
        );
        assert!(OptionsTab::Language.key().starts_with("dialog.config."));
        // The reset page has to stay last: it is the one nobody opens by accident.
        assert_eq!(*OptionsTab::all().last().unwrap(), OptionsTab::Dangerous);
        assert!(o.pending_reset.is_none(), "a reset needs an explicit click");
    }

    #[test]
    fn the_connect_dialog_starts_on_localhost_and_keeps_a_typed_port() {
        let state = FtpConnectState::default();
        assert_eq!(state.connection.host, "localhost");
        assert_eq!(state.connection.port, 21, "FTP is pre-ported");
        assert!(
            state.validate().is_ok(),
            "the defaults are ready to connect"
        );

        // Switching to SFTP follows the default port...
        let mut ssh = FtpConnectState::default();
        ssh.set_protocol("sftp");
        assert_eq!(ssh.connection.port, 22);
        assert!(ssh.validate().is_err(), "SFTP still needs a user name");
        ssh.connection.user = "alice".into();
        assert!(ssh.validate().is_ok());

        // ...but never overwrites a port the user chose.
        let mut custom = FtpConnectState::default();
        custom.connection.port = 2121;
        custom.set_protocol("sftp");
        assert_eq!(custom.connection.port, 2121);
    }

    #[test]
    fn hotlist_state_defaults_are_empty() {
        let h = HotlistState::default();
        assert!(h.selected.is_none());
        assert!(!h.adding);
    }

    #[test]
    fn proxy_options_default_to_system_and_validate_manual_endpoints_without_echoing_credentials() {
        let settings = rc_core::config::Settings::default();
        let mut state = OptionsState::new(&settings, OptionsTab::Proxy);
        assert_eq!(state.proxy_mode, ProxyMode::System);
        state.commit_proxy().unwrap();
        assert_eq!(state.draft.proxy, rc_core::network::ProxySettings::System);

        state.proxy_mode = ProxyMode::Manual;
        state.proxy_endpoint = "http://proxy.company.test:8080".into();
        state.proxy_bypass = ".internal.test,localhost".into();
        state.commit_proxy().unwrap();
        assert_eq!(
            state.draft.proxy,
            rc_core::network::ProxySettings::manual(
                "http://proxy.company.test:8080",
                ".internal.test,localhost"
            )
            .unwrap()
        );

        state.proxy_endpoint = "http://user:topsecret@proxy.company.test:8080".into();
        assert_eq!(state.commit_proxy(), Err("settings.proxy.invalid"));
        assert!(
            !format!("{:?}", state.draft.proxy).contains("topsecret"),
            "a failed manual endpoint leaves the previous valid choice and never exposes it"
        );
        state.proxy_mode = ProxyMode::Environment;
        state.commit_proxy().unwrap();
        assert_eq!(
            state.draft.proxy,
            rc_core::network::ProxySettings::Environment
        );
        state.proxy_mode = ProxyMode::Direct;
        state.commit_proxy().unwrap();
        assert_eq!(state.draft.proxy, rc_core::network::ProxySettings::Direct);
    }
}

/// State of the transfer preview dialog. The preview itself lives in `Model.pending_transfer`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransferPreviewState {}

/// State of the interrupted-transfer resolution dialog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferUncertainState {
    pub source: TransferSource,
    pub record: TransferLifecycleRecord,
}

/// State of the context details dialog (values come from the cached indicator).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextDetailsState {}

/// State of the paged transfer history browser. Only metadata is held; message content is
/// fetched per selection through the live permission-checked lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferBrowserState {
    pub source: TransferSource,
    pub offset: usize,
    pub selected: Option<(String, u64)>,
    pub detail: Option<String>,
    pub neighbors: Vec<ProjectEntry>,
    pub error: Option<String>,
}

impl TransferBrowserState {
    pub fn new(source: TransferSource) -> Self {
        Self {
            source,
            offset: 0,
            selected: None,
            detail: None,
            neighbors: Vec::new(),
            error: None,
        }
    }
}
