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

## Metadata preserved by a reviewed replacement (added 2026-12-04, later slice)

A replacement writes a *new* file and moves it over the old one, so anything that lives
in the old inode is lost unless it is copied deliberately.

| Metadata | Preserved | Why |
| --- | --- | --- |
| Unix permission bits (`rwx` for user, group, other) | Yes, from the reviewed original | The replacement must not widen or narrow access to the document it replaces |
| Unix set-user-ID, set-group-ID, sticky | **No, deliberately dropped** | Reproducing them would create a privileged file that this application just wrote and that its author never asked for |
| File owner and group | **No** | `chown` needs elevation. The new file is owned by the user who ran RCommander; when that differs from the original, the owner is told the replacement succeeded but ownership was not carried |
| POSIX ACLs | **No** | No portable Rust API without a platform crate; the access-control list of the original does not follow |
| Extended attributes (including `user.*`) | **No** | Same reason; a document's xattrs are not lost silently but are not copied either |
| Windows file attributes (read-only, hidden, archive) | **No** | The staged file carries default attributes. A read-only destination is refused before replacement rather than having its attribute cleared |
| Modification time | Not preserved (the new file is new) | The recorded original time is kept in the backup index instead |

The rule is "do not silently broaden access, do not bypass the operating system". Dropping
`setuid`, `setgid` and the sticky bit and refusing to invent an owner is that rule
applied; copying the nine permission bits is the part that keeps access unchanged.

## Concurrency: what is and is not guaranteed

`artifacts::replace_with_backup` publishes with `renameat2` on Linux and
`FileRenameInfoEx` with `REPLACE_IF_EXISTS` on Windows, both of which are atomic *replace*
operations. Around that single atomic step the implementation:

1. reads the target, fingerprinting content **and** recording the platform file identity
   (`st_dev`/`st_ino`, or volume serial plus file index);
2. stages, writes, syncs and permission-corrects the new bytes — the slow work happens
   *before* the last check, not after it;
3. writes and verifies the copy;
4. re-stats and re-reads the target immediately before publication and refuses if either
   the identity or the content changed.

**Not guaranteed:** the interval between step 4's final `read` and the atomic replace.
POSIX `rename` and the Windows rename primitive have no compare-and-swap form, so another
process that writes the file in that interval wins and its bytes are replaced. Three
properties reduce the risk and none of them removes it:

- identity comparison catches a *different file object* placed at the name, even when its
  bytes are identical — which is what an editor's write-and-rename produces;
- content comparison catches a same-length rewrite with a restored modification time;
- the interval contains no syscall heavier than a read of the file.

Filesystems that cannot promise atomic replace — some network filesystems, and
`RENAME_NOREPLACE`-less FUSE layers — are not claimed as supported. Where the platform
cannot offer the guarantee, the honest answer is refusal, not a wider window.

## Capability model (added later the same day)

A destination is no longer described by one boolean. `staged_output::capabilities`
separates what a folder can do, and every field is measured rather than assumed:

| Capability | Meaning |
| --- | --- |
| `inspect` | The folder can be listed and its contents read through the ordinary policy |
| `create_new` | A new file can be placed without replacing anything |
| `reviewed_replace` | A reviewed replacement can be published |
| `backup_beside` | A copy of a replaced file can be kept beside it |
| `backup_in_store` | A copy can be kept in the application's own profile store |
| `atomic_publish` | The placement is one atomic rename, not a copy-and-delete |
| `durable_placement` | The directory entry is flushed to stable storage after placement |
| `problem` | The refusal as a value, when writing is refused |

The split that matters most is `inspect` versus the write capabilities. A folder another
user owns, or a group-writable share, can still be **read and analysed**; only placement is
refused. `a_shared_folder_stays_readable_while_writing_is_refused` pins exactly that, so a
future change cannot quietly turn "cannot write" into "cannot be used at all".

`backup_in_store` is reported as available even when the destination refuses a copy,
because the profile store is the application's own private directory. Measured rather than
assumed is the whole point: `key()` and the capability struct come from the same guard, so
an explanation cannot claim a folder is usable when it is not.

### Durability, honestly

Placement now flushes the *directory entry* (`fsync` on the directory) after the atomic
rename, in addition to the file's own `sync_all` that already happened before it. Without
that, a file can survive a crash while its new name does not. `sync_directory` returns
whether the flush succeeded, and `durable_placement` reports it rather than claiming a
guarantee the filesystem did not give. On a network mount the flush means "the server
accepted it", which is the best available answer and is not the same as "it is on stable
media".

