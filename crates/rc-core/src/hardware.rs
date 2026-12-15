//! What this machine can actually hold — read once, bounded, read-only (Phase 39.5).
//!
//! A model library that recommends a 30B model to a machine with 8 GB of RAM has made a mistake it could
//! have avoided by asking one question. This module asks it, and nothing else: how much memory does the
//! operating system say is *available now*, and how much is installed. Both answers are optional, and an
//! absent answer stays absent — a view that invented a number here would be recommending work the machine
//! cannot do.
//!
//! Three rules, because hardware facts are easy to overstate:
//!
//! * **Read once per question, never polled.** One call reads one file or asks the operating system once
//!   through [`MemoryFacts::now`]. Nothing here samples continuously, allocates, spawns or touches the
//!   network, so opening a management view costs one small read.
//! * **Available is not installed.** The two are different facts and both are reported: a machine with
//!   32 GB installed and 700 MB free cannot hold a 30B model right now, and a view that showed only the
//!   installed figure would say the opposite of the truth.
//! * **No estimate masquerades as a measurement.** A platform this build cannot ask returns
//!   [`MemorySource::Unavailable`] with the reason, and callers must present that as unknown.
//!
//! Only Linux (including Android, which is Linux underneath) and Windows are implemented. Other
//! platforms report unavailable rather than guessing from a constant that changed between kernel
//! versions.

/// Where the numbers came from, so a reader can judge them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemorySource {
    /// The operating system answered directly (`/proc/meminfo` or `GlobalMemoryStatusEx`).
    OperatingSystem,
    /// This build cannot ask this platform, with the reason.
    Unavailable(&'static str),
}

impl MemorySource {
    /// Stable code used in records and diagnostics.
    pub fn code(self) -> &'static str {
        match self {
            MemorySource::OperatingSystem => "memory.operating_system",
            MemorySource::Unavailable(_) => "memory.unavailable",
        }
    }

    /// The reason, when there is one, in bounded application-owned words.
    pub fn detail(self) -> Option<&'static str> {
        match self {
            MemorySource::OperatingSystem => None,
            MemorySource::Unavailable(reason) => Some(reason),
        }
    }
}

/// What this machine has, at the instant it was asked.
///
/// `available_bytes` is what a new process could realistically claim now; `total_bytes` is what is
/// installed. Either may be `None`: Windows always reports both, a Linux kernel without `MemAvailable`
/// reports only the total, and an unsupported platform reports neither.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryFacts {
    pub available_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub source: MemorySource,
}

impl MemoryFacts {
    /// Facts for a platform this build cannot ask.
    pub fn unavailable(reason: &'static str) -> Self {
        Self {
            available_bytes: None,
            total_bytes: None,
            source: MemorySource::Unavailable(reason),
        }
    }

    /// Facts a caller already holds (a fixture, a test, a future platform adapter).
    pub fn known(available_bytes: Option<u64>, total_bytes: Option<u64>) -> Self {
        Self {
            available_bytes,
            total_bytes,
            source: MemorySource::OperatingSystem,
        }
    }

    /// True when the usable-now figure is known.
    pub fn is_known(&self) -> bool {
        self.available_bytes.is_some()
    }

    /// Read this machine's memory once.
    ///
    /// A failure to read is not an error the caller has to handle: it is an unknown, which every consumer
    /// already has to be able to state.
    pub fn now() -> Self {
        platform::memory()
    }
}

/// What one model is estimated to need, and where the estimate's inputs came from.
///
/// This is an **estimate**, and it says so everywhere it is used. It rests on two things that are not
/// guesses (the size the provider reported, and the context the owner configured) and one allowance that
/// is a stated rule rather than a measurement — see [`estimated_need_bytes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NeedEstimate {
    /// What the provider said the model's files occupy, when it said anything.
    pub weights_bytes: Option<u64>,
    /// Estimated memory this binding needs to serve one request, including its context.
    pub estimated_need_bytes: Option<u64>,
    /// How much the estimate covers, in stable codes the surface translates.
    pub basis: NeedBasis,
}

