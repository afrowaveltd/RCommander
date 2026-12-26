//! Drives / volumes and free space.
//!
//! The model is deliberately platform-neutral: a [`Volume`] is a root path with
//! a label and a kind. Linux and Android collect them from `/proc/mounts`,
//! Windows from the drive letters `A:`–`Z:`.

use std::path::{Path, PathBuf};

/// What sort of volume a root path represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeKind {
    Fixed,
    Removable,
    Network,
    Optical,
    Virtual,
    Unknown,
}

/// One selectable root of the file system.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub root: PathBuf,
    pub label: String,
    pub kind: VolumeKind,
}

impl Volume {
    pub fn new(root: impl Into<PathBuf>, label: impl Into<String>, kind: VolumeKind) -> Self {
        Volume {
            root: root.into(),
            label: label.into(),
            kind,
        }
    }

    /// Short text shown on a drive button.
    pub fn display_name(&self) -> String {
        if self.label.is_empty() {
            self.root.to_string_lossy().to_string()
        } else {
            self.label.clone()
        }
    }

    pub fn is_removable(&self) -> bool {
        matches!(self.kind, VolumeKind::Removable | VolumeKind::Optical)
    }

    /// Free and total bytes of the volume containing `root`.
    pub fn space(&self) -> Option<Space> {
        free_space(&self.root)
    }
}

/// Free/total space of one file system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Space {
    pub total: u64,
    pub available: u64,
}

impl Space {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.available)
    }

    /// Used share in percent (0-100).
    pub fn used_percent(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.used() as f64 / self.total as f64 * 100.0) as f32
        }
    }
}

/// The current user's home directory, if known.
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        win_home_dir()
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
    }
}

#[cfg(windows)]
fn win_home_dir() -> Option<PathBuf> {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let p = PathBuf::from(profile);
        if p.is_dir() {
            return Some(p);
        }
    }
    match (std::env::var_os("HOMEDRIVE"), std::env::var_os("HOMEPATH")) {
        (Some(drive), Some(path)) => {
            let mut p = PathBuf::from(drive);
            p.push(path);
            if p.is_dir() { Some(p) } else { None }
        }
        _ => None,
    }
}

/// Enumerate the volumes the user can open.
pub fn volumes() -> Vec<Volume> {
    #[cfg(target_os = "windows")]
    {
        // Query the system drive-letter bitmask instead of checking whether
        // each root exists. A disconnected network mapping or an empty optical
        // drive can be a valid selectable Windows volume even when exists()
        // returns false (or blocks on a slow network connection).
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetLogicalDrives() -> u32;
        }
        // SAFETY: GetLogicalDrives takes no arguments and returns a bitmask.
        let mask = unsafe { GetLogicalDrives() };
        let mut out = Vec::new();
        for letter in b'A'..=b'Z' {
            if mask & (1u32 << (letter - b'A')) == 0 {
                continue;
            }
            let root = format!("{}:\\", letter as char);
            let kind = match win_get_drive_type(letter) {
                2 => VolumeKind::Removable,
                3 => VolumeKind::Fixed,
                4 => VolumeKind::Network,
                5 => VolumeKind::Optical,
                6 => VolumeKind::Virtual,
                _ => VolumeKind::Unknown,
            };
            let name = win_volume_label(Path::new(&root));
            let label = if name.is_empty() { root.clone() } else { name };
            out.push(Volume::new(PathBuf::from(&root), label, kind));
        }
        out
    }
    #[cfg(not(target_os = "windows"))]
    {
        linux_inventory()
            .into_iter()
            .map(|(volume, _selectable)| volume)
            .collect()
    }
}

