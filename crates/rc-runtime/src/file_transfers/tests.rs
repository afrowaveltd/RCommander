use super::*;
use rc_core::ops::{self, CancelToken, TransferFault};
use std::fs;
use std::sync::atomic::AtomicBool;

fn fixture() -> (tempfile::TempDir, FileTransferService, RoutingAuthorization) {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("profile");
    fs::create_dir_all(&profile).unwrap();
    let profile_id = crate::session_store::profile_identity(&profile);
    let store = SqliteTaskStore::open_for_profile(
        profile.join(crate::session_store::SESSION_DATABASE_FILE),
        &profile_id,
    )
    .unwrap();
    let service = FileTransferService::new(store, profile_id, Some(dir.path().join("orders")));
    (dir, service, RoutingAuthorization::owner())
}

fn write(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, bytes).unwrap();
}

#[cfg(windows)]
fn lock_for_read(path: &Path) -> fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .unwrap()
}

#[cfg(unix)]
fn lock_for_read(path: &Path) -> fs::File {
    use std::os::unix::fs::PermissionsExt;
    let handle = fs::File::open(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
    handle
}

#[cfg(windows)]
fn unlock(path: &Path, handle: fs::File) {
    drop(handle);
    let _ = path;
}

#[cfg(unix)]
fn unlock(path: &Path, handle: fs::File) {
    use std::os::unix::fs::PermissionsExt;
    drop(handle);
    fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
}

fn wait(service: &FileTransferService, _auth: &RoutingAuthorization, id: u64) -> FileTransferJob {
    service.wait_for_job(id).unwrap()
}

fn copy_job(
    service: &FileTransferService,
    auth: &RoutingAuthorization,
    sources: Vec<PathBuf>,
    destination: &Path,
    adjust: impl FnOnce(&mut TransferJobOptions),
) -> u64 {
    let mut request = TransferRequest::new(TransferKind::Copy, sources, destination.to_path_buf());
    adjust(&mut request.options);
    let job = service.create_job(auth, request, 1_980_000_000).unwrap();
    let id = job.id();
    if job.state() != TransferJobState::Failed {
        service.start_job(auth, id, 1_980_000_001).unwrap();
    }
    id
}

fn assert_no_temp_files(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap().filter_map(Result::ok) {
        let name = entry.file_name().to_string_lossy().to_string();
        assert!(!name.contains(".rcux-"), "leftover temp file: {name}");
    }
}

#[test]
fn locked_second_of_1000_files_copies_999_and_retries_only_the_locked_one() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dest).unwrap();
    for index in 0..1000 {
        write(&src.join(format!("f{index:04}.txt")), b"content");
    }
    let locked_path = src.join("f0001.txt");
    let locked = lock_for_read(&locked_path);
    let job_id = copy_job(&service, &auth, vec![src.clone()], &dest, |options| {
        options.max_attempts = 2;
        options.retry_backoff_ms = 0;
        options.overwrite = OverwriteMode::Overwrite;
    });
    let job = wait(&service, &auth, job_id);
    assert_eq!(
        job.state(),
        TransferJobState::Partial,
        "{:?}",
        job.grouped_exceptions()
    );
    assert_eq!(job.failed_items, 1);
    assert_eq!(job.skipped_items, 0);
    assert_eq!(job.succeeded_items, 1000);
    let failed = job
        .items
        .iter()
        .find(|item| item.state == TransferItemState::Failed)
        .unwrap();
    assert!(failed.source_path.ends_with("f0001.txt"));
    assert_eq!(failed.attempts, 2);
    assert_eq!(
        failed.error_code.as_deref(),
        Some("locked_or_permission_denied")
    );
    assert_eq!(job.grouped_exceptions().len(), 1);
    assert_eq!(fs::read_dir(dest.join("src")).unwrap().count(), 999);
    assert!(!dest.join("src/f0001.txt").exists());
    unlock(&locked_path, locked);
    let reviewed = service
        .bulk_action(
            &auth,
            job_id,
            TransferBulkAction::RetryFailed,
            1_980_000_100,
        )
        .unwrap();
    assert_eq!(reviewed.state(), TransferJobState::Paused);
    assert_eq!(reviewed.failed_items, 0);
    service.resume_job(&auth, job_id, 1_980_000_101).unwrap();
    let done = wait(&service, &auth, job_id);
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert_eq!(fs::read_dir(dest.join("src")).unwrap().count(), 1000);
    assert_eq!(fs::read(dest.join("src/f0001.txt")).unwrap(), b"content");
    assert_eq!(
        done.items
            .iter()
            .filter(|item| item.state == TransferItemState::Succeeded)
            .count(),
        1001
    );
}

#[test]
fn nested_failure_continues_healthy_siblings_and_stop_on_error_is_separate() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("tree");
    let dest = dir.path().join("dest");
    fs::create_dir_all(src.join("nested")).unwrap();
    fs::create_dir_all(&dest).unwrap();
    write(&src.join("top.txt"), b"top");
    write(&src.join("nested/locked.txt"), b"locked");
    write(&src.join("nested/healthy.txt"), b"healthy");
    let locked_path = src.join("nested/locked.txt");
    let locked = lock_for_read(&locked_path);
    let job_id = copy_job(&service, &auth, vec![src.clone()], &dest, |options| {
        options.max_attempts = 1;
        options.retry_backoff_ms = 0;
    });
    let job = wait(&service, &auth, job_id);
    assert_eq!(job.state(), TransferJobState::Partial);
    assert_eq!(fs::read(dest.join("tree/top.txt")).unwrap(), b"top");
    assert_eq!(
        fs::read(dest.join("tree/nested/healthy.txt")).unwrap(),
        b"healthy"
    );
    assert!(!dest.join("tree/nested/locked.txt").exists());
    assert_eq!(job.grouped_exceptions().len(), 1);
    unlock(&locked_path, locked);

    let stop_src = dir.path().join("stop-src");
    let stop_dest = dir.path().join("stop-dest");
    fs::create_dir_all(&stop_src).unwrap();
    fs::create_dir_all(&stop_dest).unwrap();
    write(&stop_src.join("a.txt"), b"a");
    write(&stop_src.join("b.txt"), b"b");
    write(&stop_src.join("c.txt"), b"c");
    let locked_b = lock_for_read(&stop_src.join("b.txt"));
    let mut request = TransferRequest::new(
        TransferKind::Copy,
        vec![
            stop_src.join("a.txt"),
            stop_src.join("b.txt"),
            stop_src.join("c.txt"),
        ],
        stop_dest.clone(),
    );
    request.options.stop_on_error = true;
    request.options.max_attempts = 1;
    request.options.retry_backoff_ms = 0;
    let job = service.create_job(&auth, request, 1_980_000_200).unwrap();
    let id = job.id();
    service.start_job(&auth, id, 1_980_000_201).unwrap();
    let stopped = wait(&service, &auth, id);
    unlock(&stop_src.join("b.txt"), locked_b);
    assert_eq!(stopped.state(), TransferJobState::Partial);
    assert_eq!(stopped.record.reason.as_deref(), Some("stop_on_error"));
    assert!(stop_dest.join("a.txt").exists());
    assert!(!stop_dest.join("c.txt").exists());
    assert_eq!(stopped.not_run_items, 1);
}

