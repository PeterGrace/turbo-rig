//! The session store: privacy, atomicity, integrity, single-writer locking, bounded loading.

use std::{
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use proptest::prelude::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use turbo_rig_core::{
    AppError, CallId, ModelSelection, ProjectId, ProviderName, SessionId, ToolStatus, TurnId,
    runtime::Record,
    sessions::{
        FaultHook, SaveStage, SessionError, SessionSnapshot, SessionStore, TurnMarker, TurnState,
        events_from_records,
    },
};

fn project() -> ProjectId {
    ProjectId("/work/alpha".into())
}

fn sid(n: &str) -> SessionId {
    SessionId(n.into())
}

fn call(n: u32) -> CallId {
    CallId(format!("t1-c{n}"))
}

fn pair(n: u32, content: &str) -> Vec<Record> {
    vec![
        Record::ToolCall {
            call: call(n),
            model_id: format!("m{n}"),
            name: "read_file".into(),
            arguments: json!({"path": "a.txt"}),
        },
        Record::ToolResult {
            call: call(n),
            model_id: format!("m{n}"),
            name: "read_file".into(),
            status: ToolStatus::Success,
            content: content.into(),
        },
    ]
}

fn snapshot(session: &str, sequence: u64) -> SessionSnapshot {
    let mut history = vec![Record::User("fix the build".into())];
    history.extend(pair(1, "file contents"));
    history.push(Record::Assistant("done".into()));
    SessionSnapshot {
        project: project(),
        session: sid(session),
        sequence,
        model: Some(ModelSelection {
            provider: ProviderName("local".into()),
            model: "alpha".into(),
        }),
        events: events_from_records(&history),
        history,
        turns: vec![TurnMarker {
            turn: TurnId(1),
            state: TurnState::Completed,
        }],
    }
}

fn store() -> (tempfile::TempDir, SessionStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new(dir.path().join("state"));
    (dir, store)
}

fn kind(error: AppError) -> SessionError {
    match error {
        AppError::Session(e) => e,
        other => panic!("expected a session error, got {other:?}"),
    }
}

/// The saved file of `session`, found without the store's help.
fn file_of(store: &SessionStore, session: &str) -> PathBuf {
    let projects = store.root().join("projects");
    std::fs::read_dir(projects)
        .unwrap()
        .flatten()
        .map(|dir| dir.path().join(format!("{session}.session")))
        .find(|path| path.exists())
        .unwrap_or_else(|| panic!("{session} is not saved"))
}

fn files_under(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out
}

/// Rewrite the payload of a saved file and fix its length and digest, as an editor who
/// understands the format would. Leaves the header otherwise alone.
fn rewrite(path: &Path, edit: impl FnOnce(&mut Value)) {
    let bytes = std::fs::read(path).unwrap();
    let split = bytes.iter().position(|b| *b == b'\n').unwrap();
    let mut header: Value = serde_json::from_slice(&bytes[..split]).unwrap();
    let mut payload: Value = serde_json::from_slice(&bytes[split + 1..]).unwrap();
    edit(&mut payload);
    let body = serde_json::to_vec(&payload).unwrap();
    header["payload_len"] = json!(body.len());
    header["payload_sha256"] = json!(format!("{:x}", Sha256::digest(&body)));
    let mut out = serde_json::to_vec(&header).unwrap();
    out.push(b'\n');
    out.extend_from_slice(&body);
    std::fs::write(path, out).unwrap();
}

fn rewrite_header(path: &Path, edit: impl FnOnce(&mut Value)) {
    let bytes = std::fs::read(path).unwrap();
    let split = bytes.iter().position(|b| *b == b'\n').unwrap();
    let mut header: Value = serde_json::from_slice(&bytes[..split]).unwrap();
    edit(&mut header);
    let mut out = serde_json::to_vec(&header).unwrap();
    out.extend_from_slice(&bytes[split..]);
    std::fs::write(path, out).unwrap();
}

#[test]
fn round_trip_restores_everything_saved() {
    let (_dir, store) = store();
    let saved = snapshot("s1", 1);
    store.save(&saved).unwrap();
    assert_eq!(store.load(&project(), &sid("s1")).unwrap(), saved);
}

#[test]
fn files_and_directories_are_owner_only_whatever_the_umask() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(store.root()), 0o700);
    assert_eq!(mode(&store.root().join("projects")), 0o700);
    let file = file_of(&store, "s1");
    assert_eq!(mode(file.parent().unwrap()), 0o700);
    for path in files_under(store.root()) {
        assert_eq!(mode(&path), 0o600, "{path:?}");
    }
}