#[cfg_attr(windows, allow(dead_code))]
/// The Linux mount inventory, each entry paired with whether the selector may offer it.
///
/// One function produces both answers so the volume the panel opens and the volume the selector
/// lists can never disagree about which mount they mean: the bug this replaces decided membership
/// from the display label, which is why an unlabelled disk was in the inventory and absent from the
/// list. Membership now comes from [`crate::mounts::MountEntry::selectable`] — filesystem type and
/// mount point — and the label is only ever shown.
///
/// `parts` is the same computation over an explicit inventory, so the fixtures can assert the
/// selector without depending on the machine running the test.
#[cfg(any(target_os = "linux", target_os = "android", test))]
pub(crate) fn inventory_of(
    entries: &[crate::mounts::MountEntry],
    label_for: impl Fn(&crate::mounts::MountEntry) -> String,
) -> Vec<(Volume, bool)> {
    let mut out: Vec<(Volume, bool)> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    fn push(
        out: &mut Vec<(Volume, bool)>,
        volume: Volume,
        selectable: bool,
        seen: &mut Vec<PathBuf>,
    ) {
        // A mount point is the identity. Two lines naming the same place describe one place; two
        // places on one device are two places, and collapsing them would hide a real mount.
        let key = std::fs::canonicalize(&volume.root).unwrap_or_else(|_| volume.root.clone());
        if seen.contains(&key) {
            return;
        }
        seen.push(key);
        out.push((volume, selectable));
    }
    for entry in entries {
        push(
            &mut out,
            Volume::new(entry.mount.clone(), label_for(entry), entry.kind()),
            entry.selectable(),
            &mut seen,
        );
    }
    // The root filesystem is not always in the inventory a container publishes, and a file manager
    // with no root would be unable to navigate anywhere.
    if !out.iter().any(|(volume, _)| volume.root == Path::new("/")) {
        push(
            &mut out,
            Volume::new("/", String::new(), VolumeKind::Fixed),
            true,
            &mut seen,
        );
    }
    out.sort_by(|(a, _), (b, _)| {
        let rank = |kind: VolumeKind| match kind {
            VolumeKind::Fixed => 0,
            VolumeKind::Removable => 1,
            VolumeKind::Optical => 2,
            VolumeKind::Network => 3,
            VolumeKind::Virtual => 4,
            VolumeKind::Unknown => 5,
        };
        rank(a.kind)
            .cmp(&rank(b.kind))
            .then_with(|| a.root.cmp(&b.root))
    });
    out
}

/// The kernel's current mount inventory, preferring the richer format.
#[cfg(not(target_os = "windows"))]
fn mounted_now() -> Vec<crate::mounts::MountEntry> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .map(|text| crate::mounts::parse_mountinfo(&text))
        .ok()
        .filter(|entries| !entries.is_empty())
        .or_else(|| {
            std::fs::read_to_string("/proc/mounts")
                .ok()
                .map(|text| crate::mounts::parse_mounts(&text))
        })
        .unwrap_or_default()
}

#[cfg(not(target_os = "windows"))]
fn linux_inventory() -> Vec<(Volume, bool)> {
    let entries = mounted_now();
    let mut inventory = inventory_of(&entries, |entry| volume_label(&entry.source, &entry.mount));
    // Android external storage is reported by the platform rather than by the mount table.
    for candidate in ["/storage/emulated/0", "/sdcard"] {
        let path = PathBuf::from(candidate);
        if path.is_dir() && !inventory.iter().any(|(volume, _)| volume.root == path) {
            inventory.push((
                Volume::new(path, candidate.to_string(), VolumeKind::Removable),
                true,
            ));
        }
    }
    inventory
}

#[cfg(windows)]
fn win_get_drive_type(letter: u8) -> u32 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDriveTypeW(lp_root_path_name: *const u16) -> u32;
    }
    let mut path: Vec<u16> = format!("{}:\\", letter as char).encode_utf16().collect();
    path.push(0);
    // SAFETY: NUL-terminated wide string, valid for the duration of the call.
    unsafe { GetDriveTypeW(path.as_ptr()) }
}

/// The human label of the volume that contains `mount`.
///
/// Linux keeps labels in `/dev/disk/by-label`, Windows answers through
/// `GetVolumeInformationW`; when neither knows the volume the mount path is returned, so
/// the selector always has something to show.
pub fn volume_label(device_or_mount: &str, mount: &Path) -> String {
    #[cfg(target_os = "windows")]
    {
        let _ = (device_or_mount, mount);
        win_volume_label(mount)
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(label) = linux_label(device_or_mount) {
            return label;
        }
        let _ = mount;
        String::new()
    }
}