/// What an [`NeedEstimate`] accounts for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeedBasis {
    /// The provider reported a size and the owner configured a context, so both inputs exist.
    ReportedSizeAndContext,
    /// The provider reported a size; no context was configured, so only the floor is estimated.
    ReportedSizeOnly,
    /// Nothing is known about the model's size, so nothing can be estimated.
    Nothing,
}

impl NeedBasis {
    pub fn code(self) -> &'static str {
        match self {
            NeedBasis::ReportedSizeAndContext => "library.need.reported_and_context",
            NeedBasis::ReportedSizeOnly => "library.need.reported_only",
            NeedBasis::Nothing => "library.need.nothing",
        }
    }
}

/// The runtime and context allowance: one gibibyte plus 15% of the weights, added to the weights.
///
/// It is deliberately conservative and deliberately *stated*: a reader can see exactly what was added
/// instead of trusting a number that appeared from nowhere. It is not a measurement of this engine's
/// overhead — that is what a real benchmark (Phase 45) would produce — and the surface says "estimated"
/// wherever it is shown.
pub const RUNTIME_ALLOWANCE_BYTES: u64 = 1_073_741_824;
/// Share of the weights added for runtime overhead, in percent.
pub const RUNTIME_OVERHEAD_PERCENT: u64 = 15;
/// Bytes per token assumed when the model's own context cost is unknown: 256 KiB per 1,000 tokens.
///
/// A middle figure for a quantized transformer's KV cache at a typical width. It is an assumption, which
/// is why the estimate it feeds is labelled an estimate and why the configured context is reported
/// beside it rather than folded away.
pub const BYTES_PER_CONTEXT_TOKEN: u64 = 256;

/// Estimate one binding's memory need.
///
/// `weights_bytes` is the provider's own report, `context_tokens` the context the owner or provider
/// configured. Both are optional, and an absent input shrinks what the estimate claims: with neither,
/// there is no estimate at all rather than a number made of assumptions.
pub fn estimated_need_bytes(
    weights_bytes: Option<u64>,
    context_tokens: Option<u64>,
) -> NeedEstimate {
    let Some(weights) = weights_bytes else {
        return NeedEstimate {
            weights_bytes,
            estimated_need_bytes: None,
            basis: NeedBasis::Nothing,
        };
    };
    let overhead = weights / 100 * RUNTIME_OVERHEAD_PERCENT.min(100);
    let context = context_tokens
        .map(|tokens| tokens.saturating_mul(BYTES_PER_CONTEXT_TOKEN) / 1_000)
        .unwrap_or(0);
    let basis = if context_tokens.is_some() {
        NeedBasis::ReportedSizeAndContext
    } else {
        NeedBasis::ReportedSizeOnly
    };
    NeedEstimate {
        weights_bytes,
        estimated_need_bytes: Some(
            weights
                .saturating_add(overhead)
                .saturating_add(RUNTIME_ALLOWANCE_BYTES)
                .saturating_add(context),
        ),
        basis,
    }
}

/// Whether an estimate fits what the machine has free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// The estimate fits the memory available now, with the reported size known.
    Fits,
    /// The estimate is larger than what is available now.
    Exceeds {
        needed_bytes: u64,
        available_bytes: u64,
    },
    /// Either the need or the availability is unknown, so neither answer is claimed.
    Unknown,
}

impl Fit {
    /// Stable code used in records and diagnostics.
    pub fn code(self) -> &'static str {
        match self {
            Fit::Fits => "library.fit.fits",
            Fit::Exceeds { .. } => "library.fit.exceeds",
            Fit::Unknown => "library.fit.unknown",
        }
    }

    /// True only when the estimate was compared and fit.
    pub fn is_fits(self) -> bool {
        self == Fit::Fits
    }
}

/// Compare an estimate with what the machine has free right now.
pub fn fit(need: &NeedEstimate, memory: &MemoryFacts) -> Fit {
    match (need.estimated_need_bytes, memory.available_bytes) {
        (Some(needed), Some(available)) if needed <= available => Fit::Fits,
        (Some(needed), Some(available)) => Fit::Exceeds {
            needed_bytes: needed,
            available_bytes: available,
        },
        _ => Fit::Unknown,
    }
}

