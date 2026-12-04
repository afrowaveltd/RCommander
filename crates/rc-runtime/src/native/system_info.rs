//! `get_system_info`: the read-only host inventory as an agent tool.
//!
//! The inventory itself lives in [`rc_core::system_info`] and runs nothing. This module turns it
//! into a tool a model can call with a typed schema, and keeps two promises the inventory makes:
//!
//! * **No location is ever disclosed.** A tool result can reach a remote model, and an absolute
//!   path can name a user and a machine. The local interface shows locations; this tool does not,
//!   and there is deliberately no argument that asks for them.
//! * **Discovery is not permission.** The result says so in its own words, because a model that
//!   reads "dotnet: detected" will otherwise tell the user the tool is ready to run.
//!
//! Sections are requested independently so an ordinary question costs a few hundred bytes instead
//! of the whole catalogue.

use super::NativeTool;
use rc_core::mcptools::ToolDefinition;
use rc_core::system_info::{
    Disclosure, Host, Inventory, Kind, Platform, Summary, SystemHost, inventory,
};
use serde_json::{Value, json};
use std::sync::Arc;

/// The tool name inside [`BUILTIN_SERVER`].
pub const SYSTEM_INFO_TOOL: &str = "get_system_info";

/// One part of the inventory a caller may ask for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    /// Operating system, architecture and execution environment.
    Platform,
    /// The effective privilege of this process.
    Privilege,
    /// Command interpreters.
    Shells,
    /// Language runtimes.
    Runtimes,
    /// Compilers.
    Compilers,
    /// Package and build drivers.
    BuildTools,
    /// Every capability established to be present, in catalogue order.
    Capabilities,
}

impl Section {
    /// The name a caller uses in the `sections` array.
    pub fn name(self) -> &'static str {
        match self {
            Section::Platform => "platform",
            Section::Privilege => "privilege",
            Section::Shells => "shells",
            Section::Runtimes => "runtimes",
            Section::Compilers => "compilers",
            Section::BuildTools => "build-tools",
            Section::Capabilities => "capabilities",
        }
    }

    /// Every section, in the order the schema lists them.
    pub const ALL: [Section; 7] = [
        Section::Platform,
        Section::Privilege,
        Section::Shells,
        Section::Runtimes,
        Section::Compilers,
        Section::BuildTools,
        Section::Capabilities,
    ];

    /// What is returned when a caller names no section.
    ///
    /// The defaults answer "what am I running, may I do anything privileged, and what is
    /// installed here?" in one small result. A caller wanting one family asks for it.
    pub const DEFAULT: [Section; 4] = [
        Section::Platform,
        Section::Privilege,
        Section::Runtimes,
        Section::Capabilities,
    ];

    fn parse(name: &str) -> Option<Section> {
        Section::ALL
            .into_iter()
            .find(|section| section.name() == name)
    }

    /// The capability kind this section lists, when it lists one kind.
    fn kind(self) -> Option<Kind> {
        match self {
            Section::Shells => Some(Kind::Shell),
            Section::Runtimes => Some(Kind::Runtime),
            Section::Compilers => Some(Kind::Compiler),
            Section::BuildTools => Some(Kind::BuildTool),
            Section::Platform | Section::Privilege | Section::Capabilities => None,
        }
    }
}

/// The host inventory as a built-in tool.
pub struct SystemInfoTool {
    host: Arc<dyn Host>,
    platform: Platform,
}

impl SystemInfoTool {
    /// Read the real host.
    pub fn system() -> SystemInfoTool {
        SystemInfoTool {
            host: Arc::new(SystemHost),
            platform: Platform::current(),
        }
    }

    /// Read a described host, which is how the tool is tested without owning a machine.
    pub fn with_host(host: Arc<dyn Host>, platform: Platform) -> SystemInfoTool {
        SystemInfoTool { host, platform }
    }