/// Look a device up in `/dev/disk/by-label` (a directory of symlinks).
#[cfg(not(target_os = "windows"))]
fn linux_label(device: &str) -> Option<String> {
    if !device.starts_with('/') {
        return None;
    }
    let target = std::fs::canonicalize(device).ok()?;
    let entries = std::fs::read_dir("/dev/disk/by-label").ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if std::fs::canonicalize(&path).ok()? != target {
            continue;
        }
        let name = path.file_name()?.to_string_lossy().to_string();
        // `by-label` escapes spaces and other characters with `\x20`.
        return Some(unescape_label(&name));
    }
    None
}

/// Decode the `\xNN` escapes `udev` uses in `by-label` names.
#[cfg(not(target_os = "windows"))]
fn unescape_label(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\' && index + 3 < bytes.len() && bytes[index + 1] == b'x' {
            let hex = std::str::from_utf8(&bytes[index + 2..index + 4]).ok();
            if let Some(value) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(value);
                index += 4;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

#[cfg(target_os = "windows")]
fn win_volume_label(root: &Path) -> String {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumeInformationW(
            lp_root_path_name: *const u16,
            lp_volume_name_buffer: *mut u16,
            n_volume_name_size: u32,
            lp_volume_serial_number: *mut u32,
            lp_maximum_component_length: *mut u32,
            lp_file_system_flags: *mut u32,
            lp_file_system_name_buffer: *mut u16,
            n_file_system_name_size: u32,
        ) -> i32;
    }
    let mut root: Vec<u16> = root.as_os_str().to_string_lossy().encode_utf16().collect();
    if !root.last().is_some_and(|ch| *ch == '\\' as u16) {
        root.push('\\' as u16);
    }
    root.push(0);
    let mut name = [0u16; 256];
    // SAFETY: both buffers are valid for their lengths and the root path is NUL-terminated.
    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            name.as_mut_ptr(),
            name.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return String::new();
    }
    let len = name.iter().position(|ch| *ch == 0).unwrap_or(name.len());
    String::from_utf16_lossy(&name[..len]).trim().to_string()
}

/// The list shown in the panel's volume selector.
///
/// On Linux this is the mount inventory minus the machine's plumbing, decided from the filesystem
/// type and the mount point — never from the label, which is why an unlabelled data disk is now
/// offered. On Windows every non-virtual drive letter is offered, as before.
pub fn pickable_volumes() -> Vec<Volume> {
    #[cfg(not(target_os = "windows"))]
    {
        linux_inventory()
            .into_iter()
            .filter(|(_, selectable)| *selectable)
            .map(|(volume, _)| volume)
            .collect()
    }
    #[cfg(target_os = "windows")]
    {
        volumes()
            .into_iter()
            .filter(|volume| volume.kind != VolumeKind::Virtual)
            .collect()
    }
}

/// How long a selector reading is reused before it is measured again.
///
/// The selector's entries carry free space, and asking a network mount for its free space can block
/// until that mount answers or times out. Measuring once every few seconds instead of once per
/// rendered frame is what keeps one unreachable share from stalling the window; the interval is
/// short enough that plugging in a disk is noticed without pressing anything.
pub const SELECTOR_TTL: std::time::Duration = std::time::Duration::from_secs(3);

/// A selector reading and when it was taken.
///
/// Kept as a value rather than a global so the refresh policy can be tested without waiting for a
/// clock: the caller decides when to measure.
#[derive(Debug, Default)]
pub struct VolumeCache {
    entries: Option<(Vec<(Volume, String)>, std::time::Instant)>,
}

impl VolumeCache {
    /// The entries, measured now if this cache is empty or stale.
    pub fn get(&mut self, now: std::time::Instant) -> &[(Volume, String)] {
        let stale = self
            .entries
            .as_ref()
            .is_none_or(|(_, measured)| now.duration_since(*measured) >= SELECTOR_TTL);
        if stale {
            self.entries = Some((selector_entries(), now));
        }
        self.entries
            .as_ref()
            .map(|(entries, _)| entries.as_slice())
            .unwrap_or_default()
    }

    /// The entries already measured, without measuring anything.
    ///
    /// A rendering path uses this: it must never block, and showing the previous reading for one
    /// more frame is invisible, while showing nothing while a share times out is not.
    pub fn peek(&self) -> &[(Volume, String)] {
        self.entries
            .as_ref()
            .map(|(entries, _)| entries.as_slice())
            .unwrap_or_default()
    }