#[test]
fn a_file_readable_by_others_is_refused_and_not_listed() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let file = file_of(&store, "s1");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
    let error = store.load(&project(), &sid("s1")).unwrap_err();
    assert_eq!(kind(error), SessionError::Insecure);
    assert!(store.list(&project()).unwrap().is_empty());
    // Saving over it is refused too: the loose copy is not silently replaced and re-trusted.
    let error = store.save(&snapshot("s1", 2)).unwrap_err();
    assert_eq!(kind(error), SessionError::Insecure);
}

#[test]
fn a_directory_open_to_others_is_refused() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let project_dir = file_of(&store, "s1").parent().unwrap().to_path_buf();
    std::fs::set_permissions(&project_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(
        kind(store.load(&project(), &sid("s1")).unwrap_err()),
        SessionError::Insecure
    );
    assert_eq!(
        kind(store.save(&snapshot("s1", 2)).unwrap_err()),
        SessionError::Insecure
    );
}

#[test]
fn a_symlink_in_place_of_the_file_is_not_followed() {
    let (dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let file = file_of(&store, "s1");
    let elsewhere = dir.path().join("elsewhere");
    std::fs::rename(&file, &elsewhere).unwrap();
    symlink(&elsewhere, &file).unwrap();
    assert_eq!(
        kind(store.load(&project(), &sid("s1")).unwrap_err()),
        SessionError::Insecure
    );
}

#[test]
fn a_fifo_in_place_of_the_file_does_not_block() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let file = file_of(&store, "s1");
    std::fs::remove_file(&file).unwrap();
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &file,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        0,
    )
    .unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let probe = store.clone();
    std::thread::spawn(move || {
        let _ = tx.send(probe.load(&project(), &sid("s1")));
    });
    let result = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("load blocked on a FIFO");
    assert!(result.is_err());
}

#[test]
fn hard_linked_or_foreign_files_are_not_trusted() {
    let (dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let file = file_of(&store, "s1");
    std::fs::hard_link(&file, dir.path().join("second-name")).unwrap();
    assert_eq!(
        kind(store.load(&project(), &sid("s1")).unwrap_err()),
        SessionError::Insecure
    );
}

#[test]
fn garbage_and_partial_last_write_are_corrupt_not_trusted() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let file = file_of(&store, "s1");
    let whole = std::fs::read(&file).unwrap();
    for keep in [0, 1, 20, whole.len() / 2, whole.len() - 1] {
        std::fs::write(&file, &whole[..keep]).unwrap();
        assert_eq!(
            kind(store.load(&project(), &sid("s1")).unwrap_err()),
            SessionError::Corrupt,
            "{keep} bytes"
        );
    }
    std::fs::write(&file, b"not a session\n{}").unwrap();
    assert_eq!(
        kind(store.load(&project(), &sid("s1")).unwrap_err()),
        SessionError::Corrupt
    );
    // Extra bytes after the declared payload are not ignored.
    let mut longer = whole.clone();
    longer.extend_from_slice(b" ");
    std::fs::write(&file, longer).unwrap();
    assert_eq!(
        kind(store.load(&project(), &sid("s1")).unwrap_err()),
        SessionError::Corrupt
    );
}

