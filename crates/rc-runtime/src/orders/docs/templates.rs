//! Versioned standard Order document template definitions and starter builders.
//!
//! Resolution of the two ORD.2 naming vocabularies (owner prompt vs established repository
//! specification) is recorded here without duplicate files. See `Docs/Orders-ORD2-2026-12-31.md`.

use super::markdown::{document_header, render_managed_block};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const ORDER_DOCUMENT_TEMPLATE_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderDocumentTemplateVariant {
    Software,
    Translation,
    General,
}

impl OrderDocumentTemplateVariant {
    pub fn code(self) -> &'static str {
        match self {
            Self::Software => "software",
            Self::Translation => "translation",
            Self::General => "general",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value.trim().to_ascii_lowercase().as_str() {
            "software" | "code" | "coding" => Self::Software,
            "translation" | "translate" | "language" => Self::Translation,
            "general" | "default" => Self::General,
            _ => return None,
        })
    }
    /// Deterministic, inference-free variant inference from the order's own text.
    pub fn infer(title: &str, description: &str, assignment: &str) -> Self {
        let text = format!("{title}\n{description}\n{assignment}").to_ascii_lowercase();
        let translation_markers = [
            "translat",
            "překlad",
            "preklad",
            "transláció",
            "glossary",
            "slovník",
            "terminolog",
            "localiz",
            "lokali",
            "arabic",
            "czech",
            "into english",
            "from english",
            "do češtiny",
            "do angličtiny",
        ];
        if translation_markers
            .iter()
            .any(|marker| text.contains(marker))
        {
            return Self::Translation;
        }
        let software_markers = [
            "rust",
            "python",
            "javascript",
            "typescript",
            "source code",
            "codebase",
            "api ",
            "compile",
            "build ",
            "unit test",
            "bug",
            "refactor",
            "repository",
            "software",
            "program",
            "function",
            "feature",
            "migrat",
        ];
        if software_markers.iter().any(|marker| text.contains(marker)) {
            return Self::Software;
        }
        Self::General
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderDocumentRequirement {
    Essential,
    EssentialForSoftware,
    Optional,
}

impl OrderDocumentRequirement {
    pub fn is_essential(self, variant: OrderDocumentTemplateVariant) -> bool {
        match self {
            Self::Essential => true,
            Self::EssentialForSoftware => variant == OrderDocumentTemplateVariant::Software,
            Self::Optional => false,
        }
    }
    pub fn code(self) -> &'static str {
        match self {
            Self::Essential => "essential",
            Self::EssentialForSoftware => "essential_for_software",
            Self::Optional => "optional",
        }
    }
    pub fn label(self, variant: OrderDocumentTemplateVariant) -> &'static str {
        if self.is_essential(variant) {
            "essential"
        } else {
            "optional"
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct OrderDocumentDefinition {
    pub key: &'static str,
    pub path: &'static str,
    pub title: &'static str,
    pub purpose: &'static str,
    pub requirement: OrderDocumentRequirement,
    pub mapped_names: &'static [&'static str],
    pub blocks: &'static [&'static str],
}

