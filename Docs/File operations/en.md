# File operations

## Copy and move

`F5` copies, `F6` moves. Both open a dialog with the destination pre-filled from
the target panel — you can type another path. Options in the dialog:

- **preserve times** — keep the original modification time,
- **verify** — re-read the written data and compare it with the source; a mismatch
  is reported and the previous destination is preserved,
- **overwrite mode** — ask/fail on collision, replace, skip, rename the new file
  automatically, or append (append is never replayed blindly after a crash),
- **stop on error** — stop after the first failed item instead of continuing
  independent files (off by default),
- **priority** (0–9) and **rate limit** (MiB/s, blank = unlimited). Priority drives a
  bounded dispatcher: at most two active workers and at most one job per storage volume
  bottleneck, so an urgent small job can take the next verified file boundary on a shared
  destination, then the original job resumes automatically without rewriting finished files.
  Priority edits apply at the next safe boundary (never inside publication, rollback or source
  cleanup); queued edits apply immediately. Live rate-limit edits change pacing within one
  20 ms pacer wake and one staging chunk, and requested versus effective settings are shown
  separately. The transfer manager explains why a job waits (retry backoff, busy volume,
  capacity slot or a large file finishing its safe unit of work). Unknown device topology is
  treated conservatively as one shared bottleneck; equal effective priorities run in creation
  order. Aging raises a waiting job by one level per two qualifying skips: the waiting job must
  itself be submitted, retry-due and fit available capacity, while a strictly higher requested
  priority runs ahead of it (activity on an unrelated blocked volume or during retry backoff
  does not age it). A priority-0 job reaches effective 9 after 18 qualifying skips, but that is
  progress, not an unconditional 18-dispatch deadline: an older priority-9 backlog still wins
  the creation-time tie, while newer arrivals lose it. The manager refreshes lightweight job
  summaries and loads full item details only for exceptions or when you press Details.
  A planned job is never started merely because capacity becomes free — only an explicit start
  or resume submits it, and resuming revalidates permissions, identities and target decisions.
  Slow directory planning can be cancelled from the manager; cancellation stops enumeration
  between entries and a late planning result is stopped, never copied.
- **background** — queue the transfer without opening the progress manager. The
  foreground choice also runs on a worker thread and opens the manager immediately.
  Planning and persistence also run off the GUI thread so the window stays responsive.

A move inside the same file system is a rename and takes no time; across
filesystems the data is copied, verified and only then is the source removed. A
source is never deleted after a partial failure, a skipped descendant, an
unreadable child or a cleanup error. Cleanup removes only entries proven to be the
verified originals with a valid published counterpart and removes directories only
when empty; uncertain or newly added entries are preserved and reported. If cleanup
fails the job states actual removed/retained results and keeps the remaining source
in place.

Publication preserves the previous destination in a job-owned backup. If the
replacement fails, or a restart finds an interrupted publication, RCommander
reconciles the persisted intent with the actual files (identity, length, time)
before deleting any temporary file, restores the previous destination when safe,
and otherwise preserves the copies and reports where they remain. A competing
writer's destination is never overwritten. An append is never replayed blindly,
and a source is never deleted just because destination bytes happen to match.
Legacy v20 backup candidates are reported for review rather than guessed.

All file operations work with AI disabled and do not depend on a model, provider
or running Order.

## Failures, retries and grouped exceptions

A recoverable per-item failure (for example a locked file) does not stop healthy
siblings. Each item gets a bounded number of attempts with backoff and an explicit
end. Pausing happens promptly when the destination disappears, free space is
exhausted or a media error is suspected; other jobs to healthy destinations keep
running. A locked item cannot monopolise a worker.

The transfer manager groups exceptions by cause and shows affected paths, attempt
counts, what was already done (published / source removed / job-owned temporary
data) and what remains. Ordinary buttons offer retry failed items, skip, rename or
approve a replacement within the reviewed scope. Successful items are never
re-run. Failed directory enumerations are re-enumerated when retried.

## Cancelling and pausing

Every worker checks cancellation between chunks. Requesting stop first records the
job as *Stopping*; the manager distinguishes that request from the worker's
observed *Stopped* outcome. A stale or unauthorised cancellation is refused and
does not signal a worker. Cancelling during an overwrite restores the previous
destination. Closing a view or the manager never cancels work.

## Background transfers