#[test]
fn an_edited_payload_fails_its_digest() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let file = file_of(&store, "s1");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, text.replace("fix the build", "fix the buold")).unwrap();
    assert_eq!(
        kind(store.load(&project(), &sid("s1")).unwrap_err()),
        SessionError::Corrupt
    );
}

#[test]
fn an_unsupported_version_is_refused_not_guessed_at() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let file = file_of(&store, "s1");
    rewrite_header(&file, |h| h["version"] = json!(2));
    assert_eq!(
        kind(store.load(&project(), &sid("s1")).unwrap_err()),
        SessionError::UnsupportedVersion
    );
    // Listing skips it, and a save never overwrites a newer format.
    assert!(store.list(&project()).unwrap().is_empty());
    assert_eq!(
        kind(store.save(&snapshot("s1", 2)).unwrap_err()),
        SessionError::UnsupportedVersion
    );
}

#[test]
fn unknown_fields_are_refused_so_approvals_cannot_ride_along() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let file = file_of(&store, "s1");
    rewrite(&file, |p| {
        p["approvals"] = json!([{"tool": "shell", "decision": "allow"}]);
    });
    assert_eq!(
        kind(store.load(&project(), &sid("s1")).unwrap_err()),
        SessionError::Corrupt
    );
}

#[test]
fn a_result_with_no_matching_call_is_corrupt() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let file = file_of(&store, "s1");
    rewrite(&file, |p| {
        let history = p["history"].as_array_mut().unwrap();
        // Drop the call but keep its result.
        history.retain(|r| r["type"] != "tool_call");
    });
    assert_eq!(
        kind(store.load(&project(), &sid("s1")).unwrap_err()),
        SessionError::Corrupt
    );
}

#[test]
fn a_header_that_disagrees_with_the_payload_is_corrupt() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let file = file_of(&store, "s1");
    rewrite(&file, |p| p["sequence"] = json!(9));
    assert_eq!(
        kind(store.load(&project(), &sid("s1")).unwrap_err()),
        SessionError::Corrupt
    );
}

#[test]
fn a_session_of_another_project_is_not_loaded() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    // The other project has nothing saved.
    let other = ProjectId("/work/beta".into());
    assert_eq!(
        kind(store.load(&other, &sid("s1")).unwrap_err()),
        SessionError::NotFound
    );
    assert!(store.list(&other).unwrap().is_empty());
    // A file copied into the other project's directory is recognised by its content.
    let mut elsewhere = snapshot("s2", 1);
    elsewhere.project = other.clone();
    store.save(&elsewhere).unwrap();
    let from = file_of(&store, "s1");
    let to = file_of(&store, "s2").with_file_name("s1.session");
    assert_ne!(from.parent(), to.parent());
    std::fs::copy(&from, &to).unwrap();
    std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        kind(store.load(&other, &sid("s1")).unwrap_err()),
        SessionError::ProjectMismatch
    );
    assert!(
        store
            .list(&other)
            .unwrap()
            .iter()
            .all(|s| s.session != sid("s1"))
    );
}

#[test]
fn identifiers_cannot_escape_the_store() {
    let (dir, store) = store();
    for bad in ["../x", "a/b", "", ".hidden", "a b", &"x".repeat(65)] {
        let mut snap = snapshot("s1", 1);
        snap.session = sid(bad);
        assert_eq!(
            kind(store.save(&snap).unwrap_err()),
            SessionError::InvalidId,
            "{bad:?}"
        );
        assert_eq!(
            kind(store.load(&project(), &sid(bad)).unwrap_err()),
            SessionError::InvalidId
        );
        assert_eq!(
            kind(store.delete(&project(), &sid(bad)).unwrap_err()),
            SessionError::InvalidId
        );
    }
    assert!(!dir.path().join("x").exists());
}

