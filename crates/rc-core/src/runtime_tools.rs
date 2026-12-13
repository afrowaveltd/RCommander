//! Real, authorized capabilities the workload executor can drive.
//!
//! This is where the executor stops being synthetic. Every tool here uses a service the
//! application already owns — the bounded directory inventory, the guarded original-text
//! reader, the host inventory that executes nothing, and the guarded artifact placement — and
//! none of them is given a capability it was not already granted.
//!
//! Authorization is the real one: [`PolicyAuthorizer`] asks [`crate::policy`], the engine that
//! already decides every file operation in the application, and maps its verdict honestly.
//! An approval requirement stays a requirement; it never becomes an approval.

use crate::artifacts::{self, CollisionChoice};
use crate::executor::{AuthDecision, Authorizer, OperationRequest, Tool, ToolResult};
use crate::inventory::{self, Bounds, Filters};
use crate::knowledge::Privacy;
use crate::original_text::TextTarget;
use crate::policy::{Decision, DenySet, Operation, Policy, Request};
use crate::staged_output::Directory;
use std::path::{Path, PathBuf};

/// Capability names. A tool declares one; a plan asks for one.
pub const CAPABILITY_SYSTEM: &str = "runtime.system";
pub const CAPABILITY_INVENTORY: &str = "runtime.inventory";
pub const CAPABILITY_INSPECT: &str = "runtime.inspect";
pub const CAPABILITY_ARTIFACT: &str = "runtime.artifact";

/// What one tool call is asked to do, parsed from the operation input.
///
/// The input is a small `key=value` list so a plan can be written by a person, a script or a
/// model without inventing a schema. Unknown keys are ignored rather than guessed at.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Arguments {
    /// The path the operation acts on.
    pub path: Option<PathBuf>,
    /// The directory to place an artifact in.
    pub directory: Option<PathBuf>,
    /// The artifact's plain file name.
    pub name: Option<String>,
    /// The artifact body.
    pub body: Option<String>,
    /// Inventory depth.
    pub depth: Option<usize>,
    /// Inventory entry limit.
    pub entries: Option<usize>,
    /// Inventory extension filter.
    pub extensions: Vec<String>,
}

impl Arguments {
    /// Parse `key=value` pairs separated by newlines or semicolons.
    pub fn parse(input: &str) -> Self {
        let mut arguments = Arguments::default();
        for pair in input.split(['\n', ';']) {
            let Some((key, value)) = pair.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "path" => arguments.path = Some(PathBuf::from(value)),
                "directory" => arguments.directory = Some(PathBuf::from(value)),
                "name" => arguments.name = Some(value.to_string()),
                "body" => arguments.body = Some(value.to_string()),
                "depth" => arguments.depth = value.parse().ok(),
                "entries" => arguments.entries = value.parse().ok(),
                "extensions" => {
                    arguments.extensions = value
                        .split(',')
                        .map(|item| item.trim().to_ascii_lowercase())
                        .filter(|item| !item.is_empty())
                        .collect()
                }
                _ => {}
            }
        }
        arguments
    }
}

/// An authorizer backed by the application's own policy engine.
///
/// A read-only capability asks for `Operation::Read`; placing an artifact asks for
/// `Operation::Create` on the exact destination. A decision this engine refuses is refused,
/// and a decision that needs a person stays a requirement.
pub struct PolicyAuthorizer<'a> {
    policy: &'a Policy,
    now: i64,
    /// Records each decision so a caller can audit what the run was allowed to do.
    decisions: Vec<(String, AuthDecision)>,
}

impl<'a> PolicyAuthorizer<'a> {
    /// Use the given policy at `now`.
    pub fn new(policy: &'a Policy, now: i64) -> Self {
        Self {
            policy,
            now,
            decisions: Vec::new(),
        }
    }

    /// Every decision taken so far, in order.
    pub fn decisions(&self) -> &[(String, AuthDecision)] {
        &self.decisions
    }
}

/// The policy request an operation implies.
fn request_for(request: &OperationRequest) -> Option<Request> {
    let arguments = Arguments::parse(&request.input);
    let (operation, resource) = match request.capability.as_str() {
        CAPABILITY_ARTIFACT => {
            let directory = arguments.directory.clone()?;
            let name = arguments.name.clone()?;
            (Operation::Create, Some(directory.join(name)))
        }
        // The host inventory reads nothing from the filesystem.
        CAPABILITY_SYSTEM => (Operation::Read, None),
        // Every other runtime capability reads one named path, and a capability that names
        // no target cannot be authorized at all.
        _ => (Operation::Read, Some(arguments.path.clone()?)),
    };
    Some(Request {
        operation,
        resource,
        destination: None,
        origin: format!("workload:{}", request.step),
    })
}

