#![allow(dead_code)]
mod support {
    pub mod approval;
}
use serde_json::{Value, json};
use support::approval::Fixture;
use tokio_util::sync::CancellationToken;
use turbo_rig_core::{
    Limits,
    approval::{ApprovalMode, ToolOutcome},
    tools::BuiltinTools,
};

async fn call(f: &Fixture, tools: &BuiltinTools, name: &str, id: &str, args: Value) -> Value {
    let p = tools
        .proposal(
            name,
            id,
            args,
            f.paths.project_root.clone(),
            f.broker.generation().unwrap(),
        )
        .unwrap();
    match f
        .executor
        .execute(p, CancellationToken::new())
        .await
        .unwrap()
    {
        ToolOutcome::Success(v) => v,
        ToolOutcome::Error | ToolOutcome::Cancelled => {
            assert!(tools.drain(std::time::Duration::from_secs(2)).await);
            tools
                .take_result(&turbo_rig_core::CallId(id.into()))
                .expect("error detail")
        }
        other => panic!("{other:?}"),
    }
}
#[tokio::test]
async fn overwrite_preview_binds_current_contents() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    let path = root.join("file");
    std::fs::write(&path, "first").unwrap();
    let tools = BuiltinTools::register(&f.executor, root, &Limits::default()).unwrap();
    let proposal = tools
        .proposal(
            "write_file",
            "write-race",
            json!({"path":"file","content":"replacement","overwrite":true}),
            root.clone(),
            f.broker.generation().unwrap(),
        )
        .unwrap();
    std::fs::write(&path, "changed").unwrap();
    let outcome = f.executor.execute(proposal, CancellationToken::new()).await;
    assert!(!matches!(outcome, Ok(ToolOutcome::Success(_))));
    assert_eq!(std::fs::read(&path).unwrap(), b"changed");
}

#[tokio::test]
async fn read_output_is_sanitized_and_bounded() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    std::fs::write(
        root.join("file"),
        format!("hello\x1b[31m{}", "x".repeat(200)),
    )
    .unwrap();
    let limits = Limits {
        tool_output_bytes: 128,
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, root, &limits).unwrap();
    let result = call(&f, &tools, "read_file", "bounded", json!({"path":"file"})).await;
    let encoded = serde_json::to_vec(&result).unwrap();
    assert!(encoded.len() <= limits.tool_output_bytes);
    assert!(!result["text"].as_str().unwrap_or("").contains('\x1b'));
    assert_eq!(result["truncated"], true);
}

#[tokio::test]
async fn large_edit_preview_binds_complete_snapshots_without_full_content() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    let before = format!("{}needle{}", "a".repeat(40_000), "z".repeat(40_000));
    std::fs::write(root.join("file"), &before).unwrap();
    let tools = BuiltinTools::register(&f.executor, root, &Limits::default()).unwrap();
    let p = tools
        .proposal(
            "edit_file",
            "large-edit",
            json!({"path":"file","old_text":"needle","new_text":"new"}),
            root.clone(),
            f.broker.generation().unwrap(),
        )
        .unwrap();
    let preview = p.preview.as_ref().unwrap();
    assert!(preview.len() < 4096);
    assert!(preview.contains("before sha256:"));
    assert!(preview.contains("after sha256:"));
    assert!(preview.contains("needle"));
    assert!(preview.contains("new"));
    let ToolOutcome::Success(value) = f
        .executor
        .execute(p, CancellationToken::new())
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(value["before"], before);
    assert_eq!(
        std::fs::read_to_string(root.join("file")).unwrap(),
        before.replacen("needle", "new", 1)
    );
}

#[tokio::test]
async fn fifo_read_returns_without_waiting_for_a_writer() {
    use std::{os::unix::ffi::OsStrExt, time::Duration};
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    let fifo = root.join("fifo");
    let status = std::process::Command::new("mkfifo")
        .arg(std::ffi::OsStr::from_bytes(fifo.as_os_str().as_bytes()))
        .status()
        .unwrap();
    assert!(status.success());
    let tools = BuiltinTools::register(&f.executor, root, &Limits::default()).unwrap();
    let value = tokio::time::timeout(
        Duration::from_secs(3),
        call(&f, &tools, "read_file", "fifo", json!({"path":"fifo"})),
    )
    .await
    .unwrap();
    assert_eq!(value["error"], "not_regular_file");
}