/// What one filesystem holds, for the directory a caller asks about.
///
/// A download needs headroom on the volume the model store lives on: reporting a model's size without
/// reporting whether it fits is the kind of number that looks helpful and is not. Both figures are
/// optional, and a path this build cannot ask about stays unknown rather than becoming zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskFacts {
    /// Bytes a new file could claim on the volume containing the path.
    pub available_bytes: Option<u64>,
    /// The volume's size.
    pub total_bytes: Option<u64>,
    /// Where the figures came from.
    pub source: MemorySource,
}

impl DiskFacts {
    /// Facts for a path this build could not ask about.
    pub fn unavailable(reason: &'static str) -> Self {
        Self {
            available_bytes: None,
            total_bytes: None,
            source: MemorySource::Unavailable(reason),
        }
    }

    /// Facts a caller already holds (a fixture, a test, a future adapter).
    pub fn known(available_bytes: Option<u64>, total_bytes: Option<u64>) -> Self {
        Self {
            available_bytes,
            total_bytes,
            source: MemorySource::OperatingSystem,
        }
    }

    /// True when the free-space figure is known.
    pub fn is_known(&self) -> bool {
        self.available_bytes.is_some()
    }

    /// Read the volume that holds `path` once.
    pub fn for_path(path: &std::path::Path) -> Self {
        platform::disk_for(path)
    }
}

/// True when `needed` bytes fit in what `disk` reports, with `headroom` bytes kept free.
///
/// An unknown availability is [`Fit::Unknown`], never `Fits`: a download that cannot be predicted must
/// ask rather than assume.
pub fn fits_on_disk(needed: u64, disk: &DiskFacts, headroom: u64) -> Fit {
    match disk.available_bytes {
        Some(available) => {
            let required = needed.saturating_add(headroom);
            if required <= available {
                Fit::Fits
            } else {
                Fit::Exceeds {
                    needed_bytes: required,
                    available_bytes: available,
                }
            }
        }
        None => Fit::Unknown,
    }
}

/// The platform-specific read, kept in one place so every other file stays testable.
mod platform {
    use super::{MemoryFacts, MemorySource};

    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn memory() -> MemoryFacts {
        let Ok(text) = std::fs::read_to_string("/proc/meminfo") else {
            return MemoryFacts::unavailable("the operating system did not report its memory");
        };
        match super::parse_meminfo(&text) {
            Some(report) => MemoryFacts {
                available_bytes: report.available,
                total_bytes: report.total,
                source: MemorySource::OperatingSystem,
            },
            None => MemoryFacts::unavailable("the memory report could not be read"),
        }
    }