#[test]
fn a_second_writer_with_the_same_or_older_sequence_conflicts() {
    let (_dir, a) = store();
    let b = SessionStore::new(a.root());
    a.save(&snapshot("s1", 1)).unwrap();
    b.save(&snapshot("s1", 2)).unwrap();
    // `a` still believes the next save is 2.
    assert_eq!(
        kind(a.save(&snapshot("s1", 2)).unwrap_err()),
        SessionError::Conflict
    );
    assert_eq!(
        kind(a.save(&snapshot("s1", 1)).unwrap_err()),
        SessionError::Conflict
    );
    a.save(&snapshot("s1", 3)).unwrap();
    assert_eq!(b.load(&project(), &sid("s1")).unwrap().sequence, 3);
}

#[test]
fn a_session_is_open_in_one_place_and_cannot_be_deleted_from_another() {
    let (_dir, a) = store();
    let b = SessionStore::new(a.root());
    a.save(&snapshot("s1", 1)).unwrap();
    let claim = a.claim(&project(), &sid("s1")).unwrap();
    assert_eq!(
        kind(b.claim(&project(), &sid("s1")).unwrap_err()),
        SessionError::Locked
    );
    assert_eq!(
        kind(b.delete(&project(), &sid("s1")).unwrap_err()),
        SessionError::Locked
    );
    assert!(
        b.load(&project(), &sid("s1")).is_ok(),
        "reading needs no claim"
    );
    drop(claim);
    let _again = b.claim(&project(), &sid("s1")).unwrap();
}

#[test]
fn a_failed_save_keeps_the_previous_valid_snapshot_at_every_step() {
    for stage in [SaveStage::Write, SaveStage::Sync, SaveStage::Rename] {
        let (_dir, plain) = store();
        plain.save(&snapshot("s1", 1)).unwrap();
        let fail = Arc::new(AtomicBool::new(true));
        let flag = fail.clone();
        let faulty =
            SessionStore::new(plain.root()).with_fault_hook(FaultHook(Arc::new(move |at| {
                if at == stage && flag.load(Ordering::SeqCst) {
                    Err(std::io::Error::from_raw_os_error(28)) // ENOSPC
                } else {
                    Ok(())
                }
            })));
        let mut next = snapshot("s1", 2);
        next.history.push(Record::Assistant("later".into()));
        let error = faulty.save(&next).unwrap_err();
        assert!(matches!(kind(error), SessionError::Io(_)), "{stage:?}");
        let loaded = plain.load(&project(), &sid("s1")).unwrap();
        assert_eq!(loaded, snapshot("s1", 1), "{stage:?}: previous copy intact");
        let leftovers: Vec<_> = files_under(plain.root())
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{stage:?}: {leftovers:?}");
        // The same sequence can be retried once the fault clears.
        fail.store(false, Ordering::SeqCst);
        faulty.save(&next).unwrap();
        assert_eq!(plain.load(&project(), &sid("s1")).unwrap(), next);
    }
}

#[test]
fn a_directory_flush_failure_is_reported_as_uncertain_not_as_success() {
    let (_dir, plain) = store();
    let faulty = SessionStore::new(plain.root()).with_fault_hook(FaultHook(Arc::new(|at| {
        if at == SaveStage::SyncDir {
            Err(std::io::Error::from_raw_os_error(5))
        } else {
            Ok(())
        }
    })));
    let error = faulty.save(&snapshot("s1", 1)).unwrap_err();
    assert_eq!(kind(error), SessionError::SaveUncertain);
    assert_eq!(plain.load(&project(), &sid("s1")).unwrap().sequence, 1);
}

#[test]
fn a_crashed_save_leaves_a_temp_file_that_is_neither_loaded_nor_listed_and_is_swept() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let file = file_of(&store, "s1");
    let stale = file.with_file_name(".s1.deadbeef.tmp");
    std::fs::write(&stale, b"half a snapshot").unwrap();
    assert_eq!(
        store.load(&project(), &sid("s1")).unwrap(),
        snapshot("s1", 1)
    );
    assert_eq!(store.list(&project()).unwrap().len(), 1);
    store.save(&snapshot("s1", 2)).unwrap();
    assert!(!stale.exists(), "the next save sweeps it");
}

