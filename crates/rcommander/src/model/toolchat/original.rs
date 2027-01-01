//! The explicitly selected originals, exposed only during local analysis.

use std::collections::BTreeMap;

use super::{OfferedTool, ToolRound};
use rc_core::mcptools::{Danger, ToolDefinition, ToolTrust};
use rc_core::original_text::{
    MAX_ANALYSIS_RANGE_BYTES, MAX_ANALYSIS_SOURCE_BYTES, MAX_TEXT_BYTES, TextRead, TextTarget,
};
use rc_core::policy::Policy;
use rc_llm::StreamControl;
use rc_runtime::{ToolBroker, ToolCallRequest, ToolOutcome, ToolTransport};
use rc_viewer::{Document, DocumentError};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub(super) const SERVER: &str = rc_runtime::native::BUILTIN_SERVER;
pub(super) const TOOL: &str = "read_selected_text";

pub(in crate::model) enum DocumentRangeError {
    Changed,
    Message(String),
}

struct OriginalReadTransport {
    /// The approved set, by the path spelling the model was given. A path that is not
    /// in this map is refused: the model never gets to name a file it was not given.
    targets: BTreeMap<String, Arc<TextTarget>>,
    /// The approved sources that are documents rather than text.
    ///
    /// A PDF is not text: decoding its container and handing the model object syntax is not reading
    /// the document. They are held here so one transport can serve both vocabularies — bytes for a
    /// text file, pages for a document — without either reader being offered something it cannot
    /// honestly read.
    documents: super::document::ApprovedDocuments,
    /// Pinned originals used to check the revision of tool-facing document fragments.
    document_targets: BTreeMap<String, Arc<TextTarget>>,
    policy: Policy,
    include_source_bytes: bool,
    /// The largest single range this caller may ask for.
    ///
    /// The model-facing tool keeps the ordinary [`MAX_TEXT_BYTES`] contract, because that is one
    /// payload the owner asked to see. The application's own progressive analysis is a schedule of
    /// requests and raises the ceiling to what its budget allows — still bounded by
    /// [`MAX_ANALYSIS_RANGE_BYTES`], and still the same reader underneath.
    max_bytes: usize,
}

impl OriginalReadTransport {
    fn one(
        target: Arc<TextTarget>,
        policy: Policy,
        include_source_bytes: bool,
        max_bytes: usize,
    ) -> Self {
        let mut targets = BTreeMap::new();
        targets.insert(target.path().to_string_lossy().into_owned(), target);
        Self {
            targets,
            documents: super::document::ApprovedDocuments::default(),
            document_targets: BTreeMap::new(),
            policy,
            include_source_bytes,
            max_bytes: max_bytes.clamp(4, MAX_ANALYSIS_SOURCE_BYTES),
        }
    }

    /// One already-opened document, for the application's own page-range read.
    fn one_document(
        spelling: String,
        document: Arc<Document>,
        policy: Policy,
        max_bytes: usize,
    ) -> Self {
        Self {
            targets: BTreeMap::new(),
            documents: super::document::ApprovedDocuments::from_open(
                spelling,
                document,
                max_bytes.clamp(4, MAX_ANALYSIS_RANGE_BYTES),
            ),
            document_targets: BTreeMap::new(),
            policy,
            include_source_bytes: false,
            max_bytes: max_bytes.clamp(4, MAX_ANALYSIS_RANGE_BYTES),
        }
    }
}

