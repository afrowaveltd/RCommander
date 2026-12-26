//! What the kernel says is mounted, and which of it a file manager should offer.
//!
//! The volume selector used to decide membership from the *display label*: a filesystem whose
//! label it could not read fell back to its mount path, and a mount path begins with `/`, which is
//! exactly what the selector rejected as "path-only". The label therefore decided two unrelated
//! questions — how a volume is shown and whether it exists at all — and an unlabelled data disk
//! vanished from the list while every labelled one appeared.
//!
//! This module answers the second question from the facts that actually describe a mount: its
//! filesystem type, its mount point, and nothing else. A label is presentation and is never
//! consulted here.
//!
//! Two inventories exist and they answer different questions:
//!
//! * `/proc/self/mountinfo` is the authoritative list of what is mounted *now*, with mount ids,
//!   parent mounts and properly escaped paths. It is preferred.
//! * `/proc/mounts` is the older, coarser format and is used only when mountinfo is unavailable.
//!
//! `/etc/fstab` is deliberately **not** an input: it describes what *would* be mounted at boot, and
//! presenting an unmounted entry as a mounted filesystem is precisely the mistake this module is
//! careful not to make. A future feature may show configured-but-unmounted volumes separately, and
//! it must show them as a different thing.

use crate::drive::VolumeKind;
use std::path::{Path, PathBuf};

/// One mounted filesystem, as the kernel reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountEntry {
    /// The source as the kernel spells it: `/dev/sda1`, `UUID=…` as a resolved device, `server:/x`.
    pub source: String,
    /// The mount point, with the kernel's octal escapes decoded.
    pub mount: PathBuf,
    /// The filesystem type.
    pub fstype: String,
    /// The mount options, unparsed.
    pub options: String,
}

impl MountEntry {
    /// True when this mount is a place a person browses rather than part of the machine's plumbing.
    ///
    /// The decision is made from the filesystem type and the mount point, because both describe
    /// what a mount *is*. The display label is never an input: it is presentation, and using it here
    /// is what hid unlabelled disks.
    pub fn selectable(&self) -> bool {
        self.mount.is_absolute()
            && !infrastructure_fstype(&self.fstype)
            && !infrastructure_path(&self.mount)
    }

    /// What kind of volume this is, for the selector's ordering and its removable-first rule.
    pub fn kind(&self) -> VolumeKind {
        let fstype = self.fstype.as_str();
        if network_fstype(fstype) {
            return VolumeKind::Network;
        }
        if matches!(fstype, "iso9660" | "udf") {
            return VolumeKind::Optical;
        }
        if matches!(
            fstype,
            "proc" | "sysfs" | "devtmpfs" | "devpts" | "tmpfs" | "ramfs" | "cgroup" | "cgroup2"
        ) {
            return VolumeKind::Virtual;
        }
        if self.mount == Path::new("/") {
            return VolumeKind::Fixed;
        }
        // `/media` and `/run/media` are where a desktop mounts media the user inserted, so a mount
        // there is removable. Anywhere else — including `/mnt`, which is an administrator's own
        // choice of mount point — the mount table does not say whether the device can be unplugged,
        // and inferring it from the path is how an internal disk came to be labelled removable. The
        // distinction is used for ordering in the selector and for nothing else, so an unanswerable
        // question is left unanswered rather than answered wrongly.
        let mount = self.mount.to_string_lossy();
        if mount.starts_with("/media/") || mount.starts_with("/run/media/") {
            return VolumeKind::Removable;
        }
        VolumeKind::Fixed
    }
}

/// Filesystem types that are infrastructure wherever they are mounted.
///
/// The absent members are as deliberate as the present ones: `zfs`, `btrfs`, `xfs`, `ext4` and
/// every other real storage filesystem are absent because they are data, and no FUSE type is listed
/// here except the handful that are known plumbing. "FUSE" is not a synonym for "not for the user".
fn infrastructure_fstype(fstype: &str) -> bool {
    matches!(
        fstype,
        "proc"
            | "sysfs"
            | "devtmpfs"
            | "devpts"
            | "tmpfs"
            | "ramfs"
            | "cgroup"
            | "cgroup2"
            | "pstore"
            | "securityfs"
            | "debugfs"
            | "tracefs"
            | "configfs"
            | "fusectl"
            | "bpf"
            | "mqueue"
            | "hugetlbfs"
            | "autofs"
            | "binfmt_misc"
            | "rpc_pipefs"
            | "nfsd"
            | "selinuxfs"
            | "efivarfs"
            | "usbfs"
            | "nsfs"
            | "overlay"
            // Snap packages are applications shipped as read-only images, not storage.
            | "squashfs"
            // The union filesystem a container runtime builds is not the user's data.
            | "fuse.gvfsd-fuse"
            | "fuse.portal"
            | "fuse.lxcfs"
            | "fuse.snapfuse"
            | "fuse.gvfs"
    )
}