#[test]
fn collisions_append_and_competing_jobs_follow_documented_semantics() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.txt");
    write(&src, b"new");
    let run_mode = |mode: OverwriteMode, name: &str| {
        let dest = dir.path().join(name);
        fs::create_dir_all(&dest).unwrap();
        let target = dest.join("src.txt");
        write(&target, b"old");
        let id = copy_job(&service, &auth, vec![src.clone()], &dest, |options| {
            options.overwrite = mode;
            options.max_attempts = 1;
        });
        let job = wait(&service, &auth, id);
        (job, target)
    };
    let (skip_job, skip_target) = run_mode(OverwriteMode::Skip, "skip");
    assert_eq!(skip_job.state(), TransferJobState::Partial);
    assert_eq!(fs::read(&skip_target).unwrap(), b"old");
    assert_eq!(skip_job.skipped_items, 1);
    let (rename_job, rename_target) = run_mode(OverwriteMode::Rename, "rename");
    assert_eq!(
        rename_job.state(),
        TransferJobState::Completed,
        "{rename_job:?}"
    );
    assert_eq!(fs::read(&rename_target).unwrap(), b"old");
    assert_eq!(
        fs::read(rename_target.parent().unwrap().join("src (2).txt")).unwrap(),
        b"new"
    );
    let (fail_job, fail_target) = run_mode(OverwriteMode::Fail, "fail");
    assert_eq!(fail_job.state(), TransferJobState::Partial);
    assert_eq!(fs::read(&fail_target).unwrap(), b"old");
    let (replace_job, replace_target) = run_mode(OverwriteMode::Overwrite, "replace");
    assert_eq!(
        replace_job.state(),
        TransferJobState::Completed,
        "{replace_job:?}"
    );
    assert_eq!(fs::read(&replace_target).unwrap(), b"new");
    let (append_job, append_target) = run_mode(OverwriteMode::Append, "append");
    assert_eq!(
        append_job.state(),
        TransferJobState::Completed,
        "{append_job:?}"
    );
    assert_eq!(fs::read(&append_target).unwrap(), b"oldnew");

    let comp_src_a = dir.path().join("comp-a/race.txt");
    let comp_src_b = dir.path().join("comp-b/race.txt");
    write(&comp_src_a, b"first");
    write(&comp_src_b, b"second");
    let comp_dest = dir.path().join("comp-dest");
    fs::create_dir_all(&comp_dest).unwrap();
    let job_a = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![comp_src_a], comp_dest.clone()),
            1_980_000_300,
        )
        .unwrap();
    let job_b = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![comp_src_b], comp_dest.clone()),
            1_980_000_301,
        )
        .unwrap();
    service.start_job(&auth, job_a.id(), 1_980_000_302).unwrap();
    service.start_job(&auth, job_b.id(), 1_980_000_303).unwrap();
    let done_a = wait(&service, &auth, job_a.id());
    let done_b = wait(&service, &auth, job_b.id());
    assert!(
        done_a.state() == TransferJobState::Completed
            || done_b.state() == TransferJobState::Completed
    );
    assert!(
        done_a.state() == TransferJobState::Partial || done_b.state() == TransferJobState::Partial,
        "a={:?} b={:?} items_a={:?} items_b={:?}",
        done_a.state(),
        done_b.state(),
        done_a
            .items
            .iter()
            .map(|i| (i.state, i.error_code.clone()))
            .collect::<Vec<_>>(),
        done_b
            .items
            .iter()
            .map(|i| (i.state, i.error_code.clone()))
            .collect::<Vec<_>>()
    );
    let contents = fs::read(comp_dest.join("race.txt")).unwrap();
    assert!(contents == b"first" || contents == b"second");
}