    /// Build the result for one set of requested sections.
    fn result(&self, sections: &[Section]) -> Value {
        let inventory = inventory(self.host.as_ref(), self.platform);
        // The remote disclosure is the only one this tool may produce: a tool result can be sent
        // to a model this machine does not control.
        let summary = inventory.summary(Disclosure::RemoteSummary);
        let mut result = serde_json::Map::new();
        result.insert("requested_sections".into(), names(sections));
        let mut reported = Vec::new();
        for section in sections {
            match section {
                Section::Platform => {
                    result.insert(
                        "platform".into(),
                        json!({
                            "os": summary.os,
                            "family": summary.family,
                            "arch": summary.arch,
                            "bits": summary.bits,
                            "wasm": summary.wasm,
                        }),
                    );
                    reported.push(*section);
                }
                Section::Privilege => {
                    result.insert("privilege".into(), json!(summary.privilege));
                    reported.push(*section);
                }
                Section::Capabilities => {
                    result.insert("capabilities".into(), present(&inventory, None));
                    reported.push(*section);
                }
                family => {
                    if let Some(kind) = family.kind() {
                        result.insert(
                            family.name().replace('-', "_"),
                            present(&inventory, Some(kind)),
                        );
                        reported.push(*section);
                    }
                }
            }
        }
        // These three are cheap, answer the practical questions directly, and are what makes the
        // result useful rather than a list: which runtime to prefer, and how complete this is.
        result.insert(
            "preferred_script_runtime".into(),
            json!(summary.preferred_script_runtime),
        );
        result.insert(
            "coverage".into(),
            json!({
                "available": summary.tally.present(),
                "detected": summary.tally.detected,
                "configured": summary.tally.configured,
                "verified": summary.tally.verified,
                "permitted": summary.tally.permitted,
                "unknown": summary.tally.unknown,
                "search_path_configured": summary.search_path_configured,
            }),
        );
        result.insert("reported_sections".into(), names(&reported));
        result.insert("notes".into(), json!(notes(&summary)));
        // A location must never appear, including through a field added later by accident.
        Value::Object(result)
    }
}

impl NativeTool for SystemInfoTool {
    fn name(&self) -> &'static str {
        SYSTEM_INFO_TOOL
    }

    fn description(&self) -> &'static str {
        "Read-only inventory of this computer: operating system and architecture, \
         effective process privilege, available shells, language runtimes, compilers and \
         build tools. Nothing is executed and no file location is returned. Use it to answer \
         what is installed before suggesting an install or a command, and to choose between \
         tools that are already present. `detected` means a program of that name exists: its \
         version and health are unverified, and discovery does not grant permission to run it."
    }

    fn definition(&self) -> ToolDefinition {
        let names: Vec<&str> = Section::ALL.iter().map(|section| section.name()).collect();
        ToolDefinition {
            input_schema: json!({
                "type": "object",
                "properties": {
                    "sections": {
                        "description": concat!(
                            "Parts of the inventory to return. Example: [\"platform\", \"shells\"]. ",
                            "A single section name is also accepted. Omit for platform, privilege, ",
                            "runtimes and capabilities."
                        ),
                        "anyOf": [
                            {
                                "type": "array",
                                "items": {
                                    "type": "string",
                                    "enum": names,
                                },
                                "maxItems": names.len(),
                                "uniqueItems": true,
                            },
                            {
                                "type": "string",
                                "enum": names,
                            }
                        ],
                    }
                },
                "additionalProperties": false
            })
            .to_string(),
            fingerprint: "builtin-system-info-v2".into(),
        }
    }

    fn call(&self, arguments: &Value) -> Result<Value, String> {
        let sections = parse_sections(arguments)?;
        Ok(self.result(&sections))
    }
}