    /// Forget the reading, so the next [`Self::get`] measures again.
    pub fn invalidate(&mut self) {
        self.entries = None;
    }

    /// True when a reading exists and is younger than [`SELECTOR_TTL`].
    pub fn is_fresh(&self, now: std::time::Instant) -> bool {
        self.entries
            .as_ref()
            .is_some_and(|(_, measured)| now.duration_since(*measured) < SELECTOR_TTL)
    }
}

/// The volume a path belongs to, for the selector's current value.
pub fn volume_of(path: &Path) -> Option<Volume> {
    best_match(&volumes(), path)
}

/// Stable identity of the filesystem volume that actually contains `path`.
///
/// This is the observed evidence stored as a library's `volume_fingerprint`.
/// Unix uses the filesystem device number, which distinguishes nested mounts
/// (for example `/mnt/data` and a sub-volume mounted below it). Windows uses
/// the volume GUID of the mount containing the path, falling back to the
/// volume serial number. The identity is only comparable on the same machine.
pub fn volume_identity(path: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(path).ok()?;
        Some(format!("unix-dev:{}", metadata.dev()))
    }
    #[cfg(windows)]
    {
        win_volume_identity(path)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// True when both existing paths are on the same filesystem volume.
///
/// Returns false when either path cannot be identified, so callers fail closed
/// instead of accepting a neighbouring path by its textual prefix.
pub fn same_volume(first: &Path, second: &Path) -> bool {
    match (volume_identity(first), volume_identity(second)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

#[cfg(windows)]
fn win_volume_identity(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumePathNameW(
            lpsz_file_name: *const u16,
            lpsz_volume_path_name: *mut u16,
            cch_buffer_length: u32,
        ) -> i32;
        fn GetVolumeNameForVolumeMountPointW(
            lpsz_volume_mount_point: *const u16,
            lpsz_volume_name: *mut u16,
            cch_buffer_length: u32,
        ) -> i32;
        fn GetVolumeInformationW(
            lp_root_path_name: *const u16,
            lp_volume_name_buffer: *mut u16,
            n_volume_name_size: u32,
            lp_volume_serial_number: *mut u32,
            lp_maximum_component_length: *mut u32,
            lp_file_system_flags: *mut u32,
            lp_file_system_name_buffer: *mut u16,
            n_file_system_name_size: u32,
        ) -> i32;
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut mount = [0u16; 1024];
    // SAFETY: `wide` is NUL-terminated and `mount` is a valid writable buffer.
    let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) };
    if ok == 0 {
        return None;
    }
    let mut name = [0u16; 1024];
    // SAFETY: `mount` is NUL-terminated by the API and `name` is valid for its length.
    let named = unsafe {
        GetVolumeNameForVolumeMountPointW(mount.as_ptr(), name.as_mut_ptr(), name.len() as u32)
    };
    if named != 0 {
        let len = name.iter().position(|ch| *ch == 0).unwrap_or(name.len());
        if len > 0 {
            let volume = String::from_utf16_lossy(&name[..len]);
            return Some(format!("win-volume:{volume}"));
        }
    }
    let mut serial: u32 = 0;
    // SAFETY: `mount` is NUL-terminated; all optional buffers are null.
    let ok = unsafe {
        GetVolumeInformationW(
            mount.as_ptr(),
            std::ptr::null_mut(),
            0,
            &mut serial,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
    if ok == 0 {
        return None;
    }
    Some(format!("win-serial:{serial:08x}"))
}

/// The volume whose root contains `path`, choosing the longest applicable root.
///
/// A nested mount is a different volume from the one it sits inside, so `/mnt/DATA` must win over
/// `/` for a path beneath it. Comparing the *components* rather than the string prefix also keeps
/// `/mnt/data2` from being read as part of `/mnt/data`, which a byte-prefix test would allow.
pub fn best_match(volumes: &[Volume], path: &Path) -> Option<Volume> {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    volumes
        .iter()
        .filter(|volume| {
            let root = std::fs::canonicalize(&volume.root).unwrap_or_else(|_| volume.root.clone());
            canonical.starts_with(&root)
        })
        .max_by_key(|volume| volume.root.components().count())
        .cloned()
}

/// The selector entries with their free space, removable media first.
///
/// A disk you just plugged in is the one you are looking for, so it goes on top; the free
/// space next to the name answers "do I have room for this copy?" without opening anything.
pub fn selector_entries() -> Vec<(Volume, String)> {
    let mut volumes = pickable_volumes();
    volumes.sort_by(|a, b| {
        let rank = |kind: VolumeKind| match kind {
            VolumeKind::Removable => 0,
            VolumeKind::Optical => 1,
            VolumeKind::Network => 2,
            VolumeKind::Fixed => 3,
            VolumeKind::Virtual => 4,
            VolumeKind::Unknown => 5,
        };
        rank(a.kind)
            .cmp(&rank(b.kind))
            .then_with(|| a.root.cmp(&b.root))
    });
    volumes
        .into_iter()
        .map(|volume| {
            let base = selector_label(&volume);
            let free = volume.space().map(|space| space.available);
            let label = match free {
                Some(free) if free > 0 => {
                    format!("{base}  —  {}", crate::format::format_size_bytes(free))
                }
                _ => base,
            };
            (volume, label)
        })
        .collect()
}

/// Text for the volume selector: `C: System` on Windows, `DATA (on /mnt/data)` elsewhere.
pub fn selector_label(volume: &Volume) -> String {
    let name = volume.label.trim();
    #[cfg(target_os = "windows")]
    {
        let letter = volume.root.to_string_lossy().chars().next().unwrap_or('?');
        if name.is_empty() || name.eq_ignore_ascii_case(&volume.root.to_string_lossy()) {
            format!("{letter}:")
        } else {
            format!("{letter}: {name}")
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        if name.is_empty() || name == volume.root.to_string_lossy() {
            volume.root.display().to_string()
        } else {
            format!("{name} ({})", volume.root.display())
        }
    }
}

/// Free space of the file system containing `path`.
pub fn free_space(path: &Path) -> Option<Space> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let c = CString::new(path.as_os_str().as_bytes()).ok()?;
        // SAFETY: valid NUL-terminated path; statvfs fills the struct on success.
        unsafe {
            let mut st: libc::statvfs = std::mem::zeroed();
            if libc::statvfs(c.as_ptr(), &mut st) != 0 {
                return None;
            }
            let block = st.f_frsize as u64;
            Some(Space {
                total: block.saturating_mul(st.f_blocks as u64),
                available: block.saturating_mul(st.f_bavail as u64),
            })
        }
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetDiskFreeSpaceExW(
                lpDirectoryName: *const u16,
                lpFreeBytesAvailable: *mut u64,
                lpTotalNumberOfBytes: *mut u64,
                lpTotalNumberOfFreeBytes: *mut u64,
            ) -> i32;
        }
        let mut wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().collect();
        wide.push(0);
        let mut available: u64 = 0;
        let mut total: u64 = 0;
        let mut free: u64 = 0;
        // SAFETY: out-parameters point to valid, properly aligned locals.
        let ok =
            unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut available, &mut total, &mut free) };
        if ok == 0 {
            return None;
        }
        let _ = free;
        Some(Space { total, available })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// True when `path` is a file system root.
pub fn is_root(path: &Path) -> bool {
    path.parent().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_arithmetic() {
        let s = Space {
            total: 100,
            available: 25,
        };
        assert_eq!(s.used(), 75);
        assert!((s.used_percent() - 75.0).abs() < 0.01);
        assert_eq!(Space::default().used_percent(), 0.0);
        assert_eq!(
            Space {
                total: 0,
                available: 0
            }
            .used(),
            0
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn volumes_include_the_root() {
        let vols = volumes();
        assert!(!vols.is_empty(), "at least one volume must exist");
        assert!(
            vols.iter().any(|v| v.root == Path::new("/")),
            "root volume present: {:?}",
            vols.iter().map(|v| &v.root).collect::<Vec<_>>()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_volumes_use_drive_letter_roots() {
        let mounted = volumes();
        assert!(
            !mounted.is_empty(),
            "GetLogicalDrives should report at least the system drive"
        );
        for volume in mounted {
            let root = volume.root.to_string_lossy();
            let bytes = root.as_bytes();
            assert!(
                bytes.len() == 3
                    && bytes[0].is_ascii_alphabetic()
                    && bytes[1] == b':'
                    && bytes[2] == b'\\',
                "invalid Windows drive root: {root}"
            );
        }
    }

    #[test]
    fn display_names_and_removability() {
        let v = Volume::new("/media/usb", "USB", VolumeKind::Removable);
        assert_eq!(v.display_name(), "USB");
        assert!(v.is_removable());
        let f = Volume::new("/", "", VolumeKind::Fixed);
        assert_eq!(f.display_name(), "/");
        assert!(!f.is_removable());
        assert!(Volume::new("/mnt/cd", "CD", VolumeKind::Optical).is_removable());
    }

    #[cfg(unix)]
    #[test]
    fn free_space_reports_real_numbers_for_root() {
        let s = free_space(Path::new("/")).expect("statvfs on / must succeed");
        assert!(s.total > 0);
        assert!(s.available <= s.total);
        assert!(s.used_percent() >= 0.0 && s.used_percent() <= 100.0);
    }

    #[cfg(unix)]
    #[test]
    fn free_space_of_missing_path_is_none() {
        assert!(free_space(Path::new("/definitely/not/mounted/here")).is_none());
    }

    #[test]
    fn root_detection() {
        assert!(is_root(Path::new("/")));
        assert!(!is_root(Path::new("/tmp")));
    }

    #[test]
    fn home_directory_exists_when_reported() {
        if let Some(home) = home_dir() {
            assert!(home.is_dir(), "home dir should exist: {}", home.display());
        }
    }
}

#[cfg(all(test, unix))]
mod selector_tests {
    use super::*;

    /// A plausible Linux desktop mount table, written out so the selector can be asserted without
    /// depending on the machine running the test.
    ///
    /// Every entry here is unlabelled on purpose: the defect the owner reported was that the
    /// selector hid precisely those, and a fixture with labels would not have caught it.
    fn inventory() -> Vec<(Volume, bool)> {
        let entries = crate::mounts::parse_mountinfo(
            "\
20 1 8:2 / / rw - ext4 /dev/sda2 rw
21 20 0:5 / /proc rw - proc proc rw
22 20 0:6 / /sys rw - sysfs sysfs rw
23 20 0:7 / /dev rw - devtmpfs udev rw
24 20 8:3 / /home rw - ext4 /dev/sda3 rw
25 20 8:17 / /mnt/DATA rw - xfs /dev/sdb1 rw
26 20 8:33 / /mnt/VM2_SSD_500GB rw - btrfs /dev/nvme0n1p1 rw
27 20 253:2 / /media/user/Backup rw - ext4 /dev/mapper/vg-backup rw
28 20 0:41 / /run/media/user/USB\\040STICK rw - vfat /dev/sdc1 rw
29 20 0:60 / /mnt/remote rw - nfs4 fileserver:/export rw
30 20 0:61 / /home/user/server rw - fuse.sshfs sshfs rw
31 20 0:70 / /snap/core/1 ro - squashfs /dev/loop0 ro
32 20 0:80 / /boot/efi rw - vfat /dev/sda1 rw
33 20 8:17 / /mnt/DATA/subvol rw - btrfs /dev/sdb1 rw
",
        );
        // A fixture label function: the point of the test is that membership does not depend on it.
        inventory_of(&entries, |_entry| String::new())
    }

    fn offered() -> Vec<Volume> {
        inventory()
            .into_iter()
            .filter(|(_, selectable)| *selectable)
            .map(|(volume, _)| volume)
            .collect()
    }

    /// The owner's report, as an assertion: valid unlabelled storage stays visible.
    #[test]
    fn unlabelled_mounted_storage_is_offered() {
        let offered: Vec<String> = offered()
            .iter()
            .map(|volume| volume.root.display().to_string())
            .collect();
        for expected in [
            "/",
            "/home",
            "/mnt/DATA",
            "/mnt/DATA/subvol",
            "/mnt/VM2_SSD_500GB",
            "/media/user/Backup",
            "/run/media/user/USB STICK",
            "/mnt/remote",
            "/home/user/server",
        ] {
            assert!(
                offered.iter().any(|root| root == expected),
                "{expected} must be offered; offered {offered:?}"
            );
        }
    }

    /// The root filesystem is a volume the owner asked to see.
    #[test]
    fn the_root_filesystem_is_offered() {
        assert!(
            offered().iter().any(|volume| volume.root == Path::new("/")),
            "the system volume belongs in the selector"
        );
    }

    /// The machine's plumbing is not offered, and saying so is half of "keep it concise".
    #[test]
    fn system_and_package_mounts_are_not_offered() {
        let offered: Vec<String> = offered()
            .iter()
            .map(|volume| volume.root.display().to_string())
            .collect();
        for hidden in ["/proc", "/sys", "/dev", "/snap/core/1", "/boot/efi"] {
            assert!(
                !offered.iter().any(|root| root == hidden),
                "{hidden} must not be offered; offered {offered:?}"
            );
        }
    }

    /// Every offered volume reads as something identifiable, label or not.
    #[test]
    fn every_offered_volume_is_identifiable() {
        for volume in offered() {
            let text = selector_label(&volume);
            assert!(!text.is_empty(), "a volume always shows something");
            // The actual destination is always visible, which is what makes the row actionable.
            assert!(
                text.contains(&volume.root.display().to_string()),
                "{text} must name {}",
                volume.root.display()
            );
        }
        // A real label is preferred and shown beside the mount point.
        let labelled = Volume::new("/mnt/data", "DATA", VolumeKind::Fixed);
        let text = selector_label(&labelled);
        assert!(text.contains("DATA"), "{text}");
        #[cfg(not(windows))]
        assert!(text.contains("/mnt/data"), "{text}");
    }

    /// A label that happens to be the path is treated as no label rather than shown twice.
    #[test]
    fn a_path_shaped_label_is_not_mistaken_for_a_name() {
        let volume = Volume::new(
            "/mnt/VM2_SSD_500GB",
            "/mnt/VM2_SSD_500GB",
            VolumeKind::Fixed,
        );
        assert_eq!(selector_label(&volume), "/mnt/VM2_SSD_500GB");
        assert_eq!(volume.display_name(), "/mnt/VM2_SSD_500GB");
    }

    /// One device mounted at two places is two places, and neither is collapsed away.
    #[test]
    fn nested_and_repeated_mounts_of_one_device_both_survive() {
        let offered: Vec<String> = offered()
            .iter()
            .map(|volume| volume.root.display().to_string())
            .collect();
        assert!(offered.iter().any(|root| root == "/mnt/DATA"));
        assert!(offered.iter().any(|root| root == "/mnt/DATA/subvol"));
    }

    /// The longest applicable mount point decides the current volume, not a string prefix.
    #[test]
    fn the_current_volume_is_the_longest_matching_mount() {
        let volumes = vec![
            Volume::new("/", "", VolumeKind::Fixed),
            Volume::new("/mnt/data", "", VolumeKind::Removable),
            Volume::new("/mnt/data2", "", VolumeKind::Removable),
        ];
        let found = best_match(&volumes, Path::new("/mnt/data2/reports/q1.pdf"))
            .expect("a path under a mount belongs to it");
        assert_eq!(found.root, Path::new("/mnt/data2"));
        // A sibling whose name merely begins the same way is a different volume.
        let sibling = best_match(&volumes, Path::new("/mnt/data/reports"))
            .expect("a path under a mount belongs to it");
        assert_eq!(sibling.root, Path::new("/mnt/data"));
        // Anything else belongs to the root.
        let root = best_match(&volumes, Path::new("/etc/hosts")).expect("the root is a volume");
        assert_eq!(root.root, Path::new("/"));
        assert!(best_match(&[], Path::new("/etc/hosts")).is_none());
    }

    /// The shipped inventory and the shipped selector agree, and neither hides the root.
    #[test]
    fn the_live_inventory_contains_its_own_selector_list() {
        let all = volumes();
        let pickable = pickable_volumes();
        assert!(all.len() >= pickable.len());
        assert!(
            pickable.iter().any(|volume| volume.root == Path::new("/")),
            "the root is offered: {pickable:?}"
        );
        assert!(
            all.iter().any(|volume| volume.root == Path::new("/")),
            "the root is in the inventory"
        );
        // An unlabelled volume is never a virtual one by accident: `selectable` and `kind` are
        // decided from different facts and both must hold for the same mount.
        for volume in &pickable {
            assert_ne!(volume.kind, VolumeKind::Virtual, "{volume:?}");
        }
    }

    /// Windows keeps its drive letters and its existing selection rule.
    #[cfg(windows)]
    #[test]
    fn windows_drive_letters_remain_selectable() {
        let pickable = pickable_volumes();
        assert!(!pickable.is_empty(), "at least the system drive is offered");
        for volume in pickable {
            let root = volume.root.to_string_lossy();
            assert!(
                root.len() == 3 && root.ends_with(":\\"),
                "a drive root: {root}"
            );
            assert_ne!(volume.kind, VolumeKind::Virtual);
        }
    }
}

#[cfg(test)]
mod volume_cache_tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A cached reading is reused inside the interval and measured again after it.
    ///
    /// The point of the cache is that a slow network mount is asked once, not once per frame, and
    /// that a stale reading is never presented as the current one forever.
    #[test]
    fn a_reading_is_reused_until_it_is_stale() {
        let mut cache = VolumeCache::default();
        assert!(
            cache.peek().is_empty(),
            "nothing is shown before the first reading"
        );
        let start = Instant::now();
        let first = cache.get(start).len();
        assert!(cache.is_fresh(start));
        // A frame one millisecond later reuses the reading rather than measuring again.
        let again = cache.get(start + Duration::from_millis(1)).len();
        assert_eq!(first, again);
        assert!(cache.is_fresh(start + Duration::from_millis(1)));
        // Past the interval it is measured again, and the result is at least as complete.
        let late = start + SELECTOR_TTL + Duration::from_millis(1);
        assert!(!cache.is_fresh(late));
        assert!(
            !cache.get(late).is_empty(),
            "a fresh reading has at least the root"
        );
        // An explicit refresh forgets everything.
        cache.invalidate();
        assert!(cache.peek().is_empty());
        assert!(!cache.is_fresh(late));
    }

    /// The rendering path can read without measuring, which is what keeps one unreachable share
    /// from stalling a frame.
    #[test]
    fn peeking_never_measures() {
        let mut cache = VolumeCache::default();
        for _ in 0..3 {
            assert!(cache.peek().is_empty());
        }
        let now = Instant::now();
        let measured = cache.get(now).len();
        assert_eq!(cache.peek().len(), measured);
    }
}

/// Expand a leading `~` in a user-typed path.
///
/// The dialog hints at `~/.ssh/id_ed25519`, so people type exactly that; the operating system
/// does not expand it for us, and a private key that "does not exist" is a confusing way to learn
/// that. Only a leading `~` (alone or followed by a separator) is expanded — `~user/...` and a `~`
/// in the middle of a name are left alone, because guessing there would be worse than failing.
pub fn expand_home(path: &str) -> std::path::PathBuf {
    let trimmed = path.trim();
    if trimmed == "~" {
        return home_dir().unwrap_or_else(|| std::path::PathBuf::from(trimmed));
    }
    let rest = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"));
    match (rest, home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => std::path::PathBuf::from(trimmed),
    }
}

#[cfg(test)]
mod expand_tests {
    use super::expand_home;
    use std::path::PathBuf;

    #[test]
    fn a_leading_tilde_becomes_the_home_directory() {
        let Some(home) = super::home_dir() else {
            return; // a machine with no home directory is not our problem
        };
        assert_eq!(expand_home("~"), home);
        assert_eq!(expand_home("   "), PathBuf::from(""));
        assert_eq!(
            expand_home("~/.ssh/id_ed25519"),
            home.join(".ssh/id_ed25519")
        );
        // An absolute path is returned untouched.
        assert_eq!(
            expand_home("/etc/ssh/id_ed25519"),
            PathBuf::from("/etc/ssh/id_ed25519")
        );
        // A tilde inside a name is not a home directory.
        assert_eq!(expand_home("back~up.txt"), PathBuf::from("back~up.txt"));
        // Nor is `~user`, which needs a passwd lookup we do not do.
        assert_eq!(expand_home("~root/key"), PathBuf::from("~root/key"));
    }
}