## Proposal: relax the group-write rule for explicitly approved replacements

**Status: not implemented. This needs an owner decision because it changes a security
boundary.** No check has been relaxed on this branch.

### The correction that matters

An earlier draft of this document proposed accepting a group-writable directory when the
sticky bit is set, on the analogy of `/tmp`. **That reasoning is wrong and is withdrawn.**
The sticky bit restricts *rename and unlink* of entries you do not own. It says nothing
about a writer who already holds the file open, and it does not stop the directory's owner.
Another authorized writer can therefore modify the *contents* of the very file the review
fingerprinted, between the last verification and the atomic replace. Sticky is not a
content-safety property.

### What would actually be safe

Only mechanisms that make the comparison and the replacement one indivisible act:

1. **Linux — `RENAME_EXCHANGE`.** Atomically swap the staged file with the target, then
   read the file that is now at the staged path and compare it with the reviewed
   fingerprint. If it differs, swap back. This closes the window completely for a single
   replacement, at the cost of a rollback path that itself must be tested against a second
   concurrent writer.
2. **Windows — `ReplaceFileW(w)`.** It replaces the target and moves the displaced file to a
   caller-named backup path in one call, which is the same idea and would also remove the
   separate copy step on that platform.
3. **Filesystem-supported mandatory locking or an ownership check per write.** Not
   generally available, and not portable.

### The decision requested

Pick one of:

- **A. Keep the current rule.** Group-writable and foreign-owned folders are refused for
  placement; they stay readable and analysable, and the interface explains the obstacle and
  the next step. Nothing to build.
- **B. Relax only for explicitly approved reviewed replacements, backed by
  `RENAME_EXCHANGE` on Linux and `ReplaceFileW` on Windows**, never for unattended
  creation, and only when the owner answered the collision dialog for that exact path.
  Estimated work: the exchange/rollback path in `staged_output`, a fault-injection test
  harness with two concurrent writers, a settings switch that defaults to off, and native
  Linux *and* Windows verification. It cannot be claimed from a cross-compile.
- **C. Relax for unattended creation too.** Not recommended: unattended creation has no
  owner present to review the destination, which is exactly the case the rule protects.

Recommendation: **A now, B if collaborative folders become a reported pain point.** The
capability split above already removes the worst part of A — a shared folder is no longer
described as unusable when it can still be read, analysed and documented into another
destination.

### Tests that a future implementation would need

Two concurrent writers racing a reviewed replacement (both orders); `RENAME_EXCHANGE`
returning `EINVAL`/`ENOTSUP` on a filesystem that lacks it; the rollback itself losing to a
third writer; a group member replacing the inode between fingerprint and publish; a
replacement where the copy sits in the profile store because the folder refuses it; and the
same scenarios on Windows against a mapped drive and an SMB share. None of these can be
satisfied by cross-compilation, so the row for them stays "unverified" until a native
Windows session exists.

## Windows file identity: a gap, stated rather than guessed

`OriginalSnapshot` records the platform identity of the file object it describes so a
replacement can refuse a *different file* that happens to hold identical bytes. On Unix that
is `st_dev`/`st_ino`. On Windows the natural source is
`GetFileInformationByHandle`'s volume serial plus file index, which
`std::os::windows::fs::MetadataExt` exposes as `volume_serial_number()` and
`file_index()` — **behind the unstable `windows_by_handle` feature**, which this crate does
not use.

Windows therefore reports **no identity**, `same_file` returns `None`, and the identity
check is skipped there. Content equality still applies, so a same-length rewrite with a
restored modification time is still caught; a different file object holding identical bytes
is not.

The alternative — a composite of size, creation time and modification time — was rejected.
It is not an identity: a false "different file" would refuse a legitimate replacement, and a
false "same file" would destroy someone else's write. Reporting nothing is the honest
option until the real handle information is available.

Closing it needs an explicit `extern "system"` binding for
`GetFileInformationByHandle` (the same style the guarded placement already uses for
`FileRenameInfoEx`), which is stable Win32 and needs no new dependency — plus a **native
Windows session** to verify it. It cannot be claimed from a cross-compile, so it stays open
and is listed as a known limitation rather than implemented blind.