#[test]
fn target_changed_after_approval_requires_new_approval_and_same_file_is_refused() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.txt");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"new");
    write(&dest.join("src.txt"), b"old");
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_000_400).unwrap();
    write(&dest.join("src.txt"), b"changed-outside");
    service.start_job(&auth, job.id(), 1_980_000_401).unwrap();
    let done = wait(&service, &auth, job.id());
    assert_eq!(done.state(), TransferJobState::Partial);
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"changed-outside");
    let failed = done
        .items
        .iter()
        .find(|item| item.state == TransferItemState::Failed)
        .unwrap();
    assert_eq!(failed.error_code.as_deref(), Some("target_changed"));
    let reviewed = service
        .bulk_action(
            &auth,
            job.id(),
            TransferBulkAction::ApproveReplacements,
            1_980_000_402,
        )
        .unwrap();
    assert_eq!(reviewed.state(), TransferJobState::Paused);
    service.resume_job(&auth, job.id(), 1_980_000_403).unwrap();
    let final_job = wait(&service, &auth, job.id());
    assert_eq!(
        final_job.state(),
        TransferJobState::Completed,
        "{:?}",
        final_job.grouped_exceptions()
    );
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"new");

    let same_dest = dir.path().join("same");
    fs::create_dir_all(&same_dest).unwrap();
    write(&same_dest.join("self.txt"), b"self");
    let same_job = service
        .create_job(
            &auth,
            TransferRequest::new(
                TransferKind::Copy,
                vec![same_dest.join("self.txt")],
                same_dest.clone(),
            ),
            1_980_000_410,
        )
        .unwrap();
    service
        .start_job(&auth, same_job.id(), 1_980_000_411)
        .unwrap();
    let same_done = wait(&service, &auth, same_job.id());
    assert_eq!(same_done.state(), TransferJobState::Partial);
    assert_eq!(
        same_done
            .items
            .iter()
            .find(|item| item.state == TransferItemState::Failed)
            .and_then(|item| item.error_code.as_deref()),
        Some("same_file")
    );
    assert_eq!(fs::read(same_dest.join("self.txt")).unwrap(), b"self");
    let inside_src = dir.path().join("inside-tree");
    fs::create_dir_all(&inside_src).unwrap();
    write(&inside_src.join("a.txt"), b"a");
    let inside_job = service
        .create_job(
            &auth,
            TransferRequest::new(
                TransferKind::Copy,
                vec![inside_src.clone()],
                inside_src.join("nested-out"),
            ),
            1_980_000_420,
        )
        .unwrap();
    assert_eq!(inside_job.state(), TransferJobState::Failed);
    assert_eq!(
        inside_job.record.reason.as_deref(),
        Some("destination_inside_source")
    );
    assert!(!inside_src.join("nested-out").exists());
}

#[test]
fn cancellation_mid_overwrite_preserves_destination_and_reports_stopping_then_stopped() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("big.bin");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, &vec![7u8; 2_000_000]);
    write(&dest.join("big.bin"), b"old-content");
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.rate_limit_bytes_per_sec = Some(128 * 1024);
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_000_500).unwrap();
    service.start_job(&auth, job.id(), 1_980_000_501).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let snapshot = service.get_job(&auth, job.id()).unwrap().unwrap();
        if snapshot.bytes_done > 0 || snapshot.state() == TransferJobState::Completed {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    service
        .request_stop(&auth, job.id(), 1_980_000_502)
        .unwrap();
    let stopping = service.get_job(&auth, job.id()).unwrap().unwrap();
    assert!(matches!(
        stopping.state(),
        TransferJobState::Stopping | TransferJobState::Stopped
    ));
    let stopped = wait(&service, &auth, job.id());
    assert_eq!(stopped.state(), TransferJobState::Stopped);
    assert_eq!(fs::read(dest.join("big.bin")).unwrap(), b"old-content");
    assert_eq!(fs::read(&src).unwrap().len(), 2_000_000);
    assert_no_temp_files(&dest);
    // Stale cancellation after the worker observed the stop is refused, not signalled again.
    assert_eq!(
        service
            .request_stop(&auth, job.id(), 1_980_000_503)
            .unwrap_err()
            .code(),
        "transfer_state_invalid"
    );
    assert_eq!(
        service.get_job(&auth, job.id()).unwrap().unwrap().state(),
        TransferJobState::Stopped
    );
}

#[test]
fn failed_flush_and_corrupt_verification_preserve_destination_and_surface_errors() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.bin");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"new-content");
    write(&dest.join("src.bin"), b"old-content");
    for (fault, expected_code) in [
        (TransferFault::FailFlush, "io_error"),
        (TransferFault::CorruptWrittenData, "verification_failed"),
    ] {
        let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
        request.options.overwrite = OverwriteMode::Overwrite;
        request.options.verify = true;
        request.options.max_attempts = 1;
        request.options.fault = Some(fault);
        let job = service.create_job(&auth, request, 1_980_000_600).unwrap();
        service.start_job(&auth, job.id(), 1_980_000_601).unwrap();
        let done = wait(&service, &auth, job.id());
        assert_eq!(done.state(), TransferJobState::Partial, "{fault:?}");
        let failed = done
            .items
            .iter()
            .find(|item| item.state == TransferItemState::Failed)
            .unwrap();
        assert_eq!(
            failed.error_code.as_deref(),
            Some(expected_code),
            "{fault:?}"
        );
        assert_eq!(fs::read(dest.join("src.bin")).unwrap(), b"old-content");
        assert_eq!(fs::read(&src).unwrap(), b"new-content");
        assert_no_temp_files(&dest);
    }
}

#[test]
fn restart_mid_copy_resumes_without_duplicate_effects() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dest).unwrap();
    for index in 0..12 {
        write(
            &src.join(format!("f{index:02}.bin")),
            &vec![index as u8; 200_000],
        );
    }
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.rate_limit_bytes_per_sec = Some(512 * 1024);
    request.options.max_attempts = 2;
    request.options.retry_backoff_ms = 0;
    let job = service.create_job(&auth, request, 1_980_000_700).unwrap();
    service.start_job(&auth, job.id(), 1_980_000_701).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let snapshot = service.get_job(&auth, job.id()).unwrap().unwrap();
        if snapshot.bytes_done > 0 {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    service.simulate_crash_for_test();
    let profile_path = dir.path().join("profile");
    let profile_id = crate::session_store::profile_identity(&profile_path);
    let store2 = SqliteTaskStore::open_for_profile(
        profile_path.join(crate::session_store::SESSION_DATABASE_FILE),
        &profile_id,
    )
    .unwrap();
    let service2 = FileTransferService::new(store2, profile_id, Some(dir.path().join("orders")));
    let auth2 = RoutingAuthorization::owner();
    let recovered = service2.reconcile_startup(1_980_000_710).unwrap();
    assert!(!recovered.is_empty());
    let paused = service2.get_job(&auth2, job.id()).unwrap().unwrap();
    assert_eq!(paused.state(), TransferJobState::Paused);
    assert_eq!(paused.record.reason.as_deref(), Some("interrupted"));
    service2
        .resume_job(&auth2, job.id(), 1_980_000_711)
        .unwrap();
    let done = wait(&service2, &auth2, job.id());
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    let copied_root = dest.join("src");
    let files: Vec<_> = fs::read_dir(&copied_root)
        .unwrap()
        .filter_map(Result::ok)
        .collect();
    assert_eq!(files.len(), 12);
    for index in 0..12 {
        let bytes = fs::read(copied_root.join(format!("f{index:02}.bin"))).unwrap();
        assert_eq!(bytes.len(), 200_000);
        assert!(bytes.iter().all(|b| *b == index as u8));
    }
    assert_no_temp_files(&copied_root);
}

