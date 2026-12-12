//! Two small tools that make the rest of the catalogue reachable without carrying it.
//!
//! A model given every tool's full argument schema pays for all of them in every request, and an
//! installation with more tools than the offered list can hold simply cannot reach the ones past
//! the end. These two built-in tools are the way out of both: [`SearchCapabilities`] answers with
//! short candidates, and [`DescribeCapability`] returns one exact definition — and, when the
//! catalogue allows it, tells the host that this definition may now be bound into the next round.
//!
//! Neither is a permission. A discovered tool still goes through the ordinary policy and broker
//! for every call, its danger is still the catalogue's estimate, and a tool the owner denied is
//! not described as usable. Binding is not performed here: this module only *says* which exact
//! revision may be bound, and the tool loop re-asks the index before it offers anything.

use super::NativeTool;
use rc_core::capabilities::acquisition::CapabilityGoal;
use rc_core::capabilities::{
    BindError, CapabilityIndex, CapabilityQuery, MAX_PAGE, Readiness, SearchError,
};
use rc_core::mcptools::ToolDefinition;
use serde_json::{Value, json};
use std::sync::Arc;

/// The tool that searches the catalogue.
pub const SEARCH_TOOL: &str = "find_capabilities";

/// The tool that returns one exact definition.
pub const DESCRIBE_TOOL: &str = "describe_capability";

/// Search the catalogue for a tool.
pub struct SearchCapabilities {
    index: Arc<CapabilityIndex>,
}

impl SearchCapabilities {
    pub fn new(index: Arc<CapabilityIndex>) -> SearchCapabilities {
        SearchCapabilities { index }
    }
}

impl NativeTool for SearchCapabilities {
    fn name(&self) -> &'static str {
        SEARCH_TOOL
    }

    fn description(&self) -> &'static str {
        concat!(
            "Find a tool this application can use, by what it does. Returns short candidates ",
            "with an exact identity each. Follow with describe_capability to get its arguments ",
            "and make it callable. Searching runs nothing and reveals no file contents. ",
            "Filters: category, limit (1-20), and cursor for the next page. ",
            "If you lack PDF OCR, pass only goal='pdf.ocr' for a manual option. ",
            "A release reference supplies no callable tool or permission."
        )
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "goal": {
                        "type": "string",
                        "enum": [CapabilityGoal::PDF_OCR_KEY],
                        "description": "Manual options for a missing capability. Use by itself after looking for a usable tool."
                    },
                    "query": {
                        "type": "string",
                        "description": "What the tool should do, in ordinary words. Omit to browse."
                    },
                    "category": {
                        "type": "string",
                        "description": "Keep only tools of this family, for example filesystem or images."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_PAGE,
                        "description": "How many candidates to return. Defaults to 8."
                    },
                    "cursor": {
                        "type": "string",
                        "description": "The next value of a previous search, to continue it."
                    }
                },
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-find-capabilities-v2".into(),
        }
    }

    fn call(&self, arguments: &Value) -> Result<Value, String> {
        let object = arguments
            .as_object()
            .ok_or("Expected an object for find_capabilities.")?;
        if let Some(key) = object.get("goal") {
            if object.len() != 1 {
                return Err("Use “goal” by itself for a manual acquisition option.".into());
            }
            let goal = key
                .as_str()
                .and_then(CapabilityGoal::from_key)
                .ok_or("Unknown capability acquisition goal.")?;
            return Ok(match goal.offer() {
                Some(offer) => json!({
                    "goal": key,
                    "status": "manual_acquisition",
                    "application": offer,
                    "callable": false,
                    "notice": "PdfCraft documents desktop Scan & OCR. Give the user the official release reference if useful. Local readiness and execution have not been verified."
                }),
                None => json!({
                    "goal": key,
                    "status": "no_reviewed_offer",
                    "callable": false,
                    "notice": "There is no reviewed manual release option for this platform. You can still search the tool catalogue."
                }),
            });
        }
        if let Some(key) = object
            .keys()
            .find(|key| !matches!(key.as_str(), "query" | "category" | "limit" | "cursor"))
        {
            return Err(format!("Unsupported find_capabilities argument “{key}”."));
        }
        let mut query = CapabilityQuery::new(
            object
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        query.category = object
            .get("category")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|name| !name.trim().is_empty());
        if let Some(limit) = object.get("limit") {
            let value = limit
                .as_u64()
                .ok_or_else(|| format!("“limit” must be a whole number from 1 to {MAX_PAGE}."))?;
            // Clamped rather than refused: asking for more candidates than exist is not a mistake
            // worth a failed round, and the page contract is the ceiling either way.
            query.limit = usize::try_from(value)
                .unwrap_or(MAX_PAGE)
                .clamp(1, MAX_PAGE);
        }
        query.cursor = object
            .get("cursor")
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|token| !token.is_empty());

        let page = self.index.search(&query).map_err(|error| match error {
            SearchError::StaleCursor { .. } => {
                "The catalogue changed since that cursor was issued; search again without it."
                    .to_string()
            }
            SearchError::Unknown { id } => format!("No tool is known as “{id}”."),
        })?;
        let mut wire = page.wire();
        if page.total == 0 {
            wire["notice"] = json!(concat!(
                "No tool in this catalogue matches. Try other words, search without a category, ",
                "or continue with the tools already offered."
            ));
            // A catalogue does not have to be guessed at: the families it actually has are the
            // vocabulary that works, and they cost a dozen short words to say.
            let categories = self.index.categories();
            if !categories.is_empty() {
                wire["known_categories"] = json!(
                    categories
                        .iter()
                        .map(|entry| entry.name.clone())
                        .collect::<Vec<_>>()
                );
            }
        } else if query.text.trim().is_empty() && query.category.is_none() {
            // Browsing, which is the question "what is there at all": the families are the useful
            // answer, and the page itself stays as bounded as any other.
            wire["categories"] = to_json(&self.index.categories());
        }
        Ok(wire)
    }
}