/// Mount points that are infrastructure wherever they are mounted.
fn infrastructure_path(mount: &Path) -> bool {
    // `/run/media` is where a distribution mounts removable media, so `/run` cannot be excluded as
    // a whole prefix: the exception is written out rather than left to a prefix test that would
    // have swallowed it.
    let text = mount.to_string_lossy();
    if text == "/run/media" || text.starts_with("/run/media/") {
        return false;
    }
    [
        "/proc",
        "/sys",
        "/dev",
        "/run",
        // Kernel and bootloader images: real partitions, but not data a person browses, and
        // offering them makes the selector longer without making it more useful.
        "/boot",
        // Package-manager and container bookkeeping.
        "/snap",
        "/var/snap",
        "/var/lib/snapd",
        "/var/lib/docker",
        "/var/lib/containerd",
        "/var/lib/containers",
        "/var/lib/kubelet",
        "/var/lib/lxcfs",
    ]
    .iter()
    .any(|prefix| {
        text == *prefix
            || text
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Filesystem types whose volume is reached over a network.
fn network_fstype(fstype: &str) -> bool {
    matches!(
        fstype,
        "nfs"
            | "nfs4"
            | "cifs"
            | "smb3"
            | "smbfs"
            | "afs"
            | "ceph"
            | "glusterfs"
            | "davfs"
            | "davfs2"
            | "9p"
            | "fuse.sshfs"
            | "fuse.rclone"
    )
}

/// Parse `/proc/mounts`: `source mount fstype options dump pass`.
///
/// Every field is octal-escaped by the kernel, so a mount at `/mnt/My Disk` appears as
/// `/mnt/My\040Disk`. Decoding it is not cosmetic: an undecoded path names a directory that does not
/// exist, so the volume cannot be opened and the panel reports a missing directory.
pub fn parse_mounts(text: &str) -> Vec<MountEntry> {
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let source = fields.next()?;
            let mount = fields.next()?;
            let fstype = fields.next()?;
            let options = fields.next().unwrap_or_default();
            if !mount.starts_with('/') {
                return None;
            }
            Some(MountEntry {
                source: unescape(source),
                mount: PathBuf::from(unescape(mount)),
                fstype: fstype.to_string(),
                options: options.to_string(),
            })
        })
        .collect()
}

/// Parse `/proc/self/mountinfo`.
///
/// The format is `id parent major:minor root mount options [optional…] - fstype source superopts`.
/// The mount point is field five; everything before the `-` separator is mount-specific, so the
/// fields after it are found from the separator rather than by counting, which is what makes this
/// correct for a mount that carries optional fields.
pub fn parse_mountinfo(text: &str) -> Vec<MountEntry> {
    text.lines()
        .filter_map(|line| {
            let separator = line.split_whitespace().position(|field| field == "-")?;
            let fields: Vec<&str> = line.split_whitespace().collect();
            // Five fixed fields precede the optional ones, then `-`, then fstype and source.
            if separator < 6 {
                return None;
            }
            let mount = fields.get(4)?;
            let fstype = fields.get(separator + 1)?;
            let source = fields.get(separator + 2)?;
            if !mount.starts_with('/') {
                return None;
            }
            Some(MountEntry {
                source: unescape(source),
                mount: PathBuf::from(unescape(mount)),
                fstype: fstype.to_string(),
                options: fields.get(5).copied().unwrap_or_default().to_string(),
            })
        })
        .collect()
}

/// Parse `/etc/fstab` into `(source, mount point, fstype)`.
///
/// Not used to build the selector — an fstab entry is a promise to mount, not a mounted filesystem —
/// but a configured volume is a fact worth being able to see, and the parser exists so a future
/// surface can show it *as configured rather than mounted*.
pub fn parse_fstab(text: &str) -> Vec<(String, PathBuf, String)> {
    text.lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let source = fields.next()?;
            let mount = fields.next()?;
            let fstype = fields.next()?;
            if !mount.starts_with('/') {
                return None;
            }
            Some((
                unescape(source),
                PathBuf::from(unescape(mount)),
                fstype.to_string(),
            ))
        })
        .collect()
}