/// Map a policy verdict to an authorization verdict, faithfully.
///
/// An approval requirement stays an approval requirement: nothing in this layer can grant
/// what the owner has not decided.
pub fn auth_decision(decision: Decision) -> AuthDecision {
    match decision {
        Decision::Allow { .. } => AuthDecision::Allowed,
        Decision::NeedsApproval { .. } => AuthDecision::NeedsApproval,
        Decision::Deny(denial) => AuthDecision::Refused(denial.message),
    }
}

impl Authorizer for PolicyAuthorizer<'_> {
    fn authorize(&mut self, request: &OperationRequest) -> AuthDecision {
        let decision = match request_for(request) {
            Some(policy_request) => auth_decision(self.policy.check(&policy_request, self.now)),
            // An operation whose target cannot even be named cannot be authorized.
            None => AuthDecision::Refused("runtime.target_missing".into()),
        };
        self.decisions
            .push((request.operation.clone(), decision.clone()));
        decision
    }
}

/// Reads the host inventory. Executes nothing: it reports what exists on the search path.
pub struct SystemTool;

impl Tool for SystemTool {
    fn capability(&self) -> &str {
        CAPABILITY_SYSTEM
    }

    fn run(&mut self, _request: &OperationRequest) -> ToolResult {
        let inventory = crate::system_info::inventory(
            &crate::system_info::SystemHost,
            crate::system_info::Platform::current(),
        );
        let summary = inventory.summary(crate::system_info::Disclosure::Local);
        let mut detail = format!(
            "{} ({}, {} bit), {} tool(s) present",
            summary.os,
            summary.family,
            summary.bits,
            summary.tally.present()
        );
        if let Some(runtime) = summary.preferred_script_runtime {
            detail.push_str(&format!(", preferred script runtime: {runtime}"));
        }
        ToolResult::observed(
            detail.clone(),
            vec![crate::workload::Evidence::new(
                "runtime.system",
                crate::workload::EvidenceKind::ToolResult,
                &detail,
            )],
        )
    }
}

/// Measures one directory within explicit bounds.
pub struct InventoryTool {
    /// The paths the policy protects, resolved once for this run. A measurement that walked through
    /// them would name what the owner denied, so the count of what it did not list travels with the
    /// report instead.
    denials: DenySet,
}

impl InventoryTool {
    pub fn new(policy: &Policy) -> Self {
        Self {
            denials: DenySet::of(policy),
        }
    }
}

impl Tool for InventoryTool {
    fn capability(&self) -> &str {
        CAPABILITY_INVENTORY
    }

    fn run(&mut self, request: &OperationRequest) -> ToolResult {
        let arguments = Arguments::parse(&request.input);
        let Some(root) = arguments.path.as_deref() else {
            return ToolResult::Failed {
                detail: "runtime.inventory needs a path".into(),
            };
        };
        let bounds = Bounds {
            max_depth: arguments.depth.unwrap_or(2).clamp(1, 8),
            max_entries: arguments.entries.unwrap_or(200).clamp(1, 5_000),
            ..Bounds::default()
        };
        let filters = Filters {
            extensions: arguments.extensions.clone(),
            exclusions: vec![".git".into(), "target".into(), "node_modules".into()],
        };
        match inventory::inventory(root, bounds, filters, &self.denials, &|| false, &mut |_| {}) {
            Ok(measured) => {
                let detail = format!(
                    "{} entries, {} readable file(s), {} byte(s), complete: {}",
                    measured.entries.len(),
                    measured.candidates().count(),
                    measured.candidate_bytes(),
                    measured.complete
                );
                let mut report = measured.report();
                // Bound what the request carries: the report is evidence, not a payload.
                if report.len() > 4_096 {
                    report.truncate(4_096);
                }
                ToolResult::observed(
                    format!("{detail}\n{report}"),
                    vec![
                        crate::workload::Evidence::new(
                            "runtime.inventory",
                            crate::workload::EvidenceKind::ToolResult,
                            &detail,
                        ),
                        crate::workload::Evidence::new(
                            "directory.measured",
                            crate::workload::EvidenceKind::IndependentTest,
                            &detail,
                        ),
                    ],
                )
            }
            Err(problem) => ToolResult::Failed { detail: problem },
        }
    }
}