/// Describe one exact definition, and say whether it may now be called.
pub struct DescribeCapability {
    index: Arc<CapabilityIndex>,
}

impl DescribeCapability {
    pub fn new(index: Arc<CapabilityIndex>) -> DescribeCapability {
        DescribeCapability { index }
    }
}

impl NativeTool for DescribeCapability {
    fn name(&self) -> &'static str {
        DESCRIBE_TOOL
    }

    fn description(&self) -> &'static str {
        concat!(
            "Get the exact arguments of one tool by its identity from find_capabilities. ",
            "When it can be called, the definition is returned and the tool becomes available ",
            "for your next turn; when it cannot, the reason is returned and nothing changes. ",
            "It runs nothing."
        )
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": {
                        "type": "string",
                        "description": "The exact identity a search returned, for example craft__render_icon."
                    },
                    "revision": {
                        "type": "string",
                        "description": "Optional: the revision the definition must still have. Omit for the current one."
                    }
                },
                "required": ["id"],
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-describe-capability-v1".into(),
        }
    }

    fn call(&self, arguments: &Value) -> Result<Value, String> {
        let object = arguments
            .as_object()
            .ok_or("Expected an object for describe_capability.")?;
        if let Some(key) = object
            .keys()
            .find(|key| !matches!(key.as_str(), "id" | "revision"))
        {
            return Err(format!("Unsupported describe_capability argument “{key}”."));
        }
        let id = object
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .ok_or("“id” is required: the exact identity a search returned.")?;
        let described = self
            .index
            .describe(id)
            .map_err(|_| format!("No tool is known as “{id}”."))?;
        let wanted = object
            .get("revision")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| described.revision.clone());

        let schema = described
            .schema
            .as_ref()
            .and_then(|schema| serde_json::from_str::<Value>(schema).ok());
        let mut wire = json!({
            "id": described.id,
            "summary": described.summary,
            "categories": described.categories,
            "danger": described.danger,
            "trust": described.trust,
            "locality": described.locality,
            "readiness": described.readiness,
            "revision": described.revision,
            "input_schema": Value::Null,
            "bindable": false,
        });
        match self.index.bind(id, &wanted) {
            Ok(binding) => {
                // The arguments are handed out only for something that may actually be called:
                // a schema for a tool that cannot be used is payload that invites a failed call.
                wire["input_schema"] = schema.unwrap_or(Value::Null);
                wire["bindable"] = json!(true);
                wire["binding"] = json!({
                    "id": binding.id,
                    "revision": binding.revision,
                });
            }
            Err(error) => {
                if described.schema_refused {
                    wire["schema_refused"] = json!(true);
                }
                wire["reason"] = json!(refusal(&error));
            }
        }
        Ok(wire)
    }
}

/// The category summaries as the compact JSON a caller sees.
///
/// Bounded to what a list can hold: an installation with a hundred families is still offering the
/// most populated ones first, and the rest stay available through a category filter.
fn to_json(categories: &[rc_core::capabilities::CategorySummary]) -> Value {
    let mut sorted = categories.to_vec();
    sorted.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| left.name.cmp(&right.name))
    });
    serde_json::to_value(&sorted).unwrap_or(Value::Null)
}

/// What to tell the model about a definition it may not bind.
///
/// Each sentence says what is true and what would change it, so the model can either work around
/// the limitation or ask the owner instead of pretending the tool is available.
fn refusal(error: &BindError) -> String {
    match error {
        BindError::Unknown { id } => format!("No tool is known as “{id}”."),
        BindError::NotReady { id, readiness } => match readiness {
            Readiness::Unverified => format!(
                "“{id}” exists, but its exact arguments are not known here, so it cannot be called yet. \
                 Its server must be connected again before it can be used."
            ),
            Readiness::Unreachable => {
                format!("“{id}” exists, but its server cannot be reached right now.")
            }
            Readiness::Ready => format!("“{id}” has no definition to bind."),
        },
        BindError::NotAuthorized { id } => {
            format!("“{id}” is denied by the owner, so it is not offered and cannot be called.")
        }
        BindError::StaleRevision { id, .. } => format!(
            "“{id}” changed since it was described, so nothing was bound. Search again to see \
             what it is now."
        ),
        BindError::SchemaTooLarge { id, bytes } => format!(
            "“{id}” publishes {bytes} bytes of arguments, more than this application will bind. \
             It can be used from its own server instead."
        ),
    }
}

#[cfg(test)]
mod tests;