    #[cfg(windows)]
    pub fn memory() -> MemoryFacts {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: `status` is a plain old-data struct with its length field set, which is exactly what
        // the API documents, and the call writes only into it.
        unsafe {
            let mut status: MEMORYSTATUSEX = std::mem::zeroed();
            status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            if GlobalMemoryStatusEx(&mut status) == 0 {
                return MemoryFacts::unavailable("the operating system did not report its memory");
            }
            MemoryFacts {
                available_bytes: Some(status.ullAvailPhys),
                total_bytes: Some(status.ullTotalPhys),
                source: MemorySource::OperatingSystem,
            }
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
    pub fn memory() -> MemoryFacts {
        MemoryFacts::unavailable("this build does not read memory on this platform")
    }

    /// This machine's device memory, when the driver exposes it.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn device_memory() -> super::DeviceMemoryFacts {
        match super::read_amdgpu_vram() {
            Some((total, available)) => {
                super::DeviceMemoryFacts::known(Some(total), Some(available))
            }
            None => super::DeviceMemoryFacts::unavailable(
                "this machine exposes no device memory counters",
            ),
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    pub fn device_memory() -> super::DeviceMemoryFacts {
        super::DeviceMemoryFacts::unavailable(
            "device memory is only read on Linux, through the kernel's own counters",
        )
    }

    /// Free space on the volume holding `path`.
    #[cfg(unix)]
    pub fn disk_for(path: &std::path::Path) -> super::DiskFacts {
        use std::os::unix::ffi::OsStrExt;
        // The figures belong to a filesystem, so ask about the directory the file lives in.
        let directory = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        let Ok(c_path) = std::ffi::CString::new(directory.as_os_str().as_bytes()) else {
            return super::DiskFacts::unavailable(
                "the path cannot be expressed for the system call",
            );
        };
        // SAFETY: `stat` is a plain old-data struct and the syscall fills it completely on success.
        unsafe {
            let mut stat: libc::statvfs = std::mem::zeroed();
            if libc::statvfs(c_path.as_ptr(), &mut stat) != 0 {
                return super::DiskFacts::unavailable(
                    "the system did not report the volume's space",
                );
            }
            let unit = stat.f_frsize as u64;
            super::DiskFacts {
                available_bytes: Some((stat.f_bavail as u64).saturating_mul(unit)),
                total_bytes: Some((stat.f_blocks as u64).saturating_mul(unit)),
                source: super::MemorySource::OperatingSystem,
            }
        }
    }

    #[cfg(windows)]
    pub fn disk_for(path: &std::path::Path) -> super::DiskFacts {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut available: u64 = 0;
        let mut total: u64 = 0;
        let mut free: u64 = 0;
        // SAFETY: the path is nul-terminated and the three out-pointers are valid for the call.
        let ok =
            unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
        if ok == 0 {
            return super::DiskFacts::unavailable("the system did not report the volume's space");
        }
        super::DiskFacts {
            available_bytes: Some(available),
            total_bytes: Some(total),
            source: super::MemorySource::OperatingSystem,
        }
    }

    #[cfg(not(any(unix, windows)))]
    pub fn disk_for(_path: &std::path::Path) -> super::DiskFacts {
        super::DiskFacts::unavailable("this build does not read disk space on this platform")
    }
}

/// The two figures a `/proc/meminfo` report carries, by name.
///
/// Named rather than positional: the two numbers are a byte-swap away from each other, and confusing
/// them would tell the owner that everything installed is free to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meminfo {
    /// `MemAvailable`, what a new process could claim now.
    pub available: Option<u64>,
    /// `MemTotal`, what is installed.
    pub total: Option<u64>,
}

/// Read the two figures out of `/proc/meminfo`.
///
/// Separated from the file read so the parsing is testable without a real machine, and so a kernel that
/// does not expose `MemAvailable` (pre-3.14) reports a total and no available figure instead of being
/// answered with a guess.
pub fn parse_meminfo(text: &str) -> Option<Meminfo> {
    let mut total = None;
    let mut available = None;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(name) = fields.next() else { continue };
        let Some(value) = fields.next() else { continue };
        let Ok(kibibytes) = value.parse::<u64>() else {
            continue;
        };
        match name {
            "MemTotal:" => total = Some(kibibytes.saturating_mul(1024)),
            "MemAvailable:" => available = Some(kibibytes.saturating_mul(1024)),
            _ => {}
        }
    }
    if total.is_none() && available.is_none() {
        None
    } else {
        Some(Meminfo { available, total })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_memory_figures_are_read_separately_and_never_confused() {
        // The rule this module exists for: installed memory is not usable memory. A machine with plenty
        // installed and almost nothing free cannot host a large model right now.
        let text = "MemTotal:       32768000 kB\nMemFree:         1000000 kB\nMemAvailable:     700000 kB\nBuffers:               0 kB\n";
        let report = parse_meminfo(text).expect("the report parses");
        assert_eq!(report.total, Some(32_768_000 * 1024));
        assert_eq!(report.available, Some(700_000 * 1024));
        let memory = MemoryFacts::known(report.available, report.total);
        assert!(memory.is_known());
        // A model estimated at 8 GiB does not fit in 700 MiB, whatever is installed.
        let need = estimated_need_bytes(Some(7_000_000_000), Some(8_192));
        assert!(matches!(fit(&need, &memory), Fit::Exceeds { .. }));
    }

    #[test]
    fn an_old_kernel_without_mem_available_reports_a_total_and_no_guess() {
        let text = "MemTotal:        2048000 kB\nMemFree:          100000 kB\n";
        let report = super::parse_meminfo(text).expect("the report parses");
        assert_eq!(report.total, Some(2_048_000 * 1024));
        assert_eq!(report.available, None, "an absent figure stays absent");
        let memory = MemoryFacts::known(report.available, report.total);
        assert!(!memory.is_known());
        assert_eq!(
            fit(&estimated_need_bytes(Some(1_000_000_000), None), &memory),
            Fit::Unknown,
            "without an available figure nothing is claimed"
        );
    }

    #[test]
    fn a_report_that_says_nothing_useful_is_not_parsed_into_zero() {
        assert!(super::parse_meminfo("").is_none());
        assert!(super::parse_meminfo("Something: else\n").is_none());
        // A malformed value does not become zero, which would read as "nothing available".
        assert_eq!(
            super::parse_meminfo("MemTotal: not-a-number kB\nMemAvailable: 512 kB\n"),
            Some(Meminfo {
                available: Some(512 * 1024),
                total: None
            })
        );
    }

    #[test]
    fn an_estimate_says_what_it_covers_and_shrinks_when_its_inputs_are_missing() {
        let both = estimated_need_bytes(Some(4_000_000_000), Some(8_192));
        assert_eq!(both.basis, NeedBasis::ReportedSizeAndContext);
        let value = both.estimated_need_bytes.expect("an estimate");
        // weights + 15% + one GiB + context, and never more than the sum of its parts.
        assert!(value > 4_000_000_000);
        assert!(
            value
                < 4_000_000_000
                    + 4_000_000_000 / 100 * 15
                    + RUNTIME_ALLOWANCE_BYTES
                    + 3 * 1024 * 1024
        );

        let size_only = estimated_need_bytes(Some(4_000_000_000), None);
        assert_eq!(size_only.basis, NeedBasis::ReportedSizeOnly);
        assert!(
            size_only.estimated_need_bytes < both.estimated_need_bytes,
            "a smaller input set cannot produce a larger estimate"
        );

        let nothing = estimated_need_bytes(None, Some(8_192));
        assert_eq!(nothing.basis, NeedBasis::Nothing);
        assert_eq!(nothing.estimated_need_bytes, None);
        assert_eq!(
            fit(&nothing, &MemoryFacts::known(Some(u64::MAX), None)),
            Fit::Unknown
        );
    }

    #[test]
    fn an_unsupported_platform_says_why_rather_than_returning_zero() {
        let facts = MemoryFacts::unavailable("this build does not read memory here");
        assert_eq!(facts.available_bytes, None);
        assert_eq!(facts.total_bytes, None);
        assert_eq!(facts.source.code(), "memory.unavailable");
        assert!(facts.source.detail().is_some());
        assert!(!facts.is_known());
    }

    #[test]
    fn a_reading_on_a_supported_platform_is_bounded_and_honest() {
        // The real read on this machine: either the operating system answered, or the reason is stated.
        // No platform-specific value is asserted, and nothing panics — which is the contract a view needs.
        let facts = MemoryFacts::now();
        match facts.source {
            MemorySource::OperatingSystem => {
                assert!(facts.total_bytes.is_some());
                if let (Some(available), Some(total)) = (facts.available_bytes, facts.total_bytes) {
                    assert!(available <= total, "available cannot exceed installed");
                }
            }
            MemorySource::Unavailable(reason) => assert!(!reason.is_empty()),
        }
    }

    #[test]
    fn disk_headroom_is_reported_separately_from_the_volume_and_never_assumed() {
        // A download needs room for the file *plus* the space the engine keeps free while it works.
        let disk = DiskFacts::known(Some(10_000_000_000), Some(500_000_000_000));
        assert!(fits_on_disk(4_000_000_000, &disk, 1_000_000_000).is_fits());
        assert!(matches!(
            fits_on_disk(9_500_000_000, &disk, 1_000_000_000),
            Fit::Exceeds { .. }
        ));
        // An unknown volume is unknown, not "fits" and not "full".
        let unknown = DiskFacts::unavailable("fixture");
        assert_eq!(fits_on_disk(1, &unknown, 0), Fit::Unknown);
        assert!(!unknown.is_known());
    }

    #[test]
    fn a_real_disk_reading_is_bounded_and_honest() {
        // The volume holding the temporary directory on this machine: either the system answered, or the
        // reason is stated. No machine-specific value is asserted.
        let facts = DiskFacts::for_path(&std::env::temp_dir());
        match facts.source {
            MemorySource::OperatingSystem => {
                if let (Some(available), Some(total)) = (facts.available_bytes, facts.total_bytes) {
                    assert!(available <= total);
                }
            }
            MemorySource::Unavailable(reason) => assert!(!reason.is_empty()),
        }
        // A path that does not exist still belongs to a volume; asking must not panic.
        let _ = DiskFacts::for_path(std::path::Path::new("/nonexistent/rc-probe/model"));
    }
}

/// Memory a graphics device can offer, and how much of it is free right now.
///
/// A dedicated card is the fast tier of a runner's memory, not its ceiling: an engine that finds a
/// window too large for the device spills the rest onto the CPU, and that is a legitimate way to use
/// this machine. The two figures exist so a recommendation can spend both tiers instead of treating
/// the device as the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeviceMemoryFacts {
    pub total_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub source: MemorySource,
}

impl DeviceMemoryFacts {
    /// Facts for a machine this build cannot ask about, with the reason.
    pub fn unavailable(reason: &'static str) -> Self {
        Self {
            total_bytes: None,
            available_bytes: None,
            source: MemorySource::Unavailable(reason),
        }
    }