/// Read the `sections` argument, rejecting anything the schema does not describe.
fn parse_sections(arguments: &Value) -> Result<Vec<Section>, String> {
    let Some(object) = arguments.as_object() else {
        return Err("Expected an object for get_system_info.".into());
    };
    if let Some(key) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "sections"))
    {
        return Err(format!("Unsupported get_system_info argument “{key}”."));
    }
    let Some(value) = object.get("sections") else {
        return Ok(Section::DEFAULT.to_vec());
    };
    let list = match value {
        Value::Array(list) => list.as_slice(),
        // Smaller models often use a scalar for a single enum value. This is the
        // exact same read-only request as a one-element array, not a broader grant.
        Value::String(_) => std::slice::from_ref(value),
        _ => {
            return Err(
                "“sections” must be a section name or an array of section names; example: [\"platform\", \"shells\"]."
                    .into(),
            );
        }
    };
    if list.is_empty() {
        // A model that sends an empty list wants the defaults, not an empty answer.
        return Ok(Section::DEFAULT.to_vec());
    }
    let mut sections: Vec<Section> = Vec::with_capacity(list.len());
    for item in list {
        let Some(name) = item.as_str() else {
            return Err("“sections” entries must be strings.".into());
        };
        let Some(section) = Section::parse(name) else {
            return Err(format!(
                "Unknown section “{name}”. Valid sections: {}.",
                Section::ALL
                    .iter()
                    .map(|section| section.name())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        };
        if !sections.contains(&section) {
            sections.push(section);
        }
    }
    Ok(sections)
}

fn names(sections: &[Section]) -> Value {
    json!(
        sections
            .iter()
            .map(|section| section.name())
            .collect::<Vec<_>>()
    )
}

/// The present entries of one kind, or of every kind, as compact records.
///
/// A location is never added: the summary this reads has none, and the projection is built from
/// the fields it names rather than by copying the entry.
fn present(inventory: &Inventory, kind: Option<Kind>) -> Value {
    let entries: Vec<Value> = inventory
        .present()
        .filter(|entry| kind.is_none_or(|kind| entry.kind == kind))
        .map(|entry| {
            json!({
                "id": entry.id,
                "kind": entry.kind.code(),
                "status": entry.status.code(),
            })
        })
        .collect();
    json!(entries)
}

/// The sentences that stop a model from turning an inventory into a promise.
fn notes(summary: &Summary) -> Vec<&'static str> {
    let mut notes = vec![
        "A detected entry is a program of that name. Its version, configuration and health are unverified because nothing was executed.",
        "A tool that was not found is reported as unknown, not absent: it may be outside the search path.",
        "This inventory grants no permission to run anything. Each use still needs the owner's tool and policy approval.",
        "No file location is returned. Ask the user to check the application's own screens if a path matters.",
    ];
    if !summary.search_path_configured {
        notes.push(
            "The search path was empty, so nothing could be looked for and every entry is unknown.",
        );
    }
    if summary.tally.verified == 0 && summary.tally.permitted == 0 {
        notes.push(
            "Nothing here is verified as working or permitted for use; both need an authorized probe.",
        );
    }
    notes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::ToolTransport;
    use crate::native::BUILTIN_SERVER;
    use rc_core::system_info::Privilege;
    use std::collections::BTreeSet;
    use std::path::{Path, PathBuf};

    /// A described machine: no file system, no process, no environment.
    struct Fixture {
        path: Vec<PathBuf>,
        executables: BTreeSet<PathBuf>,
        variables: Vec<(&'static str, String)>,
    }

    impl Fixture {
        fn new(root: &str, executables: &[&str]) -> Arc<Fixture> {
            let directory = PathBuf::from(root);
            Arc::new(Fixture {
                path: vec![directory.clone()],
                executables: executables
                    .iter()
                    .map(|name| directory.join(executable_name(name)))
                    .collect(),
                variables: Vec::new(),
            })
        }
        fn with_variable(self: &Arc<Self>, name: &'static str, value: &str) -> Arc<Fixture> {
            let mut next = Fixture {
                path: self.path.clone(),
                executables: self.executables.clone(),
                variables: self.variables.clone(),
            };
            next.variables.push((name, value.to_string()));
            Arc::new(next)
        }
    }

    impl Host for Fixture {
        fn search_path(&self) -> Vec<PathBuf> {
            self.path.clone()
        }
        fn variable(&self, name: &str) -> Option<String> {
            self.variables
                .iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| value.clone())
        }
        fn is_executable(&self, path: &Path) -> bool {
            self.executables.contains(path)
        }
        fn privilege(&self) -> Privilege {
            Privilege::Standard
        }
    }

    fn executable_name(base: &str) -> String {
        if cfg!(windows) {
            format!("{base}.exe")
        } else {
            base.to_string()
        }
    }

    fn tool(executables: &[&str]) -> SystemInfoTool {
        SystemInfoTool::with_host(
            Fixture::new("/home/alice/.local/bin", executables),
            Platform {
                os: "linux",
                family: "unix",
                arch: "x86_64",
                bits: 64,
                wasm: false,
            },
        )
    }

    fn sections(result: &Value) -> Vec<String> {
        result["reported_sections"]
            .as_array()
            .expect("reported sections")
            .iter()
            .map(|value| value.as_str().unwrap().to_string())
            .collect()
    }

    fn ids(result: &Value, key: &str) -> Vec<String> {
        result[key]
            .as_array()
            .unwrap_or_else(|| panic!("{key} is an array: {result}"))
            .iter()
            .map(|entry| entry["id"].as_str().unwrap().to_string())
            .collect()
    }

    /// The default answer is small and directly usable: the platform, the privilege, the
    /// runtimes and the whole capability list, plus the preference and the coverage.
    #[test]
    fn the_default_answer_is_compact_and_usable() {
        let tool = tool(&["dotnet", "python3", "bash", "gcc"]);
        let result = tool.call(&json!({})).expect("the default sections");
        assert_eq!(
            sections(&result),
            vec!["platform", "privilege", "runtimes", "capabilities"]
        );
        assert_eq!(result["platform"]["os"], "linux");
        assert_eq!(result["platform"]["arch"], "x86_64");
        assert_eq!(result["platform"]["bits"], 64);
        assert_eq!(result["privilege"], "standard");
        assert_eq!(result["preferred_script_runtime"], "dotnet");
        assert_eq!(ids(&result, "runtimes"), vec!["dotnet", "python3"]);
        assert!(ids(&result, "capabilities").contains(&"bash".to_string()));
        assert!(ids(&result, "capabilities").contains(&"gcc".to_string()));
        assert_eq!(result["coverage"]["available"], 4);
        assert_eq!(result["coverage"]["verified"], 0);
        assert_eq!(result["coverage"]["permitted"], 0);
        assert_eq!(result["coverage"]["search_path_configured"], true);
        assert_eq!(result["runtimes"][0]["status"], "detected");
        assert_eq!(result["runtimes"][0]["kind"], "runtime");
        // A result a model reads must carry the limit in words, not only in a status code.
        let notes = result["notes"].as_array().unwrap();
        assert!(notes.iter().any(|note| {
            note.as_str()
                .unwrap()
                .contains("grants no permission to run anything")
        }));
        assert!(notes.iter().any(|note| {
            note.as_str()
                .unwrap()
                .contains("reported as unknown, not absent")
        }));
        assert!(
            serde_json::to_string(&result).unwrap().len() < 4096,
            "the default answer stays small enough to be worth a round trip"
        );
    }

    /// Every section can be asked for on its own, and asking for one does not return another.
    #[test]
    fn each_section_can_be_requested_independently() {
        let tool = tool(&["dotnet", "bash", "gcc", "cargo"]);
        let shells = tool.call(&json!({"sections": ["shells"]})).unwrap();
        assert_eq!(sections(&shells), vec!["shells"]);
        assert_eq!(ids(&shells, "shells"), vec!["bash"]);
        assert!(shells.get("runtimes").is_none());
        assert!(shells.get("platform").is_none());
        assert!(shells.get("capabilities").is_none());
        // The metadata that makes any section useful is still there.
        assert_eq!(shells["coverage"]["available"], 4);
        assert_eq!(shells["preferred_script_runtime"], "dotnet");

        let compilers = tool.call(&json!({"sections": ["compilers"]})).unwrap();
        assert_eq!(ids(&compilers, "compilers"), vec!["gcc"]);
        let build = tool.call(&json!({"sections": ["build-tools"]})).unwrap();
        assert_eq!(ids(&build, "build_tools"), vec!["cargo"]);
        assert_eq!(sections(&build), vec!["build-tools"]);
        let platform = tool.call(&json!({"sections": ["platform"]})).unwrap();
        assert_eq!(platform["platform"]["family"], "unix");
        assert!(platform.get("privilege").is_none());
        let privilege = tool.call(&json!({"sections": ["privilege"]})).unwrap();
        assert_eq!(privilege["privilege"], "standard");
        // Duplicates collapse, and the order the caller gave is kept.
        let both = tool
            .call(&json!({"sections": ["shells", "platform", "shells"]}))
            .unwrap();
        assert_eq!(sections(&both), vec!["shells", "platform"]);
        // An empty list means the defaults rather than nothing.
        let empty = tool.call(&json!({"sections": []})).unwrap();
        assert_eq!(
            sections(&empty),
            vec!["platform", "privilege", "runtimes", "capabilities"]
        );
    }

    /// The schema is what a provider is given, so it has to describe the arguments the tool
    /// actually accepts — and nothing that would ask for a location.
    #[test]
    fn the_schema_describes_the_accepted_arguments_and_no_way_to_ask_for_a_path() {
        let definition = tool(&[]).definition();
        let schema: Value = serde_json::from_str(&definition.input_schema).unwrap();
        assert_eq!(schema["type"], "object");
        let properties = schema["properties"].as_object().unwrap();
        assert_eq!(properties.len(), 1, "only sections is accepted");
        let alternatives = properties["sections"]["anyOf"].as_array().unwrap();
        assert_eq!(alternatives.len(), 2);
        let allowed: BTreeSet<&str> = alternatives[0]["items"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect();
        assert_eq!(allowed, Section::ALL.iter().map(|s| s.name()).collect());
        assert_eq!(alternatives[0]["uniqueItems"], true);
        assert_eq!(alternatives[1]["type"], "string");
        assert_eq!(alternatives[1]["enum"], alternatives[0]["items"]["enum"]);
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(definition.fingerprint, "builtin-system-info-v2");
        let encoded = serde_json::to_string(&schema).unwrap();
        for forbidden in ["location", "path", "executable", "hostname", "user"] {
            assert!(
                !encoded.to_lowercase().contains(forbidden),
                "the schema offers a way to ask for {forbidden}"
            );
        }
    }

    /// The result never carries a location, and it says why. A tool result may be sent to a
    /// model this machine does not control.
    #[test]
    fn no_location_is_ever_disclosed() {
        let result = tool(&["dotnet", "python3", "bash"])
            .call(&json!({}))
            .unwrap();
        let encoded = serde_json::to_string(&result).unwrap();
        for fragment in ["/home/", "alice", ".local", "/usr/"] {
            assert!(
                !encoded.contains(fragment),
                "the inventory result carried {fragment}"
            );
        }
        // Structurally: no entry object has a location field, and no string value is a path.
        fn walk(value: &Value) {
            match value {
                Value::String(text) => assert!(
                    !text.starts_with('/') && !text.contains(":\\"),
                    "a result value is a path: {text}"
                ),
                Value::Array(items) => items.iter().for_each(walk),
                Value::Object(fields) => {
                    for (key, nested) in fields {
                        assert_ne!(key, "location", "an entry exposed a location");
                        walk(nested);
                    }
                }
                _ => {}
            }
        }
        walk(&result);
        let entries = result["capabilities"].as_array().unwrap();
        assert!(!entries.is_empty());
        for entry in entries {
            assert!(entry.get("location").is_none(), "{entry}");
            assert_eq!(entry.as_object().unwrap().len(), 3, "{entry}");
        }
        // The privacy decision is stated, so a model does not promise to find a path.
        assert!(result["notes"].as_array().unwrap().iter().any(|note| {
            note.as_str()
                .unwrap()
                .contains("No file location is returned")
        }));
    }

    /// Bad arguments are refused with a message that names the valid choices, so a model can
    /// correct itself in one round instead of guessing.
    #[test]
    fn invalid_arguments_are_refused_with_the_valid_choices() {
        let tool = tool(&[]);
        let unknown = tool.call(&json!({"sections": ["networking"]})).unwrap_err();
        assert!(
            unknown.contains("Unknown section “networking”"),
            "{unknown}"
        );
        for section in Section::ALL {
            assert!(unknown.contains(section.name()), "{unknown}");
        }
        assert_eq!(
            tool.call(&json!({"sections": "platform"})).unwrap(),
            tool.call(&json!({"sections": ["platform"]})).unwrap()
        );
        assert!(
            tool.call(&json!({"sections": "networking"}))
                .unwrap_err()
                .contains("Unknown section")
        );
        for malformed in [json!(null), json!(7), json!({"platform": true})] {
            assert!(
                tool.call(&json!({"sections": malformed}))
                    .unwrap_err()
                    .contains("section name")
            );
        }
        assert!(
            tool.call(&json!({"sections": [7]}))
                .unwrap_err()
                .contains("must be strings")
        );
        assert!(
            tool.call(&json!({"details": true}))
                .unwrap_err()
                .contains("Unsupported get_system_info argument “details”")
        );
        assert!(
            tool.call(&json!("platform"))
                .unwrap_err()
                .contains("Expected an object")
        );
    }

    /// The owner's preference and the honest-unknown rules survive the projection: a configured
    /// but undetected .NET still makes .NET the preferred runtime, and Python 2 is not Python 3.
    #[test]
    fn the_preference_and_the_unknown_distinction_survive_the_projection() {
        let configured = SystemInfoTool::with_host(
            Fixture::new("/nowhere", &[]).with_variable("DOTNET_ROOT", "/opt/dotnet"),
            Platform::current(),
        );
        let result = configured.call(&json!({})).unwrap();
        assert_eq!(result["preferred_script_runtime"], "dotnet");
        // .NET is named by configuration, not found, and the result says which.
        assert_eq!(ids(&result, "runtimes"), vec!["dotnet"]);
        assert_eq!(result["runtimes"][0]["status"], "configured");
        assert_eq!(result["coverage"]["detected"], 0);
        assert_eq!(result["coverage"]["configured"], 1);
        assert_eq!(result["coverage"]["available"], 1);
        assert!(result["coverage"]["unknown"].as_u64().unwrap() > 0);

        let python_two = tool(&["python"]);
        let result = python_two.call(&json!({})).unwrap();
        assert_eq!(result["preferred_script_runtime"], Value::Null);
        assert_eq!(ids(&result, "runtimes"), vec!["python"]);
    }

    /// The tool is only reachable as a built-in, and its label names the same pair the catalogue
    /// offers.
    #[test]
    fn the_tool_is_reachable_only_as_a_builtin() {
        let registry = super::super::NativeTools::new(vec![Arc::new(tool(&["bash"]))]);
        assert_eq!(SYSTEM_INFO_TOOL, "get_system_info");
        let result = registry
            .call(BUILTIN_SERVER, SYSTEM_INFO_TOOL, &json!({}))
            .expect("the builtin answers");
        assert_eq!(result["platform"]["family"], "unix");
        assert!(registry.call("mcp", SYSTEM_INFO_TOOL, &json!({})).is_err());
    }
}
