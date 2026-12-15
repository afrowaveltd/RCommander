//! The identity of the running build.
//!
//! The status bar shows the chronological label, and the About dialog and the label's hover text
//! carry the exact commit. The values are embedded by `build.rs`; nothing here touches the network
//! or the repository at run time.
//!
//! The label is deliberately separate from the Cargo version. Cargo needs a SemVer value that tools
//! can compare; a person testing an artifact needs a label that is unique, ordered and honest about
//! where it came from. A distribution build supplies a sequence and looks like
//! `20261213-120000-0.1.0-alpha-7`; a local build has no global sequence and says
//! `…-local`, with `+dirty` when the checkout was modified.

use std::sync::LazyLock;

/// Whether the source tree that produced the binary matched its commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dirtiness {
    Clean,
    Dirty,
    /// Git was unavailable, or the release job did not say.
    Unknown,
}

impl Dirtiness {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Dirty => "dirty",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BuildInfo {
    /// Seconds since the Unix epoch, in UTC.
    pub epoch: u64,
    /// The Cargo package version, which remains the canonical SemVer value.
    pub base: &'static str,
    /// The release phase, e.g. `alpha`.
    pub channel: &'static str,
    /// The distribution's build sequence; absent for a local build.
    pub sequence: Option<&'static str>,
    /// The full commit id, or `unknown`.
    pub sha: &'static str,
    pub dirtiness: Dirtiness,
}

/// The build this binary came from, initialized once on first use.
pub static BUILD: LazyLock<BuildInfo> = LazyLock::new(|| BuildInfo {
    epoch: env!("RCOMMANDER_BUILD_EPOCH").parse().unwrap_or(0),
    base: env!("CARGO_PKG_VERSION"),
    channel: env!("RCOMMANDER_BUILD_CHANNEL"),
    sequence: optional(env!("RCOMMANDER_BUILD_SEQUENCE")),
    sha: env!("RCOMMANDER_BUILD_SHA"),
    dirtiness: match env!("RCOMMANDER_BUILD_DIRTY") {
        "clean" => Dirtiness::Clean,
        "dirty" => Dirtiness::Dirty,
        _ => Dirtiness::Unknown,
    },
});

fn optional(value: &'static str) -> Option<&'static str> {
    (!value.is_empty()).then_some(value)
}

impl BuildInfo {
    /// The full human-facing label: UTC build time, version, channel, sequence or `local`.
    pub fn label(&self) -> String {
        let mut label = format!("{}-{}-{}", compact_utc(self.epoch), self.base, self.channel);
        self.push_suffix(&mut label);
        label
    }

    /// A narrow form for a status bar that cannot show the whole label.
    pub fn short_label(&self) -> String {
        let mut label = format!("{}-{}", self.base, self.channel);
        self.push_suffix(&mut label);
        label
    }

    fn push_suffix(&self, label: &mut String) {
        match self.sequence {
            Some(sequence) => {
                label.push('-');
                label.push_str(sequence);
            }
            None => label.push_str("-local"),
        }
        match self.dirtiness {
            Dirtiness::Clean => {}
            Dirtiness::Dirty => label.push_str("+dirty"),
            Dirtiness::Unknown => label.push_str("+unknown"),
        }
    }

    /// The commit as people usually quote it, never pretending an unknown commit is one.
    pub fn short_commit(&self) -> String {
        if self.sha.is_empty() || self.sha == "unknown" {
            return "unknown".to_string();
        }
        self.sha.chars().take(12).collect()
    }

    /// The build time as an ISO 8601 UTC instant.
    pub fn built_at(&self) -> String {
        iso_utc(self.epoch)
    }

    /// The exact identity for a support report or the clipboard.
    pub fn details(&self) -> String {
        let commit = match self.dirtiness {
            Dirtiness::Clean => format!("Commit {}", self.sha),
            Dirtiness::Dirty => format!("Commit {} (dirty)", self.sha),
            Dirtiness::Unknown => format!("Commit {} (dirtiness unknown)", self.sha),
        };
        format!(
            "Build {}\n{commit}\nBuilt {} UTC\nCargo version {} · channel {} · sequence {}",
            self.label(),
            self.built_at(),
            self.base,
            self.channel,
            self.sequence.unwrap_or("local")
        )
    }

    /// The one line a script or a terminal user sees for `--version`.
    pub fn version_line(&self) -> String {
        format!(
            "rcommander {} (commit {})",
            self.label(),
            self.short_commit()
        )
    }
}

/// `YYYYMMDD-HHMMSS`, always UTC.
fn compact_utc(epoch: u64) -> String {
    let (year, month, day, hour, minute, second) = fields(epoch);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// `YYYY-MM-DDTHH:MM:SSZ`, always UTC.
fn iso_utc(epoch: u64) -> String {
    let (year, month, day, hour, minute, second) = fields(epoch);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn fields(epoch: u64) -> (i64, u32, u32, u64, u64, u64) {
    let days = (epoch / 86_400) as i64;
    let rest = epoch % 86_400;
    let (year, month, day) = civil_from_days(days);
    (year, month, day, rest / 3_600, (rest / 60) % 60, rest % 60)
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to a proleptic Gregorian date.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(epoch: u64, sequence: Option<&'static str>, dirtiness: Dirtiness) -> BuildInfo {
        BuildInfo {
            epoch,
            base: "0.1.0",
            channel: "alpha",
            sequence,
            sha: "0123456789abcdef0123456789abcdef01234567",
            dirtiness,
        }
    }

    #[test]
    fn a_distribution_label_is_utc_ordered_and_carries_its_sequence() {
        let info = build(1_797_163_200, Some("7"), Dirtiness::Clean);
        assert_eq!(info.label(), "20261213-120000-0.1.0-alpha-7");
        assert_eq!(info.built_at(), "2026-12-13T12:00:00Z");
        assert!(info.details().contains("sequence 7"));
    }

    #[test]
    fn a_local_label_says_local_and_does_not_invent_a_sequence() {
        let info = build(0, None, Dirtiness::Clean);
        assert_eq!(info.label(), "19700101-000000-0.1.0-alpha-local");
        assert_eq!(info.short_label(), "0.1.0-alpha-local");
        assert!(info.details().contains("sequence local"));
    }

    #[test]
    fn dirtiness_is_visible_and_never_hidden() {
        assert_eq!(
            build(0, None, Dirtiness::Dirty).label(),
            "19700101-000000-0.1.0-alpha-local+dirty"
        );
        assert_eq!(
            build(0, None, Dirtiness::Unknown).label(),
            "19700101-000000-0.1.0-alpha-local+unknown"
        );
    }

    #[test]
    fn leap_days_and_the_end_of_a_year_are_formatted_in_utc() {
        assert_eq!(compact_utc(1_709_164_800), "20240229-000000");
        assert_eq!(compact_utc(1_798_761_599), "20261231-235959");
        assert_eq!(compact_utc(1_798_761_600), "20270101-000000");
    }

    #[test]
    fn an_unknown_commit_is_not_dressed_up_as_a_commit() {
        let mut info = build(0, None, Dirtiness::Dirty);
        assert_eq!(info.short_commit(), "0123456789ab");
        info.sha = "unknown";
        assert_eq!(info.short_commit(), "unknown");
        assert!(info.details().contains("Commit unknown (dirty)"));
    }

    #[test]
    fn the_command_line_names_the_exact_build() {
        let info = build(1_797_163_200, Some("7"), Dirtiness::Clean);
        assert_eq!(
            info.version_line(),
            "rcommander 20261213-120000-0.1.0-alpha-7 (commit 0123456789ab)"
        );
        let local = build(0, None, Dirtiness::Dirty);
        assert_eq!(
            local.version_line(),
            "rcommander 19700101-000000-0.1.0-alpha-local+dirty (commit 0123456789ab)"
        );
    }
}