#[test]
fn listing_reads_headers_only_so_a_huge_history_is_never_loaded_to_list() {
    let (_dir, store) = store();
    let mut big = snapshot("s1", 1);
    big.history
        .push(Record::Assistant("x".repeat(4 * 1024 * 1024)));
    store.save(&big).unwrap();
    store.save(&snapshot("s2", 1)).unwrap();
    // Wreck the body of s1: only a reader that never touched it can still list it.
    let file = file_of(&store, "s1");
    let mut bytes = std::fs::read(&file).unwrap();
    let split = bytes.iter().position(|b| *b == b'\n').unwrap();
    bytes.truncate(split + 100);
    std::fs::write(&file, bytes).unwrap();
    let listed = store.list(&project()).unwrap();
    assert_eq!(listed.len(), 2);
    let summary = listed.iter().find(|s| s.session == sid("s1")).unwrap();
    assert_eq!((summary.sequence, summary.turns), (1, 1));
    assert_eq!(summary.title, "fix the build");
    assert_eq!(
        kind(store.load(&project(), &sid("s1")).unwrap_err()),
        SessionError::Corrupt
    );
}

#[test]
fn loading_is_bounded_before_the_body_is_read() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    // A header that claims a huge body is refused outright, not allocated for.
    rewrite_header(&file_of(&store, "s1"), |h| {
        h["payload_len"] = json!(u64::MAX - 2)
    });
    assert_eq!(
        kind(store.load(&project(), &sid("s1")).unwrap_err()),
        SessionError::TooLarge
    );
    // And a store configured with a smaller bound refuses to save past it.
    let small = SessionStore::new(store.root()).with_max_bytes(64);
    assert_eq!(
        kind(small.save(&snapshot("s3", 1)).unwrap_err()),
        SessionError::TooLarge
    );
}

#[test]
fn deleting_removes_the_session_and_everything_left_of_it() {
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    store.save(&snapshot("s2", 1)).unwrap();
    let file = file_of(&store, "s1");
    std::fs::write(file.with_file_name(".s1.abc.tmp"), b"x").unwrap();
    store.delete(&project(), &sid("s1")).unwrap();
    assert_eq!(
        kind(store.load(&project(), &sid("s1")).unwrap_err()),
        SessionError::NotFound
    );
    assert_eq!(
        kind(store.delete(&project(), &sid("s1")).unwrap_err()),
        SessionError::NotFound
    );
    let names: Vec<String> = files_under(store.root())
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    // Only the coordination files may remain, and they hold no conversation.
    assert!(
        names
            .iter()
            .filter(|n| n.contains("s1"))
            .all(|n| n.ends_with(".lock") || n.ends_with(".save")),
        "{names:?}"
    );
    assert_eq!(store.list(&project()).unwrap().len(), 1);
}

/// A claimant that opened the lock file before a delete must still exclude a later one: the
/// lock file keeps its identity across the delete, so there is only one lock to take.
#[test]
fn deleting_does_not_replace_the_lock_files() {
    use std::os::unix::fs::MetadataExt;
    let (_dir, store) = store();
    store.save(&snapshot("s1", 1)).unwrap();
    let claim = store.claim(&project(), &sid("s1")).unwrap();
    let dir = file_of(&store, "s1").parent().unwrap().to_path_buf();
    drop(claim);
    let inodes = |dir: &Path| {
        ["s1.lock", ".s1.save"].map(|n| std::fs::metadata(dir.join(n)).map(|m| m.ino()).ok())
    };
    let before = inodes(&dir);
    assert!(before.iter().all(Option::is_some), "{before:?}");
    store.delete(&project(), &sid("s1")).unwrap();
    assert_eq!(
        inodes(&dir),
        before,
        "delete must not unlink or replace lock files"
    );
    // Re-created session: a held claim still excludes a second one.
    store.save(&snapshot("s1", 1)).unwrap();
    let first = store.claim(&project(), &sid("s1")).unwrap();
    assert_eq!(
        kind(store.claim(&project(), &sid("s1")).unwrap_err()),
        SessionError::Locked
    );
    drop(first);
}

