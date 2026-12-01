//! A read-only inventory of the host and its toolchains (Phase 21.1, 36.1, #33).
//!
//! One deterministic service answers "what is available here?" for the application and for
//! agent tools, so neither has to guess, install something unnecessary, or invent a version.
//! The rules that make it safe to call at any time:
//!
//! * **Discovery runs nothing.** Every entry is established from the process image, an
//!   environment variable or a directory listing. A program found on the search path is
//!   [`Status::Detected`], which says it exists — not that it works, and not that the owner
//!   allows it to be run.
//! * **Absence of evidence is not evidence of absence.** A tool that was not found is
//!   [`Status::Unknown`], never "missing": it may live outside the search path, in a
//!   container layer, or behind a policy this process cannot see.
//! * **Discovery confers no rights.** [`Status::Verified`] (an authorized probe succeeded) and
//!   [`Status::Permitted`] (the current policy allows use) exist in the type so a later,
//!   brokered probe can record them, and this module never produces either.
//! * **Nothing private leaves on its own.** [`Summary`] is the only disclosure shape, and a
//!   remote audience gets it with no location at all, so a path cannot leak through a new
//!   call site.
//!
//! The split is deliberate: [`inventory`] takes a [`Host`] so the whole catalogue can be
//! exercised against a fixture, and [`SystemHost`] is the thin real implementation.

use std::path::{Path, PathBuf};

/// How much is actually established about one inventory entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// A program was found. Nothing was executed.
    Detected,
    /// The effective configuration named it while it was not on the search path.
    Configured,
    /// An authorized probe ran it successfully. Only a brokered probe may report this.
    Verified,
    /// It was established and the current policy allows using it.
    Permitted,
    /// Not established either way. This is not a claim that it is missing.
    Unknown,
}

impl Status {
    /// Stable machine code, so a report does not depend on a translation.
    pub fn code(self) -> &'static str {
        match self {
            Status::Detected => "detected",
            Status::Configured => "configured",
            Status::Verified => "verified",
            Status::Permitted => "permitted",
            Status::Unknown => "unknown",
        }
    }

    /// True when the entry is known to be present, whether or not it may be used.
    pub fn is_present(self) -> bool {
        matches!(
            self,
            Status::Detected | Status::Configured | Status::Verified | Status::Permitted
        )
    }
}

/// What kind of capability an entry describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A command interpreter (`sh`, `bash`, `pwsh`, `cmd`).
    Shell,
    /// A language runtime (`python3`, `node`, `dotnet`, `java`).
    Runtime,
    /// A compiler (`rustc`, `gcc`, `clang`).
    Compiler,
    /// A package or build driver (`cargo`, `make`, `cmake`, `msbuild`).
    BuildTool,
}

impl Kind {
    /// Stable machine code.
    pub fn code(self) -> &'static str {
        match self {
            Kind::Shell => "shell",
            Kind::Runtime => "runtime",
            Kind::Compiler => "compiler",
            Kind::BuildTool => "build-tool",
        }
    }
}

/// One discovered capability.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The program looked for, such as `python3` or `dotnet`.
    pub id: &'static str,
    pub kind: Kind,
    pub status: Status,
    /// Where it was found. Local only: [`Summary`] carries it for a local audience.
    pub location: Option<PathBuf>,
    /// How it was established, in one short phrase.
    pub note: &'static str,
}

/// How much privilege the current process actually has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Privilege {
    /// The process is not the platform's superuser.
    Standard,
    /// The process is the platform's superuser right now.
    Elevated,
    /// The platform does not tell a portable program. Never assumed either way.
    Unknown,
}

impl Privilege {
    /// Stable machine code.
    pub fn code(self) -> &'static str {
        match self {
            Privilege::Standard => "standard",
            Privilege::Elevated => "elevated",
            Privilege::Unknown => "unknown",
        }
    }
}

/// The operating system, architecture and execution environment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    /// `linux`, `macos`, `windows`, `android` or the value the toolchain reports.
    pub os: &'static str,
    /// `unix` or `windows`.
    pub family: &'static str,
    /// The target architecture, such as `x86_64` or `aarch64`.
    pub arch: &'static str,
    /// Pointer width in bits, which decides which installers apply.
    pub bits: u16,
    /// Whether the build targets a WebAssembly runtime rather than an operating system.
    pub wasm: bool,
}

