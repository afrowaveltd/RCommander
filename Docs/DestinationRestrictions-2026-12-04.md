# Staged-output destination restrictions — investigation

Date: 2026-12-04
Scope: `rc_core::staged_output`, `rc_core::artifacts`, and the document/research
surfaces that place files through them.
Status: investigated and partly improved (localized refusal and corrective
action). No security check was removed or relaxed.

## What is enforced today

`staged_output::Directory` pins a directory and then publishes a staged file
into it. The pin is a platform guard:

**Linux** (`crates/rc-core/src/staged_output/linux.rs`, `Guard::open`)

1. the path must be absolute and every component must be a normal component;
2. every component is opened with `O_PATH | O_DIRECTORY | O_NOFOLLOW`, so a
   symbolic link anywhere in the chain fails;
3. `st_uid` of the final directory must equal the effective user id;
4. `st_mode & 0o022` must be zero: no group writes and no other writes.

Placement itself is `renameat2` — `RENAME_NOREPLACE` for a create,
`RENAME_EXCHANGE`-free plain rename for a reviewed replacement — and the
destination is resolved through `/proc/self/fd/<guard fd>/<name>`, so the
rename lands in the directory instance that was pinned.

**Windows** (`crates/rc-core/src/staged_output/windows.rs`, `Guard::open`)

1. the path must start with `Component::Prefix` of kind `Disk` or
   `VerbatimDisk` followed by `RootDir`;
2. every component is opened as a directory without following reparse points,
   and `recheck` refuses if a component became a reparse point;
3. publication is `FileRenameInfoEx` with `REPLACE_IF_EXISTS` for a
   replacement and without it for a create.

**Other platforms**: guarded placement is unavailable
(`staged_output/unsupported.rs`).

## What each check actually protects

| Check | Protects against | Redundant? |
| --- | --- | --- |
| Absolute, no `..`, no links in the chain | A path that means something different later than it meant at review time | No — this is the basis of everything else |
| Directory owned by the effective user | Another account that can rename entries in the directory and swap the staged file or the target | Partly: the guard re-checks `(st_dev, st_ino)` of every component and of the staged file, so a swap is detected |
| No group or other writes | A different *user* replacing the target between the review fingerprint and the publish | Not redundant. The window between the last check and `renameat2` cannot be closed on POSIX without a lock the peer honours |
| Windows: disk prefix only | Pinning a UNC share by handle, and reparse-point redirection | Not redundant — the guard opens each component by path |
| Windows: no reparse point | A junction redirecting the placement after review | Not redundant |

The two "partly"/"not redundant" rows are why the group-write rule exists: it
is the only thing that makes the last window small. It is also the check that
makes ordinary collaborative folders unusable.

## Concrete findings for the owner's questions

### Group-owned and group-writable collaborative directories (Linux)

Refused by rules 3 and 4. This is the most common legitimate complaint: a
project folder in `/srv/project` with `drwxrws---` or a shared checkout with
`drwxrwx---` is perfectly normal for a team, and the owner reviewing a
document is not an unattended download.

A bounded, safe relaxation exists and is **not** implemented, because it
changes a security boundary and needs the owner's decision:

> Accept a group-writable directory only when the sizeable sticky bit
> (`0o1000`) is also set.

With `drwxrws--T`, a group member still cannot rename or unlink a file they do
not own, so the target cannot be swapped under the writer; they can only
create a *new* name, which the no-replace create already reports as a
collision. That is the same protection `/tmp` relies on. The rule would be:

```
reject when st_mode & 0o002 != 0                      (world write: never safe)
reject when st_mode & 0o020 != 0 && st_mode & 0o1000 == 0   (group write without sticky)
accept otherwise, when st_uid == geteuid()
```

`PlacementProblem::GroupWritable` already exists as a distinct value precisely
so that such a decision can be expressed without inventing a new error type.
Testing it needs a second account; a `setfacl`-based fixture cannot prove the
uid rule.

### Mounted network storage (Linux)

Refused by rule 3 whenever the mount maps a different uid (SMB with
`uid=`/`forceuid`, NFS with `root_squash` and a foreign uid). Even after a
relaxation, two further problems remain and must be checked before promising
support:

- `renameat2` with `RENAME_NOREPLACE` is not supported by every network
  filesystem; NFSv3 and several FUSE filesystems return `EINVAL`/`ENOTSUP`.
  `Directory::commit` currently maps that to an error instead of retrying with
  a slower check-then-rename, which is correct, but the message is generic.
- `sync_all` on a network filesystem means "the server accepted it", not "it
  is on stable media". A backup that is verified by re-read is still verified
  by the server's own copy, which is the best available guarantee.

Recommendation: treat network mounts as supported only after an explicit
opt-in that also states the weaker atomic guarantee, or keep refusing them and
rely on the localized explanation added today.

### Windows mapped drives

Already work: a mapped drive (`Z:\work`) is `Component::Prefix(Disk)` and the
guard accepts it. This is the correct answer for the owner's UNC question and
is what the new message tells them to do.

### Windows direct UNC paths

Refused at `PlacementProblem::UncPath`. `\\server\share\dir` is
`Prefix::UNC` and is not opened component by component, so the pin would be a
path, not a handle. Supporting it safely needs the same handle-based pinning
`\\?\UNC\server\share` can provide through `NtCreateFile` on each component,
which is a separate reviewed change with native Windows verification
(`Docs`-level claim rules forbid asserting it from a cross-compile).

### Filesystems with different atomic-placement guarantees

- Linux: `renameat2(RENAME_NOREPLACE)` — see the NFS/FUSE note above.
- Windows: `FileRenameInfoEx` falls back on some SMB targets; the guard cannot
  detect that in advance.
- Neither platform can guarantee atomicity across a mount boundary, which is
  why the staged file is created *inside* the destination directory rather
  than in a temporary directory.

## What changed in this slice

The refusal used to surface as a platform sentence from `io::Error`
(`"the download directory must belong to the current user and exclude other
writers"`, `"invalid download root"`, `"invalid directory component"`) inside a
generic wrapper. It is now a value:

- `rc_core::staged_output::PlacementProblem` with
  `NotAbsolute | NotDirectory | NotOwned | WorldWritable | GroupWritable | Linked
  | UncPath | Unsupported | Refused(String)`;
- each platform guard returns it, so `Directory::open` and the interface read
  one decision — an explanation cannot claim a folder is usable when it is not;
- `Directory::open_diagnosed` exposes it; `Directory::open` keeps its
  `io::Result` signature for existing callers;
- `artifact.placement.*` strings in English, Czech and Arabic each name the
  obstacle **and** the corrective action, for example:
  - group-writable: "The folder's group can write in it, so another member could
    replace the file. Choose a folder only you can write to."
  - UNC: "A direct network path such as `\\server\share` cannot be used here.
    Map it to a drive letter and choose that drive."
  - not owned: "This folder belongs to another user. Choose a folder you own,
    or ask its owner to create one for you."

Tests: `crates/rc-core/src/staged_output.rs` (private folder accepted, relative
and walking paths named, group and world write distinguished, linked component
refused, every problem names a key) and
`a_folder_that_others_can_write_names_the_problem_and_the_next_step` in the
document workflow.

## Decisions awaited from the owner

1. Whether to accept sticky-bit group-writable directories on Linux, and
   whether that is unconditional or behind an explicit setting.
2. Whether network mounts should be supported at all, given the weaker
   placement guarantee, or remain refused with the current explanation.
3. Whether UNC support on Windows is worth a native, handle-based implementation
   and a Windows verification session.

None of these is implemented, and no restriction was relaxed on this branch.