impl ToolTransport for OriginalReadTransport {
    fn call(&self, server: &str, tool: &str, arguments: &Value) -> Result<Value, String> {
        let args = arguments
            .as_object()
            .ok_or("Expected an object for selected original reading.")?;
        if server == SERVER && tool == super::document::TOOL {
            let result = self.documents.call(tool, arguments)?;
            if result.get("fragment").is_some() {
                let expected = result["revision"]
                    .as_str()
                    .and_then(|revision| revision.strip_prefix("sha256:"));
                let target = args["path"]
                    .as_str()
                    .and_then(|path| self.document_targets.get(path));
                if !target.is_some_and(|target| {
                    target
                        .checkpoint_identity(&self.policy, chrono::Utc::now().timestamp(), 0)
                        .is_ok_and(|(digest, _)| Some(digest.as_str()) == expected)
                }) {
                    return Err(super::document::describe(&DocumentError::Changed));
                }
            }
            return Ok(result);
        }
        if server != SERVER || tool != TOOL {
            return Err("Only the exact selected original may be read.".into());
        }
        let target = args
            .get("path")
            .and_then(Value::as_str)
            .and_then(|path| self.targets.get(path))
            .ok_or("Only the exact selected originals may be read.")?;
        let whole = args.get("whole").and_then(Value::as_bool).unwrap_or(false);
        if args
            .keys()
            .any(|key| !matches!(key.as_str(), "path" | "offset" | "maximum_bytes" | "whole"))
            || (whole && args.contains_key("offset"))
            || (whole && args.contains_key("maximum_bytes"))
        {
            return Err("Unsupported selected-original range argument.".into());
        }
        if whole {
            let now = chrono::Utc::now().timestamp();
            let result = target.read_analysis_source(&self.policy, now)?;
            let mut response = json!({
                "path": target.path().to_str(),
                "text": result.text,
                "encoding": result.encoding,
                "truncated": result.truncated,
                "start_offset": result.start_offset,
                "next_offset": result.next_offset,
                "total_bytes": result.total_bytes,
                "eof": result.eof,
            });
            if self.include_source_bytes {
                response["source_bytes"] = json!(result.source_bytes);
            }
            return Ok(response);
        }
        let offset = match args.get("offset") {
            Some(value) => value.as_u64().ok_or("Invalid byte offset.")?,
            None => 0,
        };
        let maximum_bytes = match args.get("maximum_bytes") {
            Some(value) => value
                .as_u64()
                .and_then(|value| usize::try_from(value).ok())
                .filter(|value| (4..=self.max_bytes).contains(value))
                .ok_or("Invalid maximum byte count.")?,
            None => self.max_bytes,
        };
        let now = chrono::Utc::now().timestamp();
        let result = if self.max_bytes <= MAX_TEXT_BYTES {
            target.read_range(&self.policy, now, offset, maximum_bytes)?
        } else {
            target.read_analysis_range(&self.policy, now, offset, maximum_bytes)?
        };
        let mut response = json!({
            "path": target.path().to_str(),
            "text": result.text,
            "encoding": result.encoding,
            "truncated": result.truncated,
            "start_offset": result.start_offset,
            "next_offset": result.next_offset,
            "total_bytes": result.total_bytes,
            "eof": result.eof,
            "maximum_bytes": maximum_bytes,
        });
        if self.include_source_bytes {
            response["source_bytes"] = json!(result.source_bytes);
        }
        Ok(response)
    }
}

impl ToolRound {
    /// Replace all external tools with the local-only reader for this explicit mode.
    pub(in crate::model) fn with_original_reader(self, target: impl Into<Arc<TextTarget>>) -> Self {
        self.with_original_readers(vec![target.into()])
    }

    /// Offer every explicitly approved source. The tool still names an exact path per
    /// call, so cross-referencing a set never becomes an arbitrary path lookup: the
    /// enum is the whole vocabulary the model may mention, and the transport refuses
    /// anything outside it.
    pub(in crate::model) fn with_original_readers(self, targets: Vec<Arc<TextTarget>>) -> Self {
        self.readers(targets, true)
    }

    /// The same readers, for the application's own progressive analysis.
    ///
    /// A progressive turn never offers its tool list to the model — the pass assembles every request
    /// itself — so the only thing classifying documents here would achieve is opening (and hashing) a
    /// PDF a second time on the path the owner is waiting on. The pass opens it once and reads page
    /// ranges through the broker instead. A container is still kept away from the byte reader, so no
    /// reader is ever offered a file it cannot honestly read.
    pub(in crate::model) fn with_progressive_readers(self, targets: Vec<Arc<TextTarget>>) -> Self {
        self.readers(targets, false)
    }