#[test]
fn move_crash_after_publication_recovers_cleanup_without_second_copy() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.txt");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"move-me");
    let mut request = TransferRequest::new(TransferKind::Move, vec![src.clone()], dest.clone());
    request.options.force_cross_device = true;
    request.options.fault = Some(TransferFault::FailSourceCleanup);
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_000_800).unwrap();
    service.start_job(&auth, job.id(), 1_980_000_801).unwrap();
    let partial = wait(&service, &auth, job.id());
    assert_eq!(partial.state(), TransferJobState::Partial);
    assert!(src.exists());
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"move-me");
    let failed = partial
        .items
        .iter()
        .find(|item| item.state == TransferItemState::Failed)
        .unwrap();
    assert_eq!(failed.error_code.as_deref(), Some("both_copies_remain"));
    assert!(failed.published);
    assert!(
        failed
            .error_message
            .as_deref()
            .unwrap_or_default()
            .contains("both copies")
    );
    service
        .set_fault_for_test(&auth, job.id(), None, 1_980_000_810)
        .unwrap();
    service
        .bulk_action(
            &auth,
            job.id(),
            TransferBulkAction::RetryFailed,
            1_980_000_811,
        )
        .unwrap();
    service.resume_job(&auth, job.id(), 1_980_000_812).unwrap();
    let done = wait(&service, &auth, job.id());
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert!(!src.exists());
    assert_eq!(fs::read(dest.join("src.txt")).unwrap(), b"move-me");
}

#[test]
fn source_changed_while_paused_is_detected_and_requires_explicit_retry() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dest).unwrap();
    write(&src.join("a.txt"), b"a-original");
    write(&src.join("b.txt"), b"b-original");
    let request = TransferRequest::new(
        TransferKind::Copy,
        vec![src.join("a.txt"), src.join("b.txt")],
        dest.clone(),
    );
    let job = service.create_job(&auth, request, 1_980_000_900).unwrap();
    service.pause_job(&auth, job.id(), 1_980_000_901).unwrap();
    write(&src.join("a.txt"), b"a-changed-before-resume");
    service.resume_job(&auth, job.id(), 1_980_000_902).unwrap();
    let partial = wait(&service, &auth, job.id());
    assert_eq!(partial.state(), TransferJobState::Partial);
    assert_eq!(fs::read(dest.join("b.txt")).unwrap(), b"b-original");
    assert!(!dest.join("a.txt").exists());
    let failed = partial
        .items
        .iter()
        .find(|item| item.state == TransferItemState::Failed)
        .unwrap();
    assert_eq!(failed.error_code.as_deref(), Some("source_changed"));
    service
        .bulk_action(
            &auth,
            job.id(),
            TransferBulkAction::RetryFailed,
            1_980_000_903,
        )
        .unwrap();
    service.resume_job(&auth, job.id(), 1_980_000_904).unwrap();
    let done = wait(&service, &auth, job.id());
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert_eq!(
        fs::read(dest.join("a.txt")).unwrap(),
        b"a-changed-before-resume"
    );
}

#[test]
fn different_profile_and_revoked_caller_cannot_inspect_resume_or_cancel() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.txt");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"private");
    let job = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![src], dest.clone()),
            1_980_001_000,
        )
        .unwrap();
    let profile_b = dir.path().join("profile-b");
    fs::create_dir_all(&profile_b).unwrap();
    let profile_b_id = crate::session_store::profile_identity(&profile_b);
    let store_b = SqliteTaskStore::open_for_profile(
        profile_b.join(crate::session_store::SESSION_DATABASE_FILE),
        &profile_b_id,
    )
    .unwrap();
    let service_b = FileTransferService::new(store_b, profile_b_id, None);
    let owner_b = RoutingAuthorization::owner();
    assert!(service_b.get_job(&owner_b, job.id()).unwrap().is_none());
    assert_eq!(
        service_b
            .resume_job(&owner_b, job.id(), 1_980_001_001)
            .unwrap_err()
            .code(),
        "transfer_job_not_found"
    );
    assert_eq!(
        service_b
            .request_stop(&owner_b, job.id(), 1_980_001_002)
            .unwrap_err()
            .code(),
        "transfer_job_not_found"
    );
    assert!(service_b.list_jobs(&owner_b).unwrap().is_empty());
    let revoked = RoutingAuthorization::owner().with_revocation(Arc::new(AtomicBool::new(true)));
    assert_eq!(
        service.get_job(&revoked, job.id()).unwrap_err().code(),
        "authorization_revoked"
    );
    assert_eq!(
        service
            .request_stop(&revoked, job.id(), 1_980_001_003)
            .unwrap_err()
            .code(),
        "authorization_revoked"
    );
    let unchanged = service.get_job(&auth, job.id()).unwrap().unwrap();
    assert_eq!(unchanged.state(), TransferJobState::Queued);
    assert!(!dest.join("src.txt").exists());
    let external = RoutingAuthorization::external("agent:qwen", Default::default());
    assert_eq!(
        service
            .start_job(&external, job.id(), 1_980_001_004)
            .unwrap_err()
            .code(),
        "owner_required"
    );
}