impl Platform {
    /// The platform this process was compiled for.
    pub fn current() -> Platform {
        Platform {
            os: std::env::consts::OS,
            family: std::env::consts::FAMILY,
            arch: std::env::consts::ARCH,
            bits: usize::BITS as u16,
            wasm: cfg!(target_family = "wasm"),
        }
    }

    /// True when this build targets the named family.
    pub fn is(&self, family: &str) -> bool {
        self.family == family
    }
}

/// The whole inventory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Inventory {
    pub platform: Platform,
    pub privilege: Privilege,
    /// Entries in catalogue order.
    pub entries: Vec<Entry>,
    /// True when a search path was available at all. Without it, "not found" means
    /// the search could not happen rather than that the tool is absent.
    pub search_path_configured: bool,
}

impl Inventory {
    /// The entry with this id, if the catalogue contains it.
    pub fn entry(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// The status of one id. An id the catalogue does not contain is `Unknown`:
    /// nothing was established about it either way.
    pub fn status_of(&self, id: &str) -> Status {
        self.entry(id).map_or(Status::Unknown, |entry| entry.status)
    }

    /// Entries that are known to be present.
    pub fn present(&self) -> impl Iterator<Item = &Entry> {
        self.entries
            .iter()
            .filter(|entry| entry.status.is_present())
    }

    /// Counts for a coverage line, so a report never implies it checked everything.
    pub fn tally(&self) -> Tally {
        let mut tally = Tally::default();
        for entry in &self.entries {
            match entry.status {
                Status::Detected => tally.detected += 1,
                Status::Configured => tally.configured += 1,
                Status::Verified => tally.verified += 1,
                Status::Permitted => tally.permitted += 1,
                Status::Unknown => tally.unknown += 1,
            }
        }
        tally
    }

    /// The runtime the owner prefers for a standalone script.
    ///
    /// The order is the owner's stated preference: .NET when it is present, then
    /// Python, then Node.js. A preference is not an authorization — the caller still
    /// needs the usual grant before it runs anything.
    pub fn preferred_script_runtime(&self) -> Option<&'static str> {
        for id in ["dotnet", "python3", "node"] {
            if self.status_of(id).is_present() {
                return Some(id);
            }
        }
        None
    }

    /// The disclosure shape for one audience. A remote audience never receives a
    /// location, so the redaction cannot be forgotten at a call site.
    pub fn summary(&self, disclosure: Disclosure) -> Summary {
        Summary {
            os: self.platform.os,
            family: self.platform.family,
            arch: self.platform.arch,
            bits: self.platform.bits,
            wasm: self.platform.wasm,
            privilege: self.privilege.code(),
            search_path_configured: self.search_path_configured,
            preferred_script_runtime: self.preferred_script_runtime(),
            tally: self.tally(),
            entries: self
                .entries
                .iter()
                .map(|entry| {
                    SummaryEntry {
                        id: entry.id,
                        kind: entry.kind.code(),
                        status: entry.status.code(),
                        note: entry.note,
                        // An absolute path can name a user and a machine, so only a
                        // local audience is told where the program is.
                        location: match disclosure {
                            Disclosure::Local => entry
                                .location
                                .as_ref()
                                .map(|path| path.display().to_string()),
                            Disclosure::RemoteSummary => None,
                        },
                    }
                })
                .collect(),
        }
    }
}

/// Counts of each status. Verified and permitted stay zero until a probe reports them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Tally {
    pub detected: usize,
    pub configured: usize,
    pub verified: usize,
    pub permitted: usize,
    pub unknown: usize,
}

impl Tally {
    /// How many entries were established to be present.
    pub fn present(&self) -> usize {
        self.detected + self.configured + self.verified + self.permitted
    }
}

/// Who is going to read the summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disclosure {
    /// The local interface, which may show where a tool lives.
    Local,
    /// A remote model or report, which is told what exists but not where.
    RemoteSummary,
}

/// The only shape the inventory is disclosed in.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Summary {
    pub os: &'static str,
    pub family: &'static str,
    pub arch: &'static str,
    pub bits: u16,
    pub wasm: bool,
    pub privilege: &'static str,
    pub search_path_configured: bool,
    pub preferred_script_runtime: Option<&'static str>,
    pub tally: Tally,
    pub entries: Vec<SummaryEntry>,
}

/// One disclosed entry.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct SummaryEntry {
    pub id: &'static str,
    pub kind: &'static str,
    pub status: &'static str,
    pub note: &'static str,
    pub location: Option<String>,
}