/// Decode the octal escapes the kernel and udev write into mount and label names.
///
/// `\040` is the space most people meet; `\011`, `\012` and `\134` are the other three the kernel
/// documents. Anything that is not a three-digit octal escape is left exactly as it is, because
/// guessing at a malformed escape would invent a path.
pub fn unescape(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'\\'
            && index + 3 < bytes.len()
            && bytes[index + 1..index + 4]
                .iter()
                .all(|digit| (b'0'..=b'7').contains(digit))
        {
            let value = bytes[index + 1..index + 4]
                .iter()
                .fold(0u32, |acc, digit| acc * 8 + u32::from(digit - b'0'));
            if let Some(character) = char::from_u32(value) {
                out.push(character);
                index += 4;
                continue;
            }
        }
        // Copy one whole character, not one byte, so multi-byte names survive.
        let rest = &text[index..];
        let character = rest.chars().next().unwrap_or('\u{fffd}');
        out.push(character);
        index += character.len_utf8();
    }
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn entry(source: &str, mount: &str, fstype: &str) -> MountEntry {
        MountEntry {
            source: source.to_string(),
            mount: PathBuf::from(mount),
            fstype: fstype.to_string(),
            options: String::from("rw"),
        }
    }

    /// A mount point says where something is mounted, not whether it can be unplugged.
    #[test]
    fn removable_is_decided_by_the_media_directories_only() {
        assert_eq!(
            entry("d", "/media/user/Backup", "ext4").kind(),
            VolumeKind::Removable
        );
        assert_eq!(
            entry("d", "/run/media/user/USB", "vfat").kind(),
            VolumeKind::Removable
        );
        // An internal disk mounted under `/mnt` is not removable merely because of where it is.
        assert_eq!(entry("d", "/mnt/DATA", "ext4").kind(), VolumeKind::Fixed);
        assert_eq!(
            entry("d", "/mnt/WINDOWS", "fuseblk").kind(),
            VolumeKind::Fixed
        );
        assert_eq!(entry("d", "/", "ext4").kind(), VolumeKind::Fixed);
        assert_eq!(entry("d", "/home", "ext4").kind(), VolumeKind::Fixed);
        // Network and optical are their own kinds wherever they are mounted.
        assert_eq!(entry("d", "/media/nfs", "nfs4").kind(), VolumeKind::Network);
        assert_eq!(entry("d", "/mnt/disc", "udf").kind(), VolumeKind::Optical);
        assert_eq!(
            entry("d", "/media/cdrom", "iso9660").kind(),
            VolumeKind::Optical
        );
    }

    /// The inventory a Linux desktop plausibly produces, with every case the selector has to get
    /// right: the ones that must appear and the ones that must not.
    fn desktop_inventory() -> Vec<MountEntry> {
        parse_mountinfo(
            "\
20 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
21 20 0:5 / /proc rw,nosuid - proc proc rw
22 20 0:6 / /sys rw,nosuid - sysfs sysfs rw
23 20 0:7 / /dev rw,nosuid - devtmpfs udev rw
24 23 0:8 / /dev/pts rw - devpts devpts rw
25 20 0:9 / /run rw - tmpfs tmpfs rw
26 20 8:3 / /home rw shared:2 - ext4 /dev/sda3 rw
27 20 8:17 / /mnt/DATA rw shared:3 - xfs /dev/sdb1 rw
28 20 8:33 / /mnt/VM2_SSD_500GB rw shared:4 - btrfs /dev/nvme0n1p1 rw
29 20 253:2 / /media/user/Backup rw - ext4 /dev/mapper/vg-backup rw
30 20 0:41 / /run/media/user/USB\\040DISK rw - vfat /dev/sdc1 rw
31 20 0:50 / /mnt/home/subvol rw - btrfs /dev/nvme0n1p1 rw
32 20 0:60 / /mnt/remote rw - nfs4 fileserver:/export rw
33 20 0:61 / /home/user/server rw - fuse.sshfs sshfs rw
34 20 0:70 / /snap/core/1234 ro - squashfs /dev/loop0 ro
35 20 0:71 / /var/snap/firefox/1 ro - squashfs /dev/loop1 ro
36 20 0:72 / /run/user/1000 rw - tmpfs tmpfs rw
37 20 0:73 / /var/lib/docker/overlay2/abc rw - overlay overlay rw
38 20 0:80 / /boot/efi rw - vfat /dev/sda1 rw
39 20 0:81 / /sys/fs/cgroup rw - cgroup2 cgroup2 rw
40 20 0:82 / /mnt/My\\040Disk rw - exfat /dev/sdd1 rw
41 20 0:83 / /mnt/DATA rw - xfs /dev/sdb1 rw
",
        )
    }

    fn selectable_mounts(entries: &[MountEntry]) -> Vec<String> {
        entries
            .iter()
            .filter(|entry| entry.selectable())
            .map(|entry| entry.mount.display().to_string())
            .collect()
    }

    /// The owner's report, as a test: an unlabelled data disk is a data disk.
    ///
    /// Every one of these has no readable volume label, so the selector that asked the label would
    /// have hidden all of them — including the root filesystem itself.
    #[test]
    fn an_unlabelled_mounted_filesystem_is_selectable() {
        let inventory = desktop_inventory();
        let visible = selectable_mounts(&inventory);
        for expected in [
            "/",
            "/home",
            "/mnt/DATA",
            "/mnt/VM2_SSD_500GB",
            "/media/user/Backup",
            "/run/media/user/USB DISK",
            "/mnt/home/subvol",
            "/mnt/remote",
            "/home/user/server",
            "/mnt/My Disk",
        ] {
            assert!(
                visible.iter().any(|mount| mount == expected),
                "{expected} must be selectable, got {visible:?}"
            );
        }
    }

    /// The root filesystem is a volume the owner asked to see, not a thing to hide.
    #[test]
    fn the_root_filesystem_is_selectable() {
        let inventory = parse_mountinfo("20 1 8:2 / / rw - ext4 /dev/sda2 rw");
        assert_eq!(inventory.len(), 1);
        assert!(inventory[0].selectable());
        assert_eq!(inventory[0].kind(), VolumeKind::Fixed);
    }

    /// Infrastructure is excluded by what it is, not by whether it has a label.
    #[test]
    fn kernel_and_package_mounts_are_not_offered() {
        let inventory = desktop_inventory();
        let visible = selectable_mounts(&inventory);
        for hidden in [
            "/proc",
            "/sys",
            "/dev",
            "/dev/pts",
            "/run",
            "/run/user/1000",
            "/snap/core/1234",
            "/var/snap/firefox/1",
            "/var/lib/docker/overlay2/abc",
            "/boot/efi",
            "/sys/fs/cgroup",
        ] {
            assert!(
                !visible.iter().any(|mount| mount == hidden),
                "{hidden} must not be offered, got {visible:?}"
            );
        }
    }

    /// A FUSE filesystem is a filesystem. SSHFS is user data; the desktop's own plumbing is not.
    #[test]
    fn fuse_mounts_are_judged_individually_rather_than_rejected_wholesale() {
        let sshfs = entry("sshfs", "/home/user/server", "fuse.sshfs");
        assert!(sshfs.selectable(), "an sshfs data mount is user data");
        assert_eq!(sshfs.kind(), VolumeKind::Network);
        let rclone = entry("rclone", "/mnt/cloud", "fuse.rclone");
        assert!(rclone.selectable());
        assert_eq!(rclone.kind(), VolumeKind::Network);
        // A FUSE data mount this build has never heard of is still a data mount.
        let unknown = entry("thing", "/mnt/thing", "fuse.whatever");
        assert!(unknown.selectable());
        for plumbing in [
            "fuse.gvfsd-fuse",
            "fuse.portal",
            "fuse.lxcfs",
            "fuse.snapfuse",
        ] {
            assert!(
                !entry("x", "/run/mount", plumbing).selectable(),
                "{plumbing} is desktop plumbing"
            );
        }
    }

    /// `/run/media` is where removable media lives, so `/run` cannot be excluded as a whole prefix.
    #[test]
    fn the_runtime_directory_exception_is_honoured() {
        assert!(entry("d", "/run/media/user/USB", "vfat").selectable());
        assert!(
            !entry("d", "/run/media", "tmpfs").selectable(),
            "a tmpfs is infrastructure wherever it is mounted"
        );
        assert!(!entry("d", "/run/user/1000", "ext4").selectable());
        assert!(!entry("d", "/run", "ext4").selectable());
    }

    /// A separate `/boot` is a real partition but not user data; `/boot/efi` is firmware.
    #[test]
    fn boot_volumes_are_not_offered() {
        assert!(!entry("d", "/boot", "ext4").selectable());
        assert!(!entry("d", "/boot/efi", "vfat").selectable());
        // A directory whose name merely begins with the same letters is untouched.
        assert!(entry("d", "/bootleg", "ext4").selectable());
        assert!(entry("d", "/procure", "ext4").selectable());
    }

    /// One device may be mounted at several places, and every place is its own answer.
    #[test]
    fn several_mount_points_of_one_device_are_all_offered() {
        // `/mnt/DATA` appears twice in the fixture, which is what a duplicate line looks like; the
        // distinct subvolume mount of the same device must survive alongside the parent.
        let inventory = desktop_inventory();
        let visible = selectable_mounts(&inventory);
        assert_eq!(
            visible
                .iter()
                .filter(|mount| mount.as_str() == "/mnt/DATA")
                .count(),
            2,
            "duplicates are the deduplication step's business, not the filter's"
        );
        assert!(visible.iter().any(|mount| mount == "/mnt/VM2_SSD_500GB"));
        assert!(visible.iter().any(|mount| mount == "/mnt/home/subvol"));
    }

    /// The kernel escapes a space as `\040`, and an undecoded path names nothing.
    #[test]
    fn escaped_mount_points_are_decoded() {
        let inventory = parse_mounts("/dev/sdd1 /mnt/My\\040Disk exfat rw 0 0\n");
        assert_eq!(inventory.len(), 1);
        assert_eq!(inventory[0].mount, PathBuf::from("/mnt/My Disk"));
        assert!(inventory[0].selectable());
        // The other documented escapes.
        assert_eq!(unescape("a\\011b"), "a\tb");
        assert_eq!(unescape("a\\012b"), "a\nb");
        assert_eq!(unescape("a\\134b"), "a\\b");
        // A malformed or partial escape is left exactly as written rather than guessed at.
        assert_eq!(unescape("a\\04"), "a\\04");
        assert_eq!(unescape("a\\999b"), "a\\999b");
        assert_eq!(unescape("trailing\\"), "trailing\\");
        // Multi-byte names survive the copy.
        assert_eq!(unescape("/mnt/čeština"), "/mnt/čeština");
    }

    /// `/proc/mounts` is the fallback, and it parses to the same shape.
    #[test]
    fn the_mounts_format_is_understood() {
        let inventory = parse_mounts(
            "/dev/sda2 / ext4 rw,relatime 0 0\nproc /proc proc rw 0 0\nserver:/export /mnt/remote nfs4 rw 0 0\n",
        );
        assert_eq!(inventory.len(), 3);
        assert_eq!(inventory[0].mount, PathBuf::from("/"));
        assert_eq!(inventory[1].fstype, "proc");
        assert_eq!(inventory[2].kind(), VolumeKind::Network);
        // Lines that are not mounts are skipped rather than half-read.
        assert!(parse_mounts("# a comment\n\ngarbage\n").is_empty());
    }

    /// A mountinfo line with optional fields still finds its type and source.
    #[test]
    fn mountinfo_optional_fields_do_not_shift_the_filesystem() {
        let entry =
            parse_mountinfo("20 1 8:2 / /data rw,relatime shared:1 master:2 - xfs /dev/sdb1 rw")
                .pop()
                .expect("one mount");
        assert_eq!(entry.mount, PathBuf::from("/data"));
        assert_eq!(entry.fstype, "xfs");
        assert_eq!(entry.source, "/dev/sdb1");
    }

    /// An fstab entry is a promise, and this module never presents a promise as a mounted disk.
    #[test]
    fn fstab_entries_are_parsed_but_are_not_part_of_the_mount_inventory() {
        let fstab = parse_fstab(
            "\
# /etc/fstab
UUID=1234-abcd / ext4 defaults 0 1
LABEL=DATA /mnt/DATA xfs defaults 0 2
/dev/sdz1 /mnt/not-mounted ext4 noauto 0 0
",
        );
        assert_eq!(fstab.len(), 3);
        assert_eq!(fstab[1].0, "LABEL=DATA");
        assert_eq!(fstab[1].1, PathBuf::from("/mnt/DATA"));
        assert_eq!(fstab[1].2, "xfs");
        // And the mounted inventory built from the kernel contains only what is mounted: the third
        // entry is absent because nothing mounted it.
        let mounted = parse_mountinfo("20 1 8:2 / / rw - ext4 /dev/sda2 rw");
        assert!(
            !mounted
                .iter()
                .any(|entry| entry.mount == Path::new("/mnt/not-mounted"))
        );
    }

    /// Device mapper, LVM and Btrfs are storage, and their source spelling is not a reason to hide
    /// them.
    #[test]
    fn device_mapper_lvm_and_btrfs_are_storage() {
        for (source, fstype) in [
            ("/dev/mapper/vg-root", "ext4"),
            ("/dev/mapper/vg-data", "xfs"),
            ("/dev/vg/data", "ext4"),
            ("/dev/nvme0n1p1", "btrfs"),
            ("/dev/md0", "ext4"),
            ("tank/data", "zfs"),
        ] {
            let mount = entry(source, "/mnt/whenever", fstype);
            assert!(mount.selectable(), "{source} ({fstype}) is storage");
        }
    }
}