#[test]
fn destination_loss_pauses_affected_job_while_independent_job_completes() {
    let (dir, service, auth) = fixture();
    let src_a = dir.path().join("a.txt");
    let src_b = dir.path().join("b.txt");
    let dest_a = dir.path().join("dest-a");
    let dest_b = dir.path().join("dest-b");
    fs::create_dir_all(&dest_a).unwrap();
    fs::create_dir_all(&dest_b).unwrap();
    write(&src_a, b"a");
    write(&src_b, b"b");
    let job_a = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![src_a.clone()], dest_a.clone()),
            1_980_001_100,
        )
        .unwrap();
    let moved_aside = dir.path().join("dest-a-unplugged");
    fs::rename(&dest_a, &moved_aside).unwrap();
    service.start_job(&auth, job_a.id(), 1_980_001_101).unwrap();
    let paused = wait(&service, &auth, job_a.id());
    assert_eq!(paused.state(), TransferJobState::Paused);
    assert_eq!(paused.record.reason.as_deref(), Some("destination_lost"));
    assert!(!dest_a.exists());
    let job_b = copy_job(&service, &auth, vec![src_b.clone()], &dest_b, |options| {
        options.max_attempts = 1;
    });
    let done_b = wait(&service, &auth, job_b);
    assert_eq!(done_b.state(), TransferJobState::Completed);
    assert_eq!(fs::read(dest_b.join("b.txt")).unwrap(), b"b");
    fs::rename(&moved_aside, &dest_a).unwrap();
    service
        .resume_job(&auth, job_a.id(), 1_980_001_110)
        .unwrap();
    let done_a = wait(&service, &auth, job_a.id());
    assert_eq!(
        done_a.state(),
        TransferJobState::Completed,
        "{:?}",
        done_a.grouped_exceptions()
    );
    assert_eq!(fs::read(dest_a.join("a.txt")).unwrap(), b"a");
}

#[test]
fn substituted_volume_insufficient_space_and_media_error_pause_safely() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.bin");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, b"payload");
    let job = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone()),
            1_980_001_200,
        )
        .unwrap();
    service.pause_job(&auth, job.id(), 1_980_001_201).unwrap();
    let mut record = service.load_record(job.id()).unwrap().unwrap();
    record.destination_identity = "winvol:999999".into();
    service.save_record(&mut record).unwrap();
    assert_eq!(
        service
            .resume_job(&auth, job.id(), 1_980_001_202)
            .unwrap_err()
            .code(),
        "destination_changed"
    );
    assert!(!dest.join("src.bin").exists());
    record.destination_identity = destination_identity(&dest);
    record.state = TransferJobState::Paused;
    record.reason = None;
    service.save_record(&mut record).unwrap();
    service.resume_job(&auth, job.id(), 1_980_001_203).unwrap();
    wait(&service, &auth, job.id());

    // A different directory substituted at the same path on the same volume is also refused
    // because destination identity includes both volume and directory identity.
    let dest_sub = dir.path().join("dest-sub");
    fs::create_dir_all(&dest_sub).unwrap();
    let sub_src = dir.path().join("sub-src.bin");
    write(&sub_src, b"substitute");
    let sub_job = service
        .create_job(
            &auth,
            TransferRequest::new(TransferKind::Copy, vec![sub_src.clone()], dest_sub.clone()),
            1_980_001_204,
        )
        .unwrap();
    service
        .pause_job(&auth, sub_job.id(), 1_980_001_205)
        .unwrap();
    let moved = dir.path().join("dest-sub-old");
    fs::rename(&dest_sub, &moved).unwrap();
    fs::create_dir_all(&dest_sub).unwrap();
    assert_eq!(
        service
            .resume_job(&auth, sub_job.id(), 1_980_001_206)
            .unwrap_err()
            .code(),
        "destination_changed"
    );
    assert!(!dest_sub.join("sub-src.bin").exists());

    for (fault, expected_reason) in [
        (TransferFault::InsufficientSpace, "insufficient_space"),
        (TransferFault::MediaError, "media_error"),
        (TransferFault::DestinationLost, "destination_lost"),
    ] {
        let src_f = dir.path().join(format!("src-{expected_reason}.bin"));
        let dest_f = dir.path().join(format!("dest-{expected_reason}"));
        fs::create_dir_all(&dest_f).unwrap();
        write(&src_f, b"fault-payload");
        let mut request =
            TransferRequest::new(TransferKind::Copy, vec![src_f.clone()], dest_f.clone());
        request.options.fault = Some(fault);
        request.options.max_attempts = 3;
        let job = service.create_job(&auth, request, 1_980_001_210).unwrap();
        service.start_job(&auth, job.id(), 1_980_001_211).unwrap();
        let paused = wait(&service, &auth, job.id());
        assert_eq!(paused.state(), TransferJobState::Paused, "{fault:?}");
        assert_eq!(
            paused.record.reason.as_deref(),
            Some(expected_reason),
            "{fault:?}"
        );
        assert!(!dest_f.join(src_f.file_name().unwrap()).exists());
        service
            .set_fault_for_test(&auth, job.id(), None, 1_980_001_212)
            .unwrap();
        service.resume_job(&auth, job.id(), 1_980_001_213).unwrap();
        let done = wait(&service, &auth, job.id());
        assert_eq!(
            done.state(),
            TransferJobState::Completed,
            "{fault:?}: {:?}",
            done.grouped_exceptions()
        );
        assert_eq!(
            fs::read(dest_f.join(src_f.file_name().unwrap())).unwrap(),
            b"fault-payload"
        );
    }
}