/// The host facts discovery needs. Every method is read-only.
///
/// Taking this as a parameter is what makes the catalogue testable: a fixture can
/// describe a machine with .NET and no Python without owning any files.
pub trait Host {
    /// Directories to search for programs, in order.
    fn search_path(&self) -> Vec<PathBuf>;
    /// A configured value for a variable, when the environment defines one.
    fn variable(&self, name: &str) -> Option<String>;
    /// True when this is an executable file.
    fn is_executable(&self, path: &Path) -> bool;
    /// The effective privilege of this process.
    fn privilege(&self) -> Privilege;
}

/// The catalogue that is searched, in the order an agent should consider it.
///
/// It is data rather than branching logic so that adding a tool is one line and the
/// coverage test stays honest about what is actually looked for.
pub const CATALOGUE: &[(&str, Kind, &[&str], &str)] = &[
    ("sh", Kind::Shell, &["sh"], "portable POSIX shell"),
    (
        "bash",
        Kind::Shell,
        &["bash"],
        "Bash shell used by the documented terminal handoff",
    ),
    ("zsh", Kind::Shell, &["zsh"], "Z shell"),
    ("dash", Kind::Shell, &["dash"], "minimal POSIX shell"),
    ("fish", Kind::Shell, &["fish"], "Fish shell"),
    (
        "pwsh",
        Kind::Shell,
        &["pwsh"],
        "PowerShell 7, cross-platform",
    ),
    (
        "powershell",
        Kind::Shell,
        &["powershell"],
        "Windows PowerShell",
    ),
    ("cmd", Kind::Shell, &["cmd"], "Windows command interpreter"),
    (
        "dotnet",
        Kind::Runtime,
        &["dotnet"],
        "owner preference for standalone scripts; version not verified",
    ),
    (
        "python3",
        Kind::Runtime,
        &["python3"],
        "Python 3 interpreter",
    ),
    ("python", Kind::Runtime, &["python"], "Python interpreter"),
    ("node", Kind::Runtime, &["node"], "Node.js runtime"),
    ("java", Kind::Runtime, &["java"], "Java runtime"),
    ("ruby", Kind::Runtime, &["ruby"], "Ruby interpreter"),
    ("perl", Kind::Runtime, &["perl"], "Perl interpreter"),
    ("php", Kind::Runtime, &["php"], "PHP interpreter"),
    ("rustc", Kind::Compiler, &["rustc"], "Rust compiler"),
    (
        "cargo",
        Kind::BuildTool,
        &["cargo"],
        "Rust package and build driver",
    ),
    ("gcc", Kind::Compiler, &["gcc"], "GNU C compiler"),
    ("clang", Kind::Compiler, &["clang"], "Clang C compiler"),
    ("cc", Kind::Compiler, &["cc"], "system default C compiler"),
    ("make", Kind::BuildTool, &["make"], "GNU Make"),
    ("cmake", Kind::BuildTool, &["cmake"], "CMake generator"),
    (
        "msbuild",
        Kind::BuildTool,
        &["msbuild"],
        ".NET build engine",
    ),
    ("go", Kind::Compiler, &["go"], "Go toolchain"),
    ("javac", Kind::Compiler, &["javac"], "Java compiler"),
];

/// Variables that name an installed toolchain without putting it on the search path.
const CONFIGURED_HINTS: &[(&str, &str, &str)] = &[
    (
        "DOTNET_ROOT",
        "dotnet",
        "configured by DOTNET_ROOT; not on the search path",
    ),
    (
        "JAVA_HOME",
        "java",
        "configured by JAVA_HOME; not on the search path",
    ),
];

const NOT_FOUND: &str = "not found on the search path; nothing was executed";

/// Search the host for the catalogue and report what was established.
///
/// Nothing is executed: [`Status::Detected`] means a matching executable file was
/// found, and the caller still needs a grant before running it.
pub fn inventory(host: &dyn Host, platform: Platform) -> Inventory {
    let search_path = host.search_path();
    let search_path_configured = !search_path.is_empty();
    let mut entries = Vec::with_capacity(CATALOGUE.len());
    for (id, kind, names, note) in CATALOGUE {
        let found = search_programs(&search_path, names, host);
        let configured = CONFIGURED_HINTS
            .iter()
            .find(|(variable, tool, _)| tool == id && host.variable(variable).is_some())
            .map(|(_, _, note)| *note);
        let (status, location, note) = match (found, configured) {
            (Some(path), _) => (Status::Detected, Some(path), *note),
            (None, Some(note)) => (Status::Configured, None, note),
            (None, None) => (Status::Unknown, None, NOT_FOUND),
        };
        entries.push(Entry {
            id,
            kind: *kind,
            status,
            location,
            note,
        });
    }
    Inventory {
        platform,
        privilege: host.privilege(),
        entries,
        search_path_configured,
    }
}