#[tokio::test]
async fn reads_real_utf8_and_reports_binary_or_oversize() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    std::fs::write(root.join("text"), "hello\n").unwrap();
    std::fs::write(root.join("binary"), b"a\0b").unwrap();
    std::fs::write(root.join("large"), "123456789").unwrap();
    let limits = Limits {
        file_read_bytes: 8,
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, root, &limits).unwrap();
    assert_eq!(
        call(&f, &tools, "read_file", "read-1", json!({"path":"text"})).await["text"],
        "hello\n"
    );
    assert_eq!(
        call(&f, &tools, "read_file", "read-2", json!({"path":"binary"})).await["error"],
        "binary_file"
    );
    assert_eq!(
        call(&f, &tools, "read_file", "read-3", json!({"path":"large"})).await["error"],
        "file_too_large"
    );
}
#[tokio::test]
async fn overlapping_edits_are_rejected_without_mutation() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    let path = root.join("file");
    let tools = BuiltinTools::register(&f.executor, root, &Limits::default()).unwrap();
    for (index, (before, needle)) in [("aaa", "aa"), ("ééé", "éé"), ("🙂🙂🙂", "🙂🙂")]
        .into_iter()
        .enumerate()
    {
        std::fs::write(&path, before).unwrap();
        let result = call(
            &f,
            &tools,
            "edit_file",
            &format!("overlap-{index}"),
            json!({"path":"file", "old_text":needle, "new_text":"changed"}),
        )
        .await;
        assert_eq!(result["error"], "non_unique_match", "{before}: {result}");
        assert_eq!(std::fs::read(&path).unwrap(), before.as_bytes());
    }
    for (index, (before, needle, expected)) in [("aab", "aa", "xb"), ("éé🙂", "éé", "x🙂")]
        .into_iter()
        .enumerate()
    {
        std::fs::write(&path, before).unwrap();
        let result = call(
            &f,
            &tools,
            "edit_file",
            &format!("unique-{index}"),
            json!({"path":"file", "old_text":needle, "new_text":"x"}),
        )
        .await;
        assert_eq!(result["after"], expected);
        assert_eq!(std::fs::read(&path).unwrap(), expected.as_bytes());
    }
}

#[tokio::test]
async fn exact_edit_and_explicit_overwrite_preserve_bytes() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    let path = root.join("file");
    std::fs::write(&path, "one two two\n").unwrap();
    let tools = BuiltinTools::register(&f.executor, root, &Limits::default()).unwrap();
    assert_eq!(
        call(
            &f,
            &tools,
            "edit_file",
            "edit-1",
            json!({"path":"file","old_text":"two","new_text":"x"})
        )
        .await["error"],
        "non_unique_match"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"one two two\n");
    let result = call(
        &f,
        &tools,
        "edit_file",
        "edit-2",
        json!({"path":"file","old_text":"one","new_text":"1"}),
    )
    .await;
    assert_eq!(result["before"], "one two two\n");
    assert_eq!(result["after"], "1 two two\n");
    assert_eq!(
        call(
            &f,
            &tools,
            "write_file",
            "write-1",
            json!({"path":"file","content":"oops","overwrite":false})
        )
        .await["error"],
        "would_overwrite"
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"1 two two\n");
    assert_eq!(
        call(
            &f,
            &tools,
            "write_file",
            "write-2",
            json!({"path":"new","content":"created","overwrite":false})
        )
        .await["after"],
        "created"
    );
}
#[tokio::test]
async fn preview_exposes_symlink_target_and_outside_access() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    let outside = f._dir.path().join("outside");
    std::fs::write(&outside, "outside").unwrap();
    symlink(&outside, root.join("link")).unwrap();
    let tools = BuiltinTools::register(&f.executor, root, &Limits::default()).unwrap();
    let p = tools
        .proposal(
            "read_file",
            "link",
            json!({"path":"link"}),
            root.clone(),
            f.broker.generation().unwrap(),
        )
        .unwrap();
    let preview = p.preview.as_ref().unwrap();
    assert!(preview.contains(outside.to_str().unwrap()));
    assert!(preview.contains("outside project: true"));
    assert_eq!(
        match f
            .executor
            .execute(p, CancellationToken::new())
            .await
            .unwrap()
        {
            ToolOutcome::Success(v) => v,
            _ => panic!(),
        }["text"],
        "outside"
    );
}