#[test]
fn same_volume_and_cross_device_moves_preserve_incomplete_sources_and_report_cleanup() {
    let (dir, service, auth) = fixture();
    let src_dir = dir.path().join("move-src");
    let dest = dir.path().join("dest");
    fs::create_dir_all(src_dir.join("nested")).unwrap();
    fs::create_dir_all(&dest).unwrap();
    write(&src_dir.join("a.txt"), b"a");
    write(&src_dir.join("b.txt"), b"new-b");
    write(&src_dir.join("nested/b.txt"), b"b");
    let single = dir.path().join("single.txt");
    write(&single, b"single");
    let before_identity = ops::path_identity(&single).unwrap();
    let mut request = TransferRequest::new(TransferKind::Move, vec![single.clone()], dest.clone());
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_001_300).unwrap();
    service.start_job(&auth, job.id(), 1_980_001_301).unwrap();
    let done = wait(&service, &auth, job.id());
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert!(!single.exists());
    assert_eq!(
        ops::path_identity(&dest.join("single.txt")).unwrap(),
        before_identity
    );

    let skip_dest = dir.path().join("dest-skip");
    write(&skip_dest.join("move-src/b.txt"), b"existing");
    let mut request =
        TransferRequest::new(TransferKind::Move, vec![src_dir.clone()], skip_dest.clone());
    request.options.overwrite = OverwriteMode::Skip;
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_001_310).unwrap();
    service.start_job(&auth, job.id(), 1_980_001_311).unwrap();
    let partial = wait(&service, &auth, job.id());
    assert_eq!(partial.state(), TransferJobState::Partial);
    assert!(src_dir.join("a.txt").exists());
    assert!(
        src_dir.join("b.txt").exists(),
        "skipped child stays in source"
    );
    assert!(src_dir.join("nested/b.txt").exists());
    assert_eq!(fs::read(skip_dest.join("move-src/a.txt")).unwrap(), b"a");
    assert_eq!(
        fs::read(skip_dest.join("move-src/b.txt")).unwrap(),
        b"existing"
    );
    let failed = partial
        .items
        .iter()
        .find(|item| item.kind == "dir" && item.state == TransferItemState::Failed)
        .unwrap();
    assert_eq!(failed.error_code.as_deref(), Some("source_incomplete"));

    let cross_src = dir.path().join("cross.txt");
    write(&cross_src, b"cross");
    let cross_dest = dir.path().join("dest-cross");
    fs::create_dir_all(&cross_dest).unwrap();
    let mut request = TransferRequest::new(
        TransferKind::Move,
        vec![cross_src.clone()],
        cross_dest.clone(),
    );
    request.options.force_cross_device = true;
    request.options.fault = Some(TransferFault::FailSourceCleanup);
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_001_320).unwrap();
    service.start_job(&auth, job.id(), 1_980_001_321).unwrap();
    let partial = wait(&service, &auth, job.id());
    assert_eq!(partial.state(), TransferJobState::Partial);
    assert!(cross_src.exists());
    assert_eq!(fs::read(cross_dest.join("cross.txt")).unwrap(), b"cross");
    let message = partial
        .grouped_exceptions()
        .iter()
        .map(|group| group.message.clone())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(message.contains("both copies"), "message: {message}");

    let grow_src = dir.path().join("grow-src");
    write(&grow_src.join("one.txt"), b"1");
    let grow_dest = dir.path().join("dest-grow");
    fs::create_dir_all(&grow_dest).unwrap();
    let mut request = TransferRequest::new(
        TransferKind::Move,
        vec![grow_src.clone()],
        grow_dest.clone(),
    );
    request.options.force_cross_device = true;
    request.options.fault = Some(TransferFault::AddSourceChildDuringMove);
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_001_330).unwrap();
    service.start_job(&auth, job.id(), 1_980_001_331).unwrap();
    let partial = wait(&service, &auth, job.id());
    assert_eq!(partial.state(), TransferJobState::Partial);
    assert!(grow_src.join("one.txt").exists());
    assert!(grow_dest.join("grow-src/one.txt").exists());
}

#[test]
fn pause_priority_rate_limit_and_background_delete_remain_available() {
    let (dir, service, auth) = fixture();
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    let mut ids = Vec::new();
    for (name, priority) in [("low", 1u8), ("high", 9u8), ("middle", 5u8)] {
        let src = dir.path().join(format!("{name}.txt"));
        write(&src, name.as_bytes());
        let mut request = TransferRequest::new(TransferKind::Copy, vec![src], dest.clone());
        request.options.priority = priority;
        request.options.rate_limit_bytes_per_sec = Some(512 * 1024);
        request.options.max_attempts = 1;
        let job = service.create_job(&auth, request, 1_980_001_400).unwrap();
        ids.push(job.id());
    }
    let order = service.priority_order().unwrap();
    assert_eq!(order[0], ids[1]);
    assert_eq!(order[1], ids[2]);
    assert_eq!(order[2], ids[0]);
    service
        .set_rate_limit(&auth, ids[1], Some(256 * 1024), 1_980_001_401)
        .unwrap();
    let job = service.get_job(&auth, ids[1]).unwrap().unwrap();
    assert_eq!(job.options().rate_limit_bytes_per_sec, Some(256 * 1024));
    service.pause_job(&auth, ids[0], 1_980_001_402).unwrap();
    assert_eq!(
        service.get_job(&auth, ids[0]).unwrap().unwrap().state(),
        TransferJobState::Paused
    );
    service.resume_job(&auth, ids[0], 1_980_001_403).unwrap();
    let done = wait(&service, &auth, ids[0]);
    assert_eq!(done.state(), TransferJobState::Completed);
    let src_rate = dir.path().join("rate.bin");
    write(&src_rate, &vec![3u8; 256 * 1024]);
    let rate_dest = dir.path().join("rate-dest");
    fs::create_dir_all(&rate_dest).unwrap();
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src_rate], rate_dest.clone());
    request.options.rate_limit_bytes_per_sec = Some(512 * 1024);
    request.options.max_attempts = 1;
    let rate_job = service.create_job(&auth, request, 1_980_001_410).unwrap();
    let started = std::time::Instant::now();
    service
        .start_job(&auth, rate_job.id(), 1_980_001_411)
        .unwrap();
    let done = wait(&service, &auth, rate_job.id());
    assert_eq!(done.state(), TransferJobState::Completed);
    assert!(started.elapsed() >= std::time::Duration::from_millis(350));
    let tree = dir.path().join("delete-tree");
    write(&tree.join("a.txt"), b"a");
    let removed = ops::remove(&tree, &CancelToken::new()).unwrap();
    assert!(removed >= 2);
    assert!(!tree.exists());
}