/// The file names one candidate may be installed under on this platform.
fn program_names(base: &str) -> Vec<String> {
    if cfg!(windows) {
        vec![
            format!("{base}.exe"),
            format!("{base}.cmd"),
            format!("{base}.bat"),
        ]
    } else {
        vec![base.to_string()]
    }
}

/// The first installed program among the candidate names, searching in path order.
fn search_programs(search_path: &[PathBuf], names: &[&str], host: &dyn Host) -> Option<PathBuf> {
    for directory in search_path {
        for name in names {
            for file in program_names(name) {
                let candidate = directory.join(&file);
                if host.is_executable(&candidate) {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// The real host: the process environment and file system, read only.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemHost;

impl Host for SystemHost {
    fn search_path(&self) -> Vec<PathBuf> {
        std::env::var_os("PATH")
            .map(|path| std::env::split_paths(&path).collect())
            .unwrap_or_default()
    }

    fn variable(&self, name: &str) -> Option<String> {
        std::env::var_os(name)
            .map(|value| value.to_string_lossy().into_owned())
            .filter(|value| !value.trim().is_empty())
    }

    fn is_executable(&self, path: &Path) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(path)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        }
        #[cfg(not(unix))]
        {
            std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
        }
    }

    fn privilege(&self) -> Privilege {
        #[cfg(unix)]
        {
            // The effective id is what a policy check sees, so it is the one reported.
            match unsafe { libc::geteuid() } {
                0 => Privilege::Elevated,
                _ => Privilege::Standard,
            }
        }
        #[cfg(not(unix))]
        {
            // Windows needs a token query this module does not perform. Reporting
            // `Standard` would be an assumption, so it stays unknown.
            Privilege::Unknown
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// A described machine: no file system, no process, no environment.
    struct FixtureHost {
        path: Vec<PathBuf>,
        executables: BTreeSet<PathBuf>,
        variables: Vec<(&'static str, String)>,
        privilege: Privilege,
    }

    impl FixtureHost {
        fn new(root: &str, executables: &[&str]) -> Self {
            let directory = PathBuf::from(root);
            FixtureHost {
                path: vec![directory.clone()],
                executables: executables
                    .iter()
                    .map(|name| directory.join(&program_names(name)[0]))
                    .collect(),
                variables: Vec::new(),
                privilege: Privilege::Standard,
            }
        }

        fn with_variable(mut self, name: &'static str, value: &str) -> Self {
            self.variables.push((name, value.to_string()));
            self
        }
    }

    impl Host for FixtureHost {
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
            self.privilege
        }
    }

    fn platform() -> Platform {
        Platform {
            os: "linux",
            family: "unix",
            arch: "x86_64",
            bits: 64,
            wasm: false,
        }
    }

    /// Detection is presence only: it never claims a tool works, and it never claims
    /// the owner allows running it.
    #[test]
    fn discovery_reports_presence_and_never_claims_verification_or_permission() {
        let host = FixtureHost::new("/usr/bin", &["dotnet", "bash", "gcc", "rustc"]);
        let inventory = inventory(&host, platform());
        for id in ["dotnet", "bash", "gcc", "rustc"] {
            assert_eq!(inventory.status_of(id), Status::Detected, "{id}");
            let entry = inventory.entry(id).unwrap();
            assert_eq!(
                entry.location.as_deref(),
                Some(Path::new("/usr/bin").join(&program_names(id)[0]).as_path()),
                "{id}"
            );
        }
        assert_eq!(inventory.status_of("python3"), Status::Unknown);
        assert_eq!(inventory.status_of("python"), Status::Unknown);
        assert_eq!(inventory.status_of("pwsh"), Status::Unknown);
        assert_eq!(
            inventory.entry("python3").unwrap().note,
            "not found on the search path; nothing was executed"
        );
        let tally = inventory.tally();
        assert_eq!((tally.detected, tally.configured), (4, 0));
        assert_eq!((tally.verified, tally.permitted), (0, 0));
        assert_eq!(tally.present(), 4);
        assert_eq!(tally.unknown, CATALOGUE.len() - 4);
        assert!(inventory.search_path_configured);
    }

    /// A toolchain named only by configuration is `Configured` — weaker than
    /// `Detected` — and an empty search path is reported rather than read as absence.
    #[test]
    fn configuration_without_a_search_path_is_distinguished_from_absence() {
        let host = FixtureHost {
            path: Vec::new(),
            executables: BTreeSet::new(),
            variables: vec![("JAVA_HOME", "/opt/jdk".into())],
            privilege: Privilege::Elevated,
        };
        let inventory = inventory(&host, platform());
        assert!(!inventory.search_path_configured);
        assert_eq!(inventory.status_of("java"), Status::Configured);
        assert_eq!(
            inventory.entry("java").unwrap().note,
            "configured by JAVA_HOME; not on the search path"
        );
        assert!(inventory.entry("java").unwrap().location.is_none());
        assert_eq!(inventory.status_of("dotnet"), Status::Unknown);
        assert_eq!(inventory.privilege, Privilege::Elevated);
        assert_eq!(inventory.summary(Disclosure::Local).privilege, "elevated");
        // A variable that names a tool must not invent others.
        assert_eq!(inventory.tally().configured, 1);
    }

    /// A program on the search path wins over configuration, which keeps the stronger
    /// evidence.
    #[test]
    fn a_detected_program_outranks_a_configured_hint() {
        let host =
            FixtureHost::new("/usr/bin", &["dotnet"]).with_variable("DOTNET_ROOT", "/opt/dotnet");
        let inventory = inventory(&host, platform());
        assert_eq!(inventory.status_of("dotnet"), Status::Detected);
        assert_eq!(
            inventory.entry("dotnet").unwrap().location.as_deref(),
            Some(
                Path::new("/usr/bin")
                    .join(&program_names("dotnet")[0])
                    .as_path()
            )
        );
    }

    /// The owner prefers .NET for standalone scripts, then Python, then Node.js. An
    /// entry that is merely unknown is never chosen.
    #[test]
    fn the_preferred_script_runtime_follows_the_owner_order() {
        let both = inventory(
            &FixtureHost::new("/usr/bin", &["python3", "node", "dotnet"]),
            platform(),
        );
        assert_eq!(both.preferred_script_runtime(), Some("dotnet"));
        assert_eq!(
            inventory(
                &FixtureHost::new("/usr/bin", &["python3", "node"]),
                platform()
            )
            .preferred_script_runtime(),
            Some("python3")
        );
        assert_eq!(
            inventory(&FixtureHost::new("/usr/bin", &["node"]), platform())
                .preferred_script_runtime(),
            Some("node")
        );
        assert_eq!(
            inventory(&FixtureHost::new("/usr/bin", &[]), platform()).preferred_script_runtime(),
            None
        );
        // A configured but undetected .NET still counts: the owner named it.
        let configured = inventory(
            &FixtureHost {
                path: Vec::new(),
                executables: BTreeSet::new(),
                variables: vec![("DOTNET_ROOT", "/opt/dotnet".into())],
                privilege: Privilege::Standard,
            },
            platform(),
        );
        assert_eq!(configured.preferred_script_runtime(), Some("dotnet"));
        // Python 2 alone is not the preferred Python 3 runtime.
        assert_eq!(
            inventory(&FixtureHost::new("/usr/bin", &["python"]), platform())
                .preferred_script_runtime(),
            None
        );
    }

    /// The remote summary has no place for a location, so a private path cannot leak
    /// through a new call site, and it still reports its own coverage.
    #[test]
    fn the_remote_summary_carries_no_location_and_states_its_coverage() {
        let private = "/home/alice/.local/bin";
        let inventory = inventory(
            &FixtureHost::new(private, &["dotnet", "python3"]),
            platform(),
        );
        let local = inventory.summary(Disclosure::Local);
        let remote = inventory.summary(Disclosure::RemoteSummary);
        for summary in [&local, &remote] {
            assert_eq!(summary.os, "linux");
            assert_eq!(summary.family, "unix");
            assert_eq!(summary.arch, "x86_64");
            assert_eq!(summary.bits, 64);
            assert!(!summary.wasm);
            assert_eq!(summary.privilege, "standard");
            assert_eq!(summary.preferred_script_runtime, Some("dotnet"));
            assert_eq!(summary.tally.detected, 2);
            assert_eq!(summary.tally.present(), 2);
            assert!(summary.search_path_configured);
            assert_eq!(summary.entries.len(), CATALOGUE.len());
            assert_eq!(
                summary
                    .entries
                    .iter()
                    .map(|entry| entry.id)
                    .collect::<Vec<_>>(),
                CATALOGUE.iter().map(|(id, ..)| *id).collect::<Vec<_>>(),
                "the catalogue order is the reported order"
            );
        }
        assert_eq!(
            local
                .entries
                .iter()
                .find(|entry| entry.id == "dotnet")
                .and_then(|entry| entry.location.clone()),
            Some(
                Path::new(private)
                    .join(&program_names("dotnet")[0])
                    .display()
                    .to_string()
            )
        );
        assert!(remote.entries.iter().all(|entry| entry.location.is_none()));
        let encoded = serde_json::to_string(&remote).unwrap();
        for fragment in ["/home/", "alice", ".local"] {
            assert!(
                !encoded.contains(fragment),
                "the remote summary carried {fragment}"
            );
        }
        assert!(serde_json::to_string(&local).unwrap().contains("alice"));
    }

    /// Every catalogue id is unique and searchable, and the tools the assignment names
    /// for adaptive discovery are all present.
    #[test]
    fn the_catalogue_is_unique_and_covers_the_required_tools() {
        let ids: BTreeSet<&str> = CATALOGUE.iter().map(|(id, ..)| *id).collect();
        assert_eq!(ids.len(), CATALOGUE.len());
        for (id, _kind, names, note) in CATALOGUE {
            assert!(!names.is_empty(), "{id} has no file name to search for");
            assert!(!note.is_empty(), "{id} has no note");
        }
        for (variable, tool, note) in CONFIGURED_HINTS {
            assert!(ids.contains(*tool), "{variable} names an uncatalogued tool");
            assert!(!note.is_empty(), "{variable} has no note");
        }
        for required in [
            "python3",
            "node",
            "dotnet",
            "rustc",
            "gcc",
            "clang",
            "pwsh",
            "powershell",
            "bash",
            "cmd",
            "sh",
        ] {
            assert!(ids.contains(required), "{required} is not discovered");
        }
    }

    /// The real host is read only and self-consistent. This machine is the fixture: a
    /// discovery pass that runs no program cannot fail when a tool is absent.
    #[test]
    fn the_real_host_reports_a_consistent_inventory_without_running_anything() {
        let inventory = inventory(&SystemHost, Platform::current());
        assert_eq!(inventory.platform, Platform::current());
        assert!(!inventory.platform.os.is_empty());
        assert!(matches!(inventory.platform.bits, 32 | 64));
        assert_eq!(inventory.entries.len(), CATALOGUE.len());
        // Discovery cannot claim either privileged status, whatever this machine has.
        let tally = inventory.tally();
        assert_eq!((tally.verified, tally.permitted), (0, 0));
        assert_eq!(tally.present() + tally.unknown, CATALOGUE.len());
        for entry in inventory.present() {
            let path = entry.location.as_ref().expect("a present entry has a path");
            assert!(path.is_absolute(), "{path:?} is not absolute");
            assert!(
                std::fs::metadata(path).is_ok_and(|meta| meta.is_file()),
                "{path:?} is not a file"
            );
        }
        // A remote disclosure of this machine never carries this machine's paths.
        let remote = serde_json::to_string(&inventory.summary(Disclosure::RemoteSummary)).unwrap();
        for variable in ["HOME", "USERPROFILE"] {
            if let Some(home) = std::env::var_os(variable) {
                let home = home.to_string_lossy().into_owned();
                if home.len() > 1 {
                    assert!(
                        !remote.contains(&home),
                        "the remote summary carried {variable}"
                    );
                }
            }
        }
        assert!(!remote.contains("\"location\":\""));
    }

    /// Privilege is read from the process, not assumed. The mapping is exercised on the
    /// platforms that can answer, so a policy decision never rests on a guess.
    #[cfg(unix)]
    #[test]
    fn privilege_follows_the_effective_user_id() {
        let expected = match unsafe { libc::geteuid() } {
            0 => Privilege::Elevated,
            _ => Privilege::Standard,
        };
        assert_eq!(SystemHost.privilege(), expected);
        assert_ne!(expected, Privilege::Unknown);
    }
}