    fn readers(mut self, targets: Vec<Arc<TextTarget>>, open_documents: bool) -> Self {
        // Split by what each file's own bytes are, before either reader is offered. A document must
        // never reach the byte reader: decoding a PDF's container is not reading the document, and a
        // model given object syntax will reason about the container instead of its content.
        let (document_targets, targets): (Vec<_>, Vec<_>) = targets
            .into_iter()
            .partition(|target| super::document::document_format(target.path()).is_some());
        let (documents, document_targets) = if open_documents {
            let approved: Vec<_> = document_targets
                .iter()
                .map(|target| {
                    (
                        target.path().to_string_lossy().into_owned(),
                        target.path().to_path_buf(),
                    )
                })
                .collect();
            let documents = super::document::ApprovedDocuments::classify(&approved);
            let by_path = approved
                .into_iter()
                .zip(document_targets)
                .map(|((spelling, _), target)| (spelling, target))
                .collect();
            (documents, by_path)
        } else {
            (
                super::document::ApprovedDocuments::default(),
                BTreeMap::new(),
            )
        };
        let document_tool = documents.offered();
        // Nothing this reader can honestly serve. The document tool, if there is one, is the whole
        // answer for this turn.
        if targets.is_empty() {
            self.tools = document_tool.into_iter().collect();
            self.transport = Arc::new(OriginalReadTransport {
                targets: BTreeMap::new(),
                documents,
                document_targets,
                policy: self.policy.clone(),
                include_source_bytes: false,
                max_bytes: MAX_TEXT_BYTES,
            });
            return self;
        }
        let paths: Vec<String> = targets
            .iter()
            .map(|target| target.path().to_string_lossy().into_owned())
            .collect();
        let mut by_path = BTreeMap::new();
        for target in &targets {
            by_path.insert(target.path().to_string_lossy().into_owned(), target.clone());
        }
        let description = if targets.len() == 1 {
            "Read a bounded decoded text range (4–8192 bytes maximum) of the exact selected original. Omit offset and maximum_bytes for the first 8192 bytes. Continue at next_offset until eof; offsets are bytes, not lines. EOF alone does not establish full coverage. Read-only, no copies or writes; never claim unread ranges were analyzed."
        } else {
            "Read a bounded decoded text range (4–8192 bytes maximum) of one of the exact selected originals. Name the source with `path`; offsets are bytes within that source, not lines and not the set. Continue at next_offset until eof per source. EOF alone does not establish full coverage. Read-only, no copies or writes; never claim unread ranges were analyzed."
        };
        let definition = ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "enum": paths
                    },
                    "offset": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Byte offset; omit for zero. Continue at the returned next_offset."
                    },
                    "maximum_bytes": {
                        "type": "integer",
                        "minimum": 4,
                        "maximum": MAX_TEXT_BYTES,
                        "description": "Maximum original and decoded UTF-8 bytes; omit for 8192."
                    }
                },
                "required": ["path"],
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-original-text-v2".into(),
        };
        let mut tools = vec![OfferedTool {
            offered_name: format!("{SERVER}__{TOOL}"),
            server: SERVER.into(),
            tool: TOOL.into(),
            // The user selected this original; the transport still checks the exact
            // path and read policy, and chat keeps the result local.
            trust: ToolTrust::Allow,
            danger: Some(Danger::ReadOnly),
            reaches_network: false,
            description: description.into(),
            definition,
            configuration: None,
        }];
        // A set of sources can hold a PDF and a text file. Both readers are offered, each naming
        // only its own spellings, so neither can be asked for a file it cannot honestly read.
        tools.extend(document_tool);
        self.tools = tools;
        self.transport = Arc::new(OriginalReadTransport {
            targets: by_path,
            documents,
            document_targets,
            policy: self.policy.clone(),
            include_source_bytes: false,
            max_bytes: MAX_TEXT_BYTES,
        });
        self
    }

    /// Read one range of an approved original on the application's own behalf.
    ///
    /// `max_bytes` is the caller's permitted ceiling for this read — the analysis budget's range
    /// size — and the transport refuses anything above it, so a smaller budget cannot be widened by
    /// a later request.
    pub(in crate::model) fn read_original_range(
        &self,
        target: &Arc<TextTarget>,
        offset: u64,
        maximum_bytes: usize,
        max_bytes: usize,
        connection: Option<&str>,
        control: &StreamControl,
    ) -> Result<TextRead, String> {
        let mut request = ToolCallRequest::new(
            format!(
                "analysis-{}-{}",
                std::process::id(),
                super::NEXT_TOOL_CALL.fetch_add(1, Ordering::Relaxed)
            ),
            SERVER,
            TOOL,
            json!({"path": target.path().to_str(), "offset": offset, "maximum_bytes": maximum_bytes}),
        );
        request.danger = Some(Danger::ReadOnly);
        request.trust = ToolTrust::Allow;
        request.model.clone_from(&self.model);
        request.connection_id = connection.map(str::to_string);
        let mut audit = self.audit.clone();
        // Raw bytes are only for the application checkpoint's fingerprint,
        // never part of a model-facing tool result.
        let transport =
            OriginalReadTransport::one(target.clone(), self.policy.clone(), true, max_bytes);
        match ToolBroker::new(transport).call_controlled(
            &self.policy,
            &mut audit,
            &request,
            control,
            || chrono::Utc::now().timestamp(),
            || self.admit(control),
        ) {
            ToolOutcome::Ran { result, .. } => {
                serde_json::from_value(result).map_err(|error| error.to_string())
            }
            ToolOutcome::Denied { denial, .. } => Err(denial.message),
            ToolOutcome::NeedsApproval { question, .. } => Err(question),
            ToolOutcome::Failed { error, .. } => Err(error),
        }
    }

    /// Read the complete pinned source on the application's own behalf for whole-source-first
    /// analysis. Goes through the same broker, audit, policy and pinned reader as a range; only the
    /// application's finite whole-source safety ceiling is raised.
    pub(in crate::model) fn read_original_source(
        &self,
        target: &Arc<TextTarget>,
        connection: Option<&str>,
        control: &StreamControl,
    ) -> Result<TextRead, String> {
        let mut request = ToolCallRequest::new(
            format!(
                "analysis-whole-{}-{}",
                std::process::id(),
                super::NEXT_TOOL_CALL.fetch_add(1, Ordering::Relaxed)
            ),
            SERVER,
            TOOL,
            json!({"path": target.path().to_str(), "whole": true}),
        );
        request.danger = Some(Danger::ReadOnly);
        request.trust = ToolTrust::Allow;
        request.model.clone_from(&self.model);
        request.connection_id = connection.map(str::to_string);
        let mut audit = self.audit.clone();
        let transport = OriginalReadTransport::one(
            target.clone(),
            self.policy.clone(),
            true,
            MAX_ANALYSIS_SOURCE_BYTES,
        );
        match ToolBroker::new(transport).call_controlled(
            &self.policy,
            &mut audit,
            &request,
            control,
            || chrono::Utc::now().timestamp(),
            || self.admit(control),
        ) {
            ToolOutcome::Ran { result, .. } => {
                serde_json::from_value(result).map_err(|error| error.to_string())
            }
            ToolOutcome::Denied { denial, .. } => Err(denial.message),
            ToolOutcome::NeedsApproval { question, .. } => Err(question),
            ToolOutcome::Failed { error, .. } => Err(error),
        }
    }

    /// Read the complete extracted text of an approved document on the application's own
    /// behalf for whole-source-first analysis. Uses the same broker, audit, pinned document
    /// and revision checks as a range; only the application's finite whole-source ceiling
    /// applies and no model-facing tool can request it.
    pub(in crate::model) fn read_document_whole(
        &self,
        document: &Arc<Document>,
        spelling: &str,
        connection: Option<&str>,
        control: &StreamControl,
    ) -> Result<super::document::UnitRead, DocumentRangeError> {
        let mut request = ToolCallRequest::new(
            format!(
                "analysis-document-whole-{}-{}",
                std::process::id(),
                super::NEXT_TOOL_CALL.fetch_add(1, Ordering::Relaxed)
            ),
            SERVER,
            super::document::TOOL,
            json!({"path": spelling, "whole": true}),
        );
        request.danger = Some(Danger::ReadOnly);
        request.trust = ToolTrust::Allow;
        request.model.clone_from(&self.model);
        request.connection_id = connection.map(str::to_string);
        let mut audit = self.audit.clone();
        let transport = OriginalReadTransport::one_document(
            spelling.to_owned(),
            document.clone(),
            self.policy.clone(),
            rc_core::original_text::MAX_ANALYSIS_SOURCE_BYTES,
        );
        match ToolBroker::new(transport).call_controlled(
            &self.policy,
            &mut audit,
            &request,
            control,
            || chrono::Utc::now().timestamp(),
            || self.admit(control),
        ) {
            ToolOutcome::Ran { result, .. } => {
                super::document::UnitRead::from_json(&result).map_err(DocumentRangeError::Message)
            }
            ToolOutcome::Denied { denial, .. } => Err(DocumentRangeError::Message(denial.message)),
            ToolOutcome::NeedsApproval { question, .. } => {
                Err(DocumentRangeError::Message(question))
            }
            ToolOutcome::Failed { error, .. }
                if error == super::document::describe(&DocumentError::Changed) =>
            {
                Err(DocumentRangeError::Changed)
            }
            ToolOutcome::Failed { error, .. } => Err(DocumentRangeError::Message(error)),
        }
    }

    /// Read one unit range of an approved document on the application's own behalf.
    ///
    /// The same broker, audit and policy path the byte reader uses, with the page vocabulary on the
    /// other side: a document read by the application is not a privileged operation that skips the
    /// checks a selected file goes through. `max_bytes` is the analysis room this request may use, so
    /// a schedule of page requests can carry more than the model-facing tool's single payload while
    /// still being bounded by the budget that authorised it.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::model) fn read_document_range(
        &self,
        document: &Arc<Document>,
        spelling: &str,
        first: u32,
        last: u32,
        max_bytes: usize,
        connection: Option<&str>,
        control: &StreamControl,
    ) -> Result<super::document::UnitRead, DocumentRangeError> {
        let mut request = ToolCallRequest::new(
            format!(
                "analysis-document-{}-{}",
                std::process::id(),
                super::NEXT_TOOL_CALL.fetch_add(1, Ordering::Relaxed)
            ),
            SERVER,
            super::document::TOOL,
            json!({"path": spelling, "first_unit": first, "last_unit": last}),
        );
        request.danger = Some(Danger::ReadOnly);
        request.trust = ToolTrust::Allow;
        request.model.clone_from(&self.model);
        request.connection_id = connection.map(str::to_string);
        let mut audit = self.audit.clone();
        let transport = OriginalReadTransport::one_document(
            spelling.to_owned(),
            document.clone(),
            self.policy.clone(),
            max_bytes,
        );
        match ToolBroker::new(transport).call_controlled(
            &self.policy,
            &mut audit,
            &request,
            control,
            || chrono::Utc::now().timestamp(),
            || self.admit(control),
        ) {
            ToolOutcome::Ran { result, .. } => {
                super::document::UnitRead::from_json(&result).map_err(DocumentRangeError::Message)
            }
            ToolOutcome::Denied { denial, .. } => Err(DocumentRangeError::Message(denial.message)),
            ToolOutcome::NeedsApproval { question, .. } => {
                Err(DocumentRangeError::Message(question))
            }
            // Only the local page reader can produce this failure. Recover its change error
            // from the canonical description at the broker's string-error boundary.
            ToolOutcome::Failed { error, .. }
                if error == super::document::describe(&DocumentError::Changed) =>
            {
                Err(DocumentRangeError::Changed)
            }
            ToolOutcome::Failed { error, .. } => Err(DocumentRangeError::Message(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The production offer: a selected PDF reaches the agent as a page reader, and the byte reader
    /// is not offered for it.
    ///
    /// This is the wiring the document extraction exists for. It is asserted at the level the turn
    /// actually uses — the offered tool list and the transport behind it — rather than at the
    /// extractor, because an extractor that passes its own tests but is never offered reads nothing.
    #[test]
    fn a_selected_pdf_is_offered_as_pages_and_never_as_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("report.pdf");
        std::fs::write(
            &pdf,
            super::super::document::pdf_fixture_for_tests(Some("page one text"), 2),
        )
        .unwrap();
        let text = dir.path().join("notes.txt");
        std::fs::write(&text, "plain text\n").unwrap();
        let policy = Policy::for_user_profile(None);
        let targets = vec![
            Arc::new(TextTarget::capture(&pdf, &policy, 0).unwrap()),
            Arc::new(TextTarget::capture(&text, &policy, 0).unwrap()),
        ];
        let round = round_with(&policy, targets);
        let offered: Vec<&str> = round.tools.iter().map(|tool| tool.tool.as_str()).collect();
        assert_eq!(
            offered,
            vec!["read_selected_text", "read_document_units"],
            "one reader per vocabulary"
        );
        // The byte reader names only the text file; the page reader names only the PDF.
        for tool in &round.tools {
            let schema: Value = serde_json::from_str(&tool.definition.input_schema).unwrap();
            let paths: Vec<&str> = schema["properties"]["path"]["enum"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .collect();
            match tool.tool.as_str() {
                "read_selected_text" => {
                    assert_eq!(paths, vec![text.to_string_lossy()], "{}", tool.tool);
                }
                "read_document_units" => {
                    assert_eq!(paths, vec![pdf.to_string_lossy()], "{}", tool.tool);
                }
                other => panic!("unexpected tool {other}"),
            }
        }
        let result = round.transport.call(
            SERVER,
            "read_document_units",
            &json!({"path": pdf.to_string_lossy(), "first_unit": 1}),
        );
        if super::super::document::poppler_on_path() {
            let result = result.expect("the selected PDF reads with Poppler installed");
            assert_eq!(result["units_total"], 2);
            assert_eq!(result["units"][0]["unit"], 1);
            assert!(
                result["units"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("page one text"),
                "{}",
                result["units"][0]["text"]
            );
        } else {
            let error = result.expect_err("reading the selected PDF requires Poppler");
            assert!(error.contains("viewer.gap.poppler"), "{error}");
        }
        // A PDF named through the byte reader is refused, not decoded.
        assert!(
            round
                .transport
                .call(
                    SERVER,
                    "read_selected_text",
                    &json!({"path": pdf.to_string_lossy()}),
                )
                .is_err(),
            "a document must not be readable as bytes"
        );
    }

    /// A selection that holds only a document offers only the page reader.
    #[test]
    fn a_document_only_selection_offers_no_byte_reader() {
        let dir = tempfile::tempdir().unwrap();
        let pdf = dir.path().join("only.pdf");
        std::fs::write(&pdf, super::super::document::pdf_fixture_for_tests(None, 1)).unwrap();
        let policy = Policy::for_user_profile(None);
        let targets = vec![Arc::new(TextTarget::capture(&pdf, &policy, 0).unwrap())];
        let round = round_with(&policy, targets);
        let offered: Vec<&str> = round.tools.iter().map(|tool| tool.tool.as_str()).collect();
        assert_eq!(offered, vec!["read_document_units"]);
    }

    /// A round built the way the worker builds one, for the tests that assert what is offered.
    fn round_with(policy: &Policy, targets: Vec<Arc<TextTarget>>) -> ToolRound {
        ToolRound {
            tools: Vec::new(),
            policy: policy.clone(),
            authorization_invalidated: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
                false,
            )),
            model: "fixture".into(),
            audit: super::super::AuditForward::new(std::sync::mpsc::channel().0),
            approval_timeout: std::time::Duration::from_secs(1),
            transport: std::sync::Arc::new(rc_runtime::native::NativeTools::builtin()),
            discovery: None,
            toolkit_context: None,
        }
        .with_original_readers(targets)
    }

    fn oversized_docx_round() -> (tempfile::TempDir, ToolRound, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.docx");
        let paragraph = format!("A{}konec!!", "Ž🙂ع".repeat(11_558));
        assert_eq!(paragraph.len(), 92_472);
        assert!(!paragraph.is_char_boundary(super::super::document::MAX_CALL_BYTES));
        std::fs::write(
            &path,
            super::super::document::synthetic_docx_sections(&[
                ("Introduction", "First section"),
                ("Results", &paragraph),
                ("Appendix", "Last section"),
            ]),
        )
        .unwrap();
        let copied = dir.path().join("copy.docx");
        std::fs::copy(&path, &copied).unwrap();
        let policy = Policy::for_user_profile(None);
        let targets = [&path, &copied]
            .into_iter()
            .map(|path| Arc::new(TextTarget::capture(path, &policy, 0).unwrap()))
            .collect();
        (dir, round_with(&policy, targets), paragraph)
    }

    #[test]
    fn oversized_docx_tool_continues_inside_a_section_without_losing_text() {
        let (dir, round, paragraph) = oversized_docx_round();
        let path = dir.path().join("report.docx");
        let read = |args: Value| round.transport.call(SERVER, "read_document_units", &args);
        let start = read(json!({"path": path, "first_unit": 1, "last_unit": 3}))
            .expect("a large second section must not discard the first");
        assert_eq!(start["units"].as_array().unwrap().len(), 1);
        assert_eq!(start["last_unit"], 1);
        assert_eq!(start["next_unit"], 2);

        let mut result = read(json!({"path": path, "first_unit": 2}))
            .expect("an oversized section starts with a bounded fragment");
        let revision = start["revision"].as_str().unwrap();
        assert!(revision.starts_with("sha256:"));
        let mut reconstructed = String::new();
        loop {
            assert_eq!(result["revision"], revision);
            assert_eq!(result["units_total"], 3);
            assert_eq!(result["units"], json!([]));
            assert_eq!(result["last_unit"], Value::Null);
            assert_eq!(result["eof"], false);
            let fragment = &result["fragment"];
            let text = fragment["text"].as_str().unwrap();
            let start = reconstructed.len();
            let end = start + text.len();
            assert!(!text.is_empty());
            assert!(text.len() <= super::super::document::MAX_CALL_BYTES);
            assert_eq!(result["text_bytes"], text.len());
            assert_eq!(fragment["unit"], 2);
            assert_eq!(fragment["name"], "Results");
            assert_eq!(fragment["start_byte"], start);
            assert_eq!(fragment["end_byte"], end);
            assert_eq!(fragment["total_bytes"], paragraph.len());
            assert_eq!(paragraph.get(start..end), Some(text));
            reconstructed.push_str(text);

            let cursor = &result["next_cursor"];
            if cursor.is_null() {
                assert_eq!(result["next_unit"], 3);
                assert_eq!(result["truncated"], false);
                break;
            }
            assert_eq!(result["next_unit"], Value::Null);
            assert_eq!(result["truncated"], true);
            assert_eq!(cursor["unit"], 2);
            assert_eq!(cursor["byte_offset"], end);
            result = read(json!({"path": path, "cursor": cursor})).unwrap();
        }
        assert_eq!(reconstructed, paragraph);
        let last = read(json!({"path": path, "first_unit": result["next_unit"]})).unwrap();
        assert_eq!(last["units"][0]["text"], "Last section");
        assert_eq!(last["eof"], true);
    }

    #[test]
    fn oversized_docx_tool_rejects_invalid_and_stale_cursors() {
        let (dir, round, paragraph) = oversized_docx_round();
        let path = dir.path().join("report.docx");
        let read = |args: Value| round.transport.call(SERVER, "read_document_units", &args);
        let first = read(json!({"path": path, "first_unit": 2})).unwrap();
        let cursor = &first["next_cursor"];
        for (field, invalid) in [
            ("revision", json!("stale revision")),
            ("unit", json!(0)),
            ("unit", json!(4)),
            ("byte_offset", json!(0)),
            ("byte_offset", json!(2)), // Inside Ž.
            ("byte_offset", json!(paragraph.len())),
            ("byte_offset", json!(paragraph.len() + 1)),
            ("extra", json!(true)),
        ] {
            let mut bad = cursor.clone();
            bad[field] = invalid;
            assert!(
                read(json!({"path": path, "cursor": bad})).is_err(),
                "{field}"
            );
        }
        assert!(read(json!({"path": path, "cursor": cursor, "first_unit": 1})).is_err());
        assert!(read(json!({"path": dir.path().join("other.docx"), "cursor": cursor})).is_err());
        assert!(
            read(json!({"path": dir.path().join("copy.docx"), "cursor": cursor})).is_err(),
            "even an approved byte-identical copy has its own cursor"
        );

        // Change a ZIP header byte without changing the container length or the extracted text.
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let mut replacement = std::fs::read(&path).unwrap();
        replacement[10] ^= 1;
        std::fs::write(&path, replacement).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let error = read(json!({"path": path, "cursor": cursor})).unwrap_err();
        assert!(error.contains("viewer.document.changed"), "{error}");
    }

    #[test]
    fn exact_selected_range_reports_real_coverage_and_rejects_bad_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.log");
        std::fs::write(&path, "abcdž🙂END").unwrap();
        let policy = Policy::for_user_profile(None);
        let target = TextTarget::capture(&path, &policy, 0).unwrap();
        let transport = OriginalReadTransport::one(Arc::new(target), policy, false, MAX_TEXT_BYTES);
        let first = transport
            .call(
                SERVER,
                TOOL,
                &json!({"path": path.to_str(), "maximum_bytes": 4}),
            )
            .unwrap();
        assert_eq!(first["text"], "abcd");
        assert_eq!(first["start_offset"], 0);
        assert_eq!(first["next_offset"], 4);
        assert_eq!(first["total_bytes"], 13);
        assert_eq!(first["eof"], false);
        let second = transport
            .call(
                SERVER,
                TOOL,
                &json!({"path": path.to_str(), "offset": first["next_offset"]}),
            )
            .unwrap();
        assert_eq!(second["text"], "ž🙂END");
        assert_eq!(second["start_offset"], 4);
        assert_eq!(second["next_offset"], 13);
        assert_eq!(second["eof"], true);
        let legacy = transport
            .call(SERVER, TOOL, &json!({"path": path.to_str()}))
            .unwrap();
        assert_eq!(legacy["text"], "abcdž🙂END");
        for arguments in [
            json!({"path": dir.path().join("other.log").to_str(), "offset": 4}),
            json!({"path": path.to_str(), "offset": -1}),
            json!({"path": path.to_str(), "offset": 5}),
            json!({"path": path.to_str(), "offset": 14}),
            json!({"path": path.to_str(), "offset": "4"}),
            json!({"path": path.to_str(), "maximum_bytes": 0}),
            json!({"path": path.to_str(), "maximum_bytes": MAX_TEXT_BYTES + 1}),
            json!({"path": path.to_str(), "maximum_bytes": null}),
            json!({"path": path.to_str(), "unexpected": true}),
        ] {
            assert!(transport.call(SERVER, TOOL, &arguments).is_err());
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "abcdž🙂END");
    }
}