#[test]
#[ignore = "manual disposable benchmark: writes large temporary trees under target/ and temp"]
fn benchmark_baseline_vs_queue_disposable() {
    use rc_core::ops::{TransferOptions, copy as ops_copy, volume_identity};
    let dir = tempfile::tempdir().unwrap();
    let bench_profile = dir.path().join("profile");
    fs::create_dir_all(&bench_profile).unwrap();
    let profile_id = crate::session_store::profile_identity(&bench_profile);
    let store = SqliteTaskStore::open_for_profile(
        bench_profile.join(crate::session_store::SESSION_DATABASE_FILE),
        &profile_id,
    )
    .unwrap();
    let service = FileTransferService::new(store, profile_id, Some(dir.path().join("orders")));
    let auth = RoutingAuthorization::owner();
    eprintln!(
        "BENCH root={} volume={:?} hardware_note=AMD_Ryzen_9_5950X_32_threads; OS page cache not dropped",
        dir.path().display(),
        volume_identity(dir.path())
    );
    // Large local file, 64 MiB.
    let src = dir.path().join("large.bin");
    fs::write(&src, vec![0x5Au8; 64 * 1024 * 1024]).unwrap();
    let base_dst = dir.path().join("baseline-large.bin");
    let baseline_start = std::time::Instant::now();
    let base_opts = TransferOptions::default();
    ops_copy(&src, &base_dst, &base_opts, &CancelToken::new(), None).unwrap();
    let baseline_elapsed = baseline_start.elapsed();
    let queue_dest = dir.path().join("queue-out");
    fs::create_dir_all(&queue_dest).unwrap();
    let mut request =
        TransferRequest::new(TransferKind::Copy, vec![src.clone()], queue_dest.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.max_attempts = 1;
    let job = service
        .create_job(&auth, request.clone(), 1_990_000_000)
        .unwrap();
    let started = std::time::Instant::now();
    service.start_job(&auth, job.id(), 1_990_000_001).unwrap();
    let queued = wait(&service, &auth, job.id());
    let dispatch_ms = started.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(
        queued.state(),
        TransferJobState::Completed,
        "{:?}",
        queued.grouped_exceptions()
    );
    let queue_elapsed = started.elapsed();
    assert!(queue_dest.join("large.bin").exists());
    let verify_dst = dir.path().join("verify");
    fs::create_dir_all(&verify_dst).unwrap();
    let mut request =
        TransferRequest::new(TransferKind::Copy, vec![src.clone()], verify_dst.clone());
    request.options.overwrite = OverwriteMode::Overwrite;
    request.options.verify = true;
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_990_000_010).unwrap();
    let verify_start = std::time::Instant::now();
    service.start_job(&auth, job.id(), 1_990_000_011).unwrap();
    let verified = wait(&service, &auth, job.id());
    let verify_elapsed = verify_start.elapsed();
    assert_eq!(verified.state(), TransferJobState::Completed);
    let mib = 64.0;
    eprintln!(
        "BENCH large_64MiB baseline_no_verify={:.3}s={:.1}MiB/s queue_no_verify={:.3}s={:.1}MiB/s dispatch_return={:.1}ms queue_verify_on={:.3}s={:.1}MiB/s retries=0",
        baseline_elapsed.as_secs_f64(),
        mib / baseline_elapsed.as_secs_f64(),
        queue_elapsed.as_secs_f64(),
        mib / queue_elapsed.as_secs_f64(),
        dispatch_ms,
        verify_elapsed.as_secs_f64(),
        mib / verify_elapsed.as_secs_f64()
    );
    let _ = base_dst;
    // Many small files: 1000 x 4 KiB.
    let small_src = dir.path().join("small-src");
    let small_base = dir.path().join("small-baseline");
    let small_queue = dir.path().join("small-queue");
    fs::create_dir_all(&small_src).unwrap();
    fs::create_dir_all(&small_base).unwrap();
    fs::create_dir_all(&small_queue).unwrap();
    for index in 0..1000 {
        fs::write(small_src.join(format!("f{index:04}.txt")), vec![b'x'; 4096]).unwrap();
    }
    let base_many_start = std::time::Instant::now();
    for index in 0..1000 {
        let name = format!("f{index:04}.txt");
        ops_copy(
            &small_src.join(&name),
            &small_base.join(&name),
            &base_opts,
            &CancelToken::new(),
            None,
        )
        .unwrap();
    }
    let base_many = base_many_start.elapsed();
    let request = TransferRequest::new(
        TransferKind::Copy,
        vec![small_src.clone()],
        small_queue.clone(),
    );
    let job = service.create_job(&auth, request, 1_990_000_020).unwrap();
    let many_start = std::time::Instant::now();
    service.start_job(&auth, job.id(), 1_990_000_021).unwrap();
    let many_done = wait(&service, &auth, job.id());
    let queue_many = many_start.elapsed();
    assert_eq!(
        many_done.state(),
        TransferJobState::Completed,
        "{:?}",
        many_done.grouped_exceptions()
    );
    assert_eq!(many_done.succeeded_items, 1001);
    assert_eq!(
        fs::read_dir(small_queue.join("small-src")).unwrap().count(),
        1000
    );
    eprintln!(
        "BENCH many_small_1000x4KiB baseline={:.3}s={:.0}files/s queue={:.3}s={:.0}files/s retries=0",
        base_many.as_secs_f64(),
        1000.0 / base_many.as_secs_f64(),
        queue_many.as_secs_f64(),
        1000.0 / queue_many.as_secs_f64()
    );
    // Cross-volume E: (workspace SSD) -> C: (profile SSD), 64 MiB, disposable under target/.
    let e_root = PathBuf::from("E:/Programming/RCommander/target/rcux-bench");
    if e_root.parent().is_some_and(|parent| parent.is_dir()) && dir.path().is_absolute() {
        let e_src = e_root.join("source");
        let _ = fs::remove_dir_all(&e_root);
        fs::create_dir_all(&e_src).unwrap();
        let e_file = e_src.join("cross.bin");
        fs::write(&e_file, vec![0xA5u8; 64 * 1024 * 1024]).unwrap();
        let cross_dest = dir.path().join("cross-dest");
        fs::create_dir_all(&cross_dest).unwrap();
        let mut request =
            TransferRequest::new(TransferKind::Copy, vec![e_file], cross_dest.clone());
        request.options.overwrite = OverwriteMode::Overwrite;
        request.options.max_attempts = 1;
        let job = service.create_job(&auth, request, 1_990_000_030).unwrap();
        let cross_start = std::time::Instant::now();
        service.start_job(&auth, job.id(), 1_990_000_031).unwrap();
        let cross_done = wait(&service, &auth, job.id());
        let cross_elapsed = cross_start.elapsed();
        assert_eq!(cross_done.state(), TransferJobState::Completed);
        eprintln!(
            "BENCH cross_device_E_to_C_64MiB queue={:.3}s={:.1}MiB/s retries=0",
            cross_elapsed.as_secs_f64(),
            64.0 / cross_elapsed.as_secs_f64()
        );
        let _ = fs::remove_dir_all(&e_root);
    } else {
        eprintln!("BENCH cross_device unavailable: workspace target directory not present");
    }
}