#[test]
fn secret_shaped_text_never_reaches_the_file() {
    let (_dir, store) = store();
    let bearer = "Authorization: Bearer abcdefghijklmnop1234567890";
    let pem = concat!(
        "-----BEGIN ",
        "RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\n-----END ",
        "RSA PRIVATE KEY-----"
    );
    let token = concat!("gh", "p_", "0123456789abcdefghijABCDEFGHIJ012345");
    let mut snap = snapshot("s1", 1);
    snap.history = vec![
        Record::User(format!("use {token} and {bearer}")),
        Record::ToolCall {
            call: call(1),
            model_id: "m1".into(),
            name: "shell".into(),
            arguments: json!({"command": "curl", "password": "hunter2hunter2", "note": pem}),
        },
        Record::ToolResult {
            call: call(1),
            model_id: "m1".into(),
            name: "shell".into(),
            status: ToolStatus::Success,
            content: format!("{pem}\n{token}"),
        },
    ];
    snap.events = events_from_records(&snap.history);
    store.save(&snap).unwrap();
    let raw = std::fs::read_to_string(file_of(&store, "s1")).unwrap();
    for secret in [
        token,
        "abcdefghijklmnop1234567890",
        "hunter2hunter2",
        "MIIEowIBAAKCAQEA",
    ] {
        assert!(!raw.contains(secret), "{secret} was persisted");
    }
    let loaded = store.load(&project(), &sid("s1")).unwrap();
    assert_eq!(loaded.history.len(), 3, "structure survives redaction");
    assert!(format!("{:?}", loaded).len() < 2000);
}

#[test]
fn debug_output_never_shows_conversation_text() {
    let snap = snapshot("s1", 1);
    let text = format!("{snap:?} {:?}", snap.events);
    assert!(!text.contains("fix the build") && !text.contains("file contents"));
}

fn arb_text() -> impl Strategy<Value = String> {
    "[a-z ]{0,40}"
}

fn arb_history() -> impl Strategy<Value = Vec<Record>> {
    // Turns of a user message, then zero or more answered tool calls, then a reply.
    prop::collection::vec(
        (
            arb_text(),
            prop::collection::vec((arb_text(), arb_text()), 0..3),
            arb_text(),
        ),
        0..6,
    )
    .prop_map(|turns| {
        let mut records = Vec::new();
        let mut n = 0;
        for (user, calls, reply) in turns {
            records.push(Record::User(user));
            for (arg, out) in calls {
                n += 1;
                records.push(Record::ToolCall {
                    call: call(n),
                    model_id: format!("m{n}"),
                    name: "read_file".into(),
                    arguments: json!({"path": arg}),
                });
                records.push(Record::ToolResult {
                    call: call(n),
                    model_id: format!("m{n}"),
                    name: "read_file".into(),
                    status: if out.len() % 2 == 0 {
                        ToolStatus::Success
                    } else {
                        ToolStatus::Uncertain
                    },
                    content: out,
                });
            }
            records.push(Record::Assistant(reply));
        }
        records
    })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    #[test]
    fn normalized_history_survives_a_save_and_load(history in arb_history()) {
        let (_dir, store) = store();
        let mut snap = snapshot("p1", 1);
        snap.events = events_from_records(&history);
        snap.history = history;
        store.save(&snap).unwrap();
        prop_assert_eq!(store.load(&project(), &sid("p1")).unwrap(), snap);
    }
}