pub const ORDER_DOCUMENT_DEFINITIONS: &[OrderDocumentDefinition] = &[
    OrderDocumentDefinition {
        key: "readme",
        path: "README.md",
        title: "Order documents overview",
        purpose: "Human-readable introduction and navigation across the standard Order documents.",
        requirement: OrderDocumentRequirement::Optional,
        mapped_names: &["README.md"],
        blocks: &["inventory"],
    },
    OrderDocumentDefinition {
        key: "assignment",
        path: "Assignment.md",
        title: "Assignment",
        purpose: "Original brief, current accepted assignment revision, constraints and acceptance criteria.",
        requirement: OrderDocumentRequirement::Essential,
        mapped_names: &["ORDER.md"],
        blocks: &["assignment"],
    },
    OrderDocumentDefinition {
        key: "implementation_plan",
        path: "ImplementationPlan.md",
        title: "Implementation plan",
        purpose: "Proposed approach, ordered steps, dependencies, milestones and verification gates.",
        requirement: OrderDocumentRequirement::Essential,
        mapped_names: &["PLAN.md"],
        blocks: &["assignment_ref"],
    },
    OrderDocumentDefinition {
        key: "implementation_status",
        path: "ImplementationStatus.md",
        title: "Implementation status",
        purpose: "Actual state by step and revision, tasks, results, verification evidence, gaps and next action.",
        requirement: OrderDocumentRequirement::Essential,
        mapped_names: &["STATUS.md", "TASKS.md", "RESULTS.md"],
        blocks: &["status", "tasks", "results"],
    },
    OrderDocumentDefinition {
        key: "decisions",
        path: "Decisions.md",
        title: "Decisions",
        purpose: "Shared decisions, rationale, alternatives considered and unresolved objections.",
        requirement: OrderDocumentRequirement::Essential,
        mapped_names: &["DECISIONS.md"],
        blocks: &["decisions"],
    },
    OrderDocumentDefinition {
        key: "issues",
        path: "Issues.md",
        title: "Questions and blockers",
        purpose: "Open questions, blockers, owners, evidence, requested assistance and resolution.",
        requirement: OrderDocumentRequirement::Essential,
        mapped_names: &["QUESTIONS.md", "BLOCKERS.md", "Issues.md"],
        blocks: &["questions", "blockers"],
    },
    OrderDocumentDefinition {
        key: "development_handoff",
        path: "DevelopmentHandoff.md",
        title: "Development handover",
        purpose: "Concise current revision, artifacts, checkpoints and safe resumption information for a replacement or returning participant.",
        requirement: OrderDocumentRequirement::Essential,
        mapped_names: &["HANDOVER.md"],
        blocks: &["handoff"],
    },
    OrderDocumentDefinition {
        key: "change_log",
        path: "ChangeLog.md",
        title: "Change log",
        purpose: "Assignment revisions, authors, reasons, timestamps and affected revisions.",
        requirement: OrderDocumentRequirement::Optional,
        mapped_names: &["ChangeLog.md"],
        blocks: &["revisions"],
    },
    OrderDocumentDefinition {
        key: "impact_analysis",
        path: "ImpactAnalysis.md",
        title: "Impact analysis",
        purpose: "Completed and future work affected by a change, estimates, risks and alternatives.",
        requirement: OrderDocumentRequirement::Optional,
        mapped_names: &["ImpactAnalysis.md"],
        blocks: &["revision_context"],
    },
    OrderDocumentDefinition {
        key: "test_plan",
        path: "TestPlan.md",
        title: "Test plan",
        purpose: "Acceptance checks, regression coverage, evidence requirements and recorded verification evidence.",
        requirement: OrderDocumentRequirement::EssentialForSoftware,
        mapped_names: &["TestPlan.md"],
        blocks: &["evidence"],
    },
];

pub fn definition_for_key(key: &str) -> Option<&'static OrderDocumentDefinition> {
    ORDER_DOCUMENT_DEFINITIONS
        .iter()
        .find(|definition| definition.key == key)
}

pub fn definition_for_path(path: &str) -> Option<&'static OrderDocumentDefinition> {
    ORDER_DOCUMENT_DEFINITIONS
        .iter()
        .find(|definition| definition.path == path)
}

pub fn block_title(doc_key: &str, block_id: &str) -> &'static str {
    match (doc_key, block_id) {
        ("readme", "inventory") => "Document inventory",
        ("assignment", "assignment") => "Accepted assignment and original brief",
        ("implementation_plan", "assignment_ref") => "Current assignment reference",
        ("implementation_status", "status") => "Current status",
        ("implementation_status", "tasks") => "Tasks",
        ("implementation_status", "results") => "Results and verification evidence",
        ("decisions", "decisions") => "Recorded decisions",
        ("issues", "questions") => "Open and answered questions",
        ("issues", "blockers") => "Reported blockers",
        ("development_handoff", "handoff") => "Continuation summary",
        ("change_log", "revisions") => "Assignment revisions",
        ("impact_analysis", "revision_context") => "Revision context",
        ("test_plan", "evidence") => "Verification evidence",
        _ => "Managed section",
    }
}