/// Reads one file through the guarded original-text service.
pub struct InspectTool<'a> {
    policy: &'a Policy,
    /// What may be disclosed: a `Private` inspection keeps its excerpt out of evidence.
    privacy: Privacy,
}

impl<'a> InspectTool<'a> {
    /// Read through `policy`.
    pub fn new(policy: &'a Policy, privacy: Privacy) -> Self {
        Self { policy, privacy }
    }
}

impl Tool for InspectTool<'_> {
    fn capability(&self) -> &str {
        CAPABILITY_INSPECT
    }

    fn run(&mut self, request: &OperationRequest) -> ToolResult {
        let arguments = Arguments::parse(&request.input);
        let Some(path) = arguments.path.as_deref() else {
            return ToolResult::Failed {
                detail: "runtime.inspect needs a path".into(),
            };
        };
        let now = chrono::Local::now().timestamp();
        let target = match TextTarget::capture(path, self.policy, now) {
            Ok(target) => target,
            Err(problem) => return ToolResult::Failed { detail: problem },
        };
        let read = match target.read(self.policy, now) {
            Ok(read) => read,
            Err(problem) => return ToolResult::Failed { detail: problem },
        };
        let detail = format!(
            "{}: {} of {} bytes read ({}), encoding {}",
            path.display(),
            if read.truncated {
                read.text.len()
            } else {
                target.total_bytes() as usize
            },
            target.total_bytes(),
            if read.truncated {
                "shortened"
            } else {
                "complete"
            },
            if read.encoding.is_empty() {
                "utf-8"
            } else {
                &read.encoding
            }
        );
        // The excerpt travels in the detail only when it may be disclosed at all.
        let detail = if self.privacy.shareable() {
            format!("{detail}\n\n{}", read.text.trim_end())
        } else {
            detail
        };
        ToolResult::observed(
            detail.clone(),
            vec![crate::workload::Evidence::new(
                "file.inspected",
                crate::workload::EvidenceKind::ToolResult,
                read.text.chars().take(200).collect::<String>(),
            )],
        )
    }
}

/// Places one reviewed artifact through the guarded, no-replace placement.
///
/// It never replaces an existing file: a collision is reported so the owner can decide, which
/// is the same rule the chat's document creation follows.
pub struct ArtifactTool;

impl Tool for ArtifactTool {
    fn capability(&self) -> &str {
        CAPABILITY_ARTIFACT
    }

    fn run(&mut self, request: &OperationRequest) -> ToolResult {
        let arguments = Arguments::parse(&request.input);
        let (Some(directory), Some(name), Some(body)) = (
            arguments.directory.clone(),
            arguments.name.clone(),
            arguments.body.clone(),
        ) else {
            return ToolResult::Failed {
                detail: "runtime.artifact needs directory, name and body".into(),
            };
        };
        let guarded = match Directory::open_diagnosed(&directory) {
            Ok(guarded) => guarded,
            Err(problem) => {
                return ToolResult::Failed {
                    detail: format!("{}: {}", problem.key(), directory.display()),
                };
            }
        };
        match artifacts::create_in(
            &guarded,
            &name,
            body.as_bytes(),
            &CollisionChoice::Skip,
            // The executor's authorizer already obtained the create permission.
            |_| Ok(()),
        ) {
            Ok(created) => {
                let fingerprint = crate::checksum::hash_bytes(
                    body.as_bytes(),
                    crate::checksum::Algorithm::Sha256,
                );
                ToolResult::Done {
                    detail: format!("wrote {}", created.display()),
                    evidence: vec![crate::workload::Evidence::new(
                        "artifact.created",
                        crate::workload::EvidenceKind::ArtifactFingerprint,
                        fingerprint,
                    )],
                    changed: vec![crate::workload::ChangedArtifact {
                        reference: created.display().to_string(),
                        fingerprint: Some(crate::checksum::hash_bytes(
                            body.as_bytes(),
                            crate::checksum::Algorithm::Sha256,
                        )),
                        // A reviewed artifact is new, so there is nothing to restore.
                        recovery: None,
                    }],
                    limitations: Vec::new(),
                    spent: None,
                }
            }
            Err(problem) => ToolResult::Failed {
                detail: problem.to_string(),
            },
        }
    }
}