Tick *background* in the copy/move dialog (or set it as the default under
*Configuration → Options*) and the transfer runs on a worker thread: the panels
stay usable, the status bar shows aggregate progress with the file currently being
written, and *Cancel* stops the job.

The job queue is durable in the profile database. Jobs and items keep their exact
paths, chosen options, collision decisions, attempts, progress and publication
evidence. Before resuming, source and destination identities are revalidated;
a changed source, changed target, replaced directory or substituted volume is
surfaced for an explicit decision instead of being written blindly.

## Restart, crashes and moves

After a restart, running jobs are marked *Paused (interrupted)* and require an
explicit resume. A single incomplete file restarts from zero. If a destination
was published but the source could not be removed, the job keeps the publication
marker: retrying completes only the cleanup without copying the file again, and
never deletes the source on uncertain evidence. If the destination changed after
approval, the previous overwrite approval is invalidated.

A different profile or a revoked caller cannot inspect, resume or cancel a job.

## Delete

`F8` deletes to the platform recycle bin when available and to the trash setting
is enabled, `Shift+F8` deletes permanently. Both ask for confirmation unless you
turn the confirmation off in the options. Background delete keeps its existing
worker path.

## Create and rename

- `F7` creates a directory in the source panel, `Shift+F7` in the target panel.
- `Shift+F6` renames in place, `F6` moves.
- Names with ` (2)` are generated automatically when a copy would collide and
  renaming is selected.

## Attributes and comments

*Change attributes* toggles read-only/hidden/system/archive flags and, on
Linux, the unix permission bits. `Ctrl+Z` edits the file comment, which is
stored in the `descript.ion` file of the directory and therefore travels with
your files.

## Drag and drop

Files dragged from another application (a desktop file manager, an archive tool, a
browser download) onto a panel are copied into that panel's directory. The panel
under the pointer is the target; dropping outside both panels falls back to the
active panel, so a drop is never lost.

Existing names are **never overwritten** by a drop: the incoming file is stored as
`name (2).ext` instead, which makes an accidental drop harmless.

## The background transfer manager

*Commands → Background Transfer* opens a window listing active, paused, stopped and
partial jobs with progress, state, option summary, priority and rate-limit
controls, and a grouped exceptions panel. Pause, resume, stop and dismiss are
available per job. Completed results stay in the manager for review until
dismissed; dismissing only hides them from the window, while durable evidence is
kept in the profile database.

The status bar shows the aggregate progress of all jobs with a single cancel
button, which is enough for the common case of one transfer at a time.

## Limitations and recovery boundaries

- Resume granularity is per item: an interrupted file copy restarts that file from
  zero; completed items are not repeated. Interrupted publication and the window
  after publication before the success record are reconciled from persisted
  evidence; ambiguous legacy data is preserved for review.
- On filesystems without working hard links, create/rename publication falls back
  to an exclusive-create destination reservation and then streams staged bytes. A
  crash during that stream can leave a partial reserved destination; recovery
  reports a conflict and preserves the source/stage without overwriting a
  competitor.
- Priority (0–9) is enforced by the in-process bounded dispatcher (two workers, one job per
  known bottleneck volume); unknown topology shares a conservative fallback key. The standalone
  CLI has no copy/move command; MCP copy/move supports overwrite only (no verify, priority,
  rate limit, stop-on-error, pause/resume or bulk actions). An MCP wait timeout reports the
  still-discoverable job id and state without stopping, failing, retrying or duplicating it.
- Real same-volume and cross-device (C:/E:) moves are covered; actual USB removal,
  network loss and a physically substituted second volume were simulated with
  deterministic fault injection and identity substitution because that hardware
  was not attached in the verification environment.
- Overwrite/collision handling depends on the filesystem honouring no-clobber
  publication; on Windows NTFS and Unix filesystems this is tested with real files.
- Concurrent changes at the last operation are handled with identity-bound claims
  and no-replace renames: if an editor saves a new version under the source name
  while RC is removing it, the new version survives at the source (or is reported
  at its preserved private path if the name is occupied) while the published
  version stays at the destination. A competing file created at the destination
  during publication, rollback or recovery is never overwritten; the previous
  destination backup is preserved and reported. MCP copy/move reports the exact
  submitted job's counts and errors. Atomic-save editors are covered; an in-place
  writer through an already-open handle and filesystems without no-replace support
  have the documented limits in the CORE.UX.2 concurrent-last-operation report.