    /// Facts a caller already holds (a fixture, a test, a different platform adapter).
    pub fn known(total_bytes: Option<u64>, available_bytes: Option<u64>) -> Self {
        Self {
            total_bytes,
            available_bytes,
            source: MemorySource::OperatingSystem,
        }
    }

    /// Read this machine's device memory once, when the placement is known.
    ///
    /// Only the AMD `amdgpu` counters are read: they are per-device files the kernel maintains, they
    /// need no driver interaction and no sampling, and NVIDIA's equivalent requires running a tool
    /// that may not exist. A device that cannot be asked is reported as unknown rather than assumed.
    pub fn now() -> Self {
        platform::device_memory()
    }
}

/// The two figures `amdgpu` maintains for one device, read from its own sysfs files.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn read_amdgpu_vram() -> Option<(u64, u64)> {
    let entries = std::fs::read_dir("/sys/class/drm").ok()?;
    for entry in entries.flatten() {
        let path = entry.path().join("device");
        let Ok(total) = std::fs::read_to_string(path.join("mem_info_vram_total")) else {
            continue;
        };
        let Ok(used) = std::fs::read_to_string(path.join("mem_info_vram_used")) else {
            continue;
        };
        let (Ok(total), Ok(used)) = (total.trim().parse::<u64>(), used.trim().parse::<u64>())
        else {
            continue;
        };
        // A device reporting no memory is not a device to plan against.
        if total == 0 {
            continue;
        }
        return Some((total, total.saturating_sub(used.min(total))));
    }
    None
}

#[cfg(test)]
mod device_tests {
    use super::*;

    #[test]
    fn a_known_device_reports_what_is_free_and_an_unknown_one_claims_nothing() {
        let known =
            DeviceMemoryFacts::known(Some(8 * 1024 * 1024 * 1024), Some(1024 * 1024 * 1024));
        assert_eq!(known.available_bytes, Some(1024 * 1024 * 1024));
        let unknown = DeviceMemoryFacts::unavailable("no device counters on this platform");
        assert_eq!(unknown.available_bytes, None);
        assert_eq!(unknown.total_bytes, None);
        assert!(matches!(unknown.source, MemorySource::Unavailable(_)));
    }

    #[test]
    fn a_real_device_reading_is_bounded_and_honest() {
        // Whichever this machine is, the answer is either measured or explained — never invented and
        // never assumed to be a limit.
        let facts = DeviceMemoryFacts::now();
        match facts.source {
            MemorySource::OperatingSystem => {
                let (total, available) = (facts.total_bytes, facts.available_bytes);
                assert!(total.is_some() && available.is_some());
                assert!(available.unwrap() <= total.unwrap());
            }
            MemorySource::Unavailable(reason) => assert!(!reason.is_empty()),
        }
    }
}