/// True when `path` is inside an authorized root.
pub fn within_roots(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| path.starts_with(root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn private_dir() -> tempfile::TempDir {
        let builder = tempfile::Builder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::PermissionsExt;
            let mut builder = builder;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
            builder
        };
        builder.tempdir().unwrap()
    }

    #[test]
    fn arguments_parse_the_documented_keys_and_ignore_the_rest() {
        let arguments =
            Arguments::parse("path=/tmp/a.txt;depth=3;extensions=rs, MD\nname=out.md\nnonsense=1");
        assert_eq!(arguments.path.as_deref(), Some(Path::new("/tmp/a.txt")));
        assert_eq!(arguments.depth, Some(3));
        assert_eq!(arguments.extensions, ["rs", "md"]);
        assert_eq!(arguments.name.as_deref(), Some("out.md"));
    }

    #[test]
    fn the_policy_authorizer_allows_reads_under_a_read_grant() {
        let dir = private_dir();
        let policy = Policy::for_user_profile(None);
        let mut authorizer = PolicyAuthorizer::new(&policy, 1_796_000_000);
        let request = OperationRequest {
            step: "s".into(),
            operation: "o".into(),
            intent: "read".into(),
            capability: CAPABILITY_INSPECT.into(),
            input: format!("path={}", dir.path().join("a.txt").display()),
        };
        assert_eq!(authorizer.authorize(&request), AuthDecision::Allowed);
        assert_eq!(authorizer.decisions().len(), 1);
    }

    #[test]
    fn a_create_the_policy_does_not_grant_is_refused_and_an_approval_stays_a_question() {
        // The restrictive profile grants no write at all, so this is a refusal.
        let policy = Policy::restrictive();
        let mut authorizer = PolicyAuthorizer::new(&policy, 1_796_000_000);
        let request = OperationRequest {
            step: "s".into(),
            operation: "o".into(),
            capability: CAPABILITY_ARTIFACT.into(),
            intent: "write".into(),
            input: "directory=/tmp/out;name=a.md;body=hi".into(),
        };
        assert!(
            matches!(authorizer.authorize(&request), AuthDecision::Refused(_)),
            "an ungranted create is refused, not silently allowed"
        );
        // And the mapping never turns an approval requirement into permission.
        assert_eq!(
            auth_decision(Decision::NeedsApproval {
                reason: "the owner must decide".into()
            }),
            AuthDecision::NeedsApproval
        );
    }

    #[test]
    fn an_operation_with_no_named_target_is_refused() {
        let policy = Policy::for_user_profile(None);
        let mut authorizer = PolicyAuthorizer::new(&policy, 1_796_000_000);
        let request = OperationRequest {
            step: "s".into(),
            operation: "o".into(),
            intent: "read".into(),
            capability: CAPABILITY_INSPECT.into(),
            input: String::new(),
        };
        assert!(matches!(
            authorizer.authorize(&request),
            AuthDecision::Refused(_)
        ));
    }

    #[test]
    fn the_system_tool_reports_what_it_found_without_running_anything() {
        let result = SystemTool.run(&OperationRequest {
            step: "s".into(),
            operation: "o".into(),
            intent: "look".into(),
            capability: CAPABILITY_SYSTEM.into(),
            input: String::new(),
        });
        match result {
            ToolResult::Done {
                detail, evidence, ..
            } => {
                assert!(detail.contains("bit"), "{detail}");
                assert_eq!(evidence.len(), 1);
                assert_eq!(evidence[0].criterion, "runtime.system");
            }
            other => panic!("expected a report, got {other:?}"),
        }
    }

    #[test]
    fn the_inventory_tool_measures_a_directory_within_its_bounds() {
        let dir = private_dir();
        std::fs::write(dir.path().join("a.txt"), b"alpha").unwrap();
        std::fs::create_dir_all(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/b.txt"), b"beta").unwrap();
        let result = InventoryTool::new(&Policy::default()).run(&OperationRequest {
            step: "s".into(),
            operation: "o".into(),
            intent: "measure".into(),
            capability: CAPABILITY_INVENTORY.into(),
            input: format!("path={};depth=2;extensions=txt", dir.path().display()),
        });
        match result {
            ToolResult::Done {
                detail, evidence, ..
            } => {
                assert!(detail.contains("complete: true"), "{detail}");
                assert!(detail.contains("a.txt"), "{detail}");
                assert!(
                    evidence
                        .iter()
                        .any(|item| item.criterion == "directory.measured")
                );
            }
            other => panic!("expected a measurement, got {other:?}"),
        }
    }

    #[test]
    fn the_inventory_tool_leaves_out_a_denied_folder_and_says_how_many_it_skipped() {
        // The workload's measurement is a model-facing report: it must say that something was not
        // listed, and must not say what.
        let dir = private_dir();
        std::fs::write(dir.path().join("a.txt"), b"alpha").unwrap();
        std::fs::create_dir_all(dir.path().join("secrets")).unwrap();
        std::fs::write(dir.path().join("secrets/key.pem"), b"PRIVATE").unwrap();

        let mut policy = Policy::for_user_profile(None);
        policy.deny_paths.push(dir.path().join("secrets"));
        let request = OperationRequest {
            step: "s".into(),
            operation: "o".into(),
            intent: "measure".into(),
            capability: CAPABILITY_INVENTORY.into(),
            input: format!("path={};depth=2", dir.path().display()),
        };
        let ToolResult::Done { detail, .. } = InventoryTool::new(&policy).run(&request) else {
            panic!("expected a measurement");
        };
        assert!(detail.contains("a.txt"), "{detail}");
        assert!(detail.contains("Not listed: 1 path(s)"), "{detail}");
        assert!(!detail.contains("secrets"), "{detail}");
        assert!(!detail.contains("key.pem"), "{detail}");

        // Without the policy's deny list the same folder is measured, so the policy is what stopped it.
        let ToolResult::Done { detail, .. } =
            InventoryTool::new(&Policy::for_user_profile(None)).run(&request)
        else {
            panic!("expected a measurement");
        };
        assert!(detail.contains("key.pem"), "{detail}");
    }

    #[test]
    fn the_inspect_tool_reads_through_the_guarded_reader_and_respects_privacy() {
        let dir = private_dir();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, b"the quick brown fox").unwrap();
        let policy = Policy::for_user_profile(None);
        let request = OperationRequest {
            step: "s".into(),
            operation: "o".into(),
            intent: "read".into(),
            capability: CAPABILITY_INSPECT.into(),
            input: format!("path={}", path.display()),
        };
        // A private inspection reports the sizes but not the text.
        let private = InspectTool::new(&policy, Privacy::Private).run(&request);
        let ToolResult::Done { detail, .. } = private else {
            panic!("expected a read");
        };
        assert!(detail.contains("of 19 bytes"), "{detail}");
        assert!(!detail.contains("quick brown"), "private: {detail}");
        // A public one may carry the excerpt.
        let public = InspectTool::new(&policy, Privacy::Public).run(&request);
        let ToolResult::Done { detail, .. } = public else {
            panic!("expected a read");
        };
        assert!(detail.contains("quick brown"), "{detail}");
    }

    #[test]
    fn the_inspect_tool_is_refused_for_a_denied_path() {
        let dir = private_dir();
        let path = dir.path().join("a.txt");
        std::fs::write(&path, b"secret").unwrap();
        let mut policy = Policy::for_user_profile(None);
        policy.deny_paths.push(dir.path().to_path_buf());
        let result = InspectTool::new(&policy, Privacy::Public).run(&OperationRequest {
            step: "s".into(),
            operation: "o".into(),
            intent: "read".into(),
            capability: CAPABILITY_INSPECT.into(),
            input: format!("path={}", path.display()),
        });
        assert!(matches!(result, ToolResult::Failed { .. }), "{result:?}");
    }

    #[test]
    fn the_artifact_tool_creates_one_file_and_never_replaces_one() {
        let dir = private_dir();
        let request = |body: &str| OperationRequest {
            step: "s".into(),
            operation: "o".into(),
            intent: "write".into(),
            capability: CAPABILITY_ARTIFACT.into(),
            input: format!(
                "directory={};name=report.md;body={body}",
                dir.path().display()
            ),
        };
        let first = ArtifactTool.run(&request("first body"));
        let ToolResult::Done {
            detail,
            evidence,
            changed,
            ..
        } = first
        else {
            panic!("expected a creation");
        };
        assert!(detail.contains("report.md"), "{detail}");
        assert_eq!(evidence[0].criterion, "artifact.created");
        assert_eq!(changed.len(), 1);
        assert!(changed[0].fingerprint.is_some());
        // A second attempt at the same name is refused, not overwritten.
        let second = ArtifactTool.run(&request("second body"));
        assert!(matches!(second, ToolResult::Failed { .. }), "{second:?}");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("report.md")).unwrap(),
            "first body"
        );
    }

    #[test]
    fn roots_decide_containment() {
        let root = PathBuf::from("/work");
        assert!(within_roots(
            Path::new("/work/a/b"),
            std::slice::from_ref(&root)
        ));
        assert!(!within_roots(Path::new("/elsewhere/a"), &[root]));
    }
}