#[test]
fn partial_directory_enumeration_is_reported_and_replanned_on_retry() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("enum-src");
    let dest = dir.path().join("enum-dest");
    fs::create_dir_all(src.join("nested")).unwrap();
    fs::create_dir_all(&dest).unwrap();
    write(&src.join("healthy.txt"), b"healthy");
    write(&src.join("nested/child-a.txt"), b"a");
    write(&src.join("nested/child-b.txt"), b"b");
    let job_id = copy_job(&service, &auth, vec![src.clone()], &dest, |options| {
        options.max_attempts = 1;
        options.retry_backoff_ms = 0;
        options.fault = Some(TransferFault::DirectoryReadError);
    });
    let partial = wait(&service, &auth, job_id);
    assert_eq!(partial.state(), TransferJobState::Partial);
    assert_eq!(
        fs::read(dest.join("enum-src/healthy.txt")).unwrap(),
        b"healthy"
    );
    assert!(!dest.join("enum-src/nested/child-a.txt").exists());
    let codes: Vec<String> = partial
        .grouped_exceptions()
        .iter()
        .map(|group| group.error_code.clone())
        .collect();
    assert!(
        codes.iter().any(|code| code == "directory_read_error"),
        "codes={codes:?}"
    );
    service
        .bulk_action(
            &auth,
            job_id,
            TransferBulkAction::RetryFailed,
            1_980_002_000,
        )
        .unwrap();
    service.resume_job(&auth, job_id, 1_980_002_001).unwrap();
    let still_partial = wait(&service, &auth, job_id);
    assert_eq!(still_partial.state(), TransferJobState::Partial);
    assert!(!dest.join("enum-src/nested/child-a.txt").exists());
    service
        .set_fault_for_test(&auth, job_id, None, 1_980_002_002)
        .unwrap();
    service
        .bulk_action(
            &auth,
            job_id,
            TransferBulkAction::RetryFailed,
            1_980_002_003,
        )
        .unwrap();
    service.resume_job(&auth, job_id, 1_980_002_004).unwrap();
    let done = wait(&service, &auth, job_id);
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert_eq!(
        fs::read(dest.join("enum-src/nested/child-a.txt")).unwrap(),
        b"a"
    );
    assert_eq!(
        fs::read(dest.join("enum-src/nested/child-b.txt")).unwrap(),
        b"b"
    );
    assert_eq!(
        fs::read(dest.join("enum-src/healthy.txt")).unwrap(),
        b"healthy"
    );
}

#[test]
fn concurrent_resume_from_two_service_instances_claims_once() {
    let (dir, service, auth) = fixture();
    let src = dir.path().join("src.bin");
    let dest = dir.path().join("dest");
    fs::create_dir_all(&dest).unwrap();
    write(&src, &vec![9u8; 200_000]);
    let mut request = TransferRequest::new(TransferKind::Copy, vec![src.clone()], dest.clone());
    request.options.rate_limit_bytes_per_sec = Some(256 * 1024);
    request.options.max_attempts = 1;
    let job = service.create_job(&auth, request, 1_980_003_000).unwrap();
    service.pause_job(&auth, job.id(), 1_980_003_001).unwrap();
    let profile_path = dir.path().join("profile");
    let profile_id = crate::session_store::profile_identity(&profile_path);
    let store2 = SqliteTaskStore::open_for_profile(
        profile_path.join(crate::session_store::SESSION_DATABASE_FILE),
        &profile_id,
    )
    .unwrap();
    let service2 = FileTransferService::new(store2, profile_id, Some(dir.path().join("orders")));
    let job_id = job.id();
    let barrier = Arc::new(std::sync::Barrier::new(3));
    let mut handles = Vec::new();
    for (service, now) in [(service.clone(), 1_980_003_010), (service2, 1_980_003_011)] {
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            let auth = RoutingAuthorization::owner();
            barrier.wait();
            service.resume_job(&auth, job_id, now).map(|_| ())
        }));
    }
    barrier.wait();
    let mut ok = 0;
    let mut errors = Vec::new();
    for handle in handles {
        match handle.join().unwrap() {
            Ok(()) => ok += 1,
            Err(error) => errors.push(error.code().to_string()),
        }
    }
    assert_eq!(
        ok, 1,
        "exactly one resume claims the job; errors={errors:?}"
    );
    assert_eq!(errors.len(), 1);
    assert!(
        errors[0] == "transfer_state_changed" || errors[0] == "transfer_state_invalid",
        "unexpected error: {errors:?}"
    );
    let done = wait(&service, &auth, job.id());
    assert_eq!(
        done.state(),
        TransferJobState::Completed,
        "{:?}",
        done.grouped_exceptions()
    );
    assert_eq!(fs::read(dest.join("src.bin")).unwrap(), vec![9u8; 200_000]);
    assert_no_temp_files(&dest);
}