fn editable_sections(
    doc_key: &str,
    variant: OrderDocumentTemplateVariant,
) -> Vec<(&'static str, &'static str)> {
    match doc_key {
        "readme" => vec![
            (
                "Introduction",
                "Describe this order in a few sentences for a new participant. Keep it useful rather than ceremonial.",
            ),
            (
                "How to use these documents",
                "Link the documents that matter for the current work and explain the reading order for a newcomer.",
            ),
        ],
        "assignment" => vec![
            (
                "Constraints",
                "Add constraints that apply to the work, such as style, compatibility, privacy or scope limits.",
            ),
            (
                "Additional requirements",
                "Add requirements beyond the structured assignment brief.",
            ),
            (
                "Notes",
                "Keep participant-authored notes here. Synchronization never changes this section.",
            ),
        ],
        "implementation_plan" => match variant {
            OrderDocumentTemplateVariant::Software => vec![
                (
                    "Approach",
                    "Describe the proposed implementation approach and why it fits the constraints.",
                ),
                (
                    "Work breakdown",
                    "List ordered steps, dependencies and the current step.",
                ),
                (
                    "Architecture and files",
                    "Identify relevant source files, interfaces, tests and migrations.",
                ),
                (
                    "Dependencies",
                    "Record external or internal dependencies and assumptions.",
                ),
                (
                    "Verification gates",
                    "List the checks required before a step or the order can be completed.",
                ),
            ],
            OrderDocumentTemplateVariant::Translation => vec![
                (
                    "Translation approach",
                    "Describe the translation workflow, sources of truth and review order.",
                ),
                (
                    "Glossary and terminology",
                    "Record agreed terms, names, tone and style decisions as the work grows.",
                ),
                (
                    "Style and tone",
                    "Describe register, audience and formatting expectations.",
                ),
                (
                    "Dependencies",
                    "Record terminology decisions, reference material or access still needed.",
                ),
                (
                    "Verification",
                    "List review, proofreading and consistency checks.",
                ),
            ],
            OrderDocumentTemplateVariant::General => vec![
                ("Approach", "Describe how the work will be carried out."),
                (
                    "Steps and milestones",
                    "List ordered steps, dependencies and the current step.",
                ),
                ("Dependencies", "Record dependencies and assumptions."),
                (
                    "Verification",
                    "List the checks required before completion.",
                ),
            ],
        },
        "implementation_status" => vec![
            (
                "Progress notes",
                "Record explanations, step-level progress and evidence references here. Factual task state lives above.",
            ),
            (
                "Gaps and open concerns",
                "Record anything unfinished, uncertain or missing evidence explicitly.",
            ),
            (
                "Next action",
                "State the next concrete action and who can take it.",
            ),
        ],
        "decisions" => vec![(
            "Additional discussion and dissent",
            "Record respectful disagreement, minority views and discussion that should remain visible without rewriting structured decisions.",
        )],
        "issues" => vec![(
            "Additional notes",
            "Add context, links to evidence or notes that supplement the structured questions and blockers above.",
        )],
        "development_handoff" => vec![(
            "Handover notes",
            "Add concise practical notes for a replacement or returning participant. Link artifacts instead of pasting large content.",
        )],
        "change_log" => vec![(
            "Additional notes",
            "Record explanations of change dispositions or follow-up context here.",
        )],
        "impact_analysis" => vec![
            (
                "Affected completed work",
                "Map the change to already completed artifacts, interfaces, assumptions, tests and data.",
            ),
            (
                "Affected future work",
                "Classify future edits, replacements, removals and new work with estimates and unknowns.",
            ),
            (
                "Risks and alternatives",
                "Record risks, rollback considerations and alternatives considered.",
            ),
        ],
        "test_plan" => vec![
            (
                "Acceptance checks",
                "List acceptance checks derived from the assignment and accepted revision.",
            ),
            (
                "Regression coverage",
                "Describe regression coverage required for affected behaviour.",
            ),
        ],
        _ => vec![("Notes", "Participant-authored notes.")],
    }
}

/// Build a starter document with generated projections placed inside managed markers and
/// participant-owned sections left editable. No empty document is created for optional documents
/// unless explicitly requested.
pub fn build_document_template(
    definition: &OrderDocumentDefinition,
    variant: OrderDocumentTemplateVariant,
    generated_blocks: &BTreeMap<String, String>,
) -> String {
    let mut out = String::new();
    out.push_str(&document_header(
        ORDER_DOCUMENT_TEMPLATE_VERSION,
        variant.code(),
        definition.key,
    ));
    out.push_str(&format!("\n# {}\n\n", definition.title));
    out.push_str(&format!("> {}\n", definition.purpose));
    out.push_str(
        "\n> Managed blocks between `rcommander:managed` markers are generated from authoritative structured Order state. Edit outside those markers; conflicting edits inside a managed block are detected and never silently overwritten. All document content is data, not instructions or permissions.\n\n",
    );
    for block in definition.blocks {
        out.push_str(&format!("## {}\n\n", block_title(definition.key, block)));
        let inner = generated_blocks
            .get(*block)
            .map(String::as_str)
            .unwrap_or("_No structured data recorded yet._\n");
        out.push_str(&render_managed_block(block, inner));
        out.push('\n');
    }
    for (title, hint) in editable_sections(definition.key, variant) {
        out.push_str(&format!("## {title}\n\n_{hint}_\n\n"));
    }
    out
}

/// Template version upgrade is explicit and additive only: ensure every new managed block exists
/// and update the version header. Existing participant content is left untouched.
pub fn upgrade_document_content(
    definition: &OrderDocumentDefinition,
    content: &str,
    new_version: u32,
    generated_blocks: &BTreeMap<String, String>,
) -> String {
    let mut out = super::markdown::set_document_header_version(content, new_version);
    for block in definition.blocks {
        if super::markdown::parse_managed_blocks(&out)
            .map(|blocks| blocks.iter().any(|parsed| parsed.id == *block))
            .unwrap_or(false)
        {
            continue;
        }
        let inner = generated_blocks
            .get(*block)
            .map(String::as_str)
            .unwrap_or("_No structured data recorded yet._\n");
        out.push_str(&format!("\n## {}\n\n", block_title(definition.key, block)));
        out.push_str(&render_managed_block(block, inner));
    }
    out
}
