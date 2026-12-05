#![allow(dead_code)]
mod support {
    pub mod approval;
}
use serde_json::json;
use support::approval::Fixture;
use tokio_util::sync::CancellationToken;
use turbo_rig_core::{
    Limits,
    approval::{ApprovalMode, ToolOutcome},
    tools::BuiltinTools,
};

#[tokio::test]
async fn listing_is_sorted_sanitized_and_bounded() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    for name in ["z", "b\x1b[31m", "a"] {
        std::fs::write(f.paths.project_root.join(name), "x").unwrap();
    }
    let limits = Limits {
        tool_output_bytes: 128,
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, &f.paths.project_root, &limits).unwrap();
    let p = tools
        .proposal(
            "list_directory",
            "listing",
            json!({"path":"."}),
            f.paths.project_root.clone(),
            f.broker.generation().unwrap(),
        )
        .unwrap();
    let ToolOutcome::Success(value) = f
        .executor
        .execute(p, CancellationToken::new())
        .await
        .unwrap()
    else {
        panic!()
    };
    assert!(serde_json::to_vec(&value).unwrap().len() <= limits.tool_output_bytes);
    assert_eq!(value["entries"], json!(["a", "b", "z"]));
}

#[tokio::test]
async fn search_and_glob_respect_serialized_output_limit() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    for i in 0..20 {
        std::fs::write(
            f.paths.project_root.join(format!("file-{i:02}")),
            format!("needle\x1b[31m{}", "x".repeat(40)),
        )
        .unwrap();
    }
    let limits = Limits {
        tool_output_bytes: 128,
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, &f.paths.project_root, &limits).unwrap();
    for (name, pattern) in [("glob", "*"), ("search", "needle")] {
        let p = tools
            .proposal(
                name,
                name,
                json!({"pattern":pattern}),
                f.paths.project_root.clone(),
                f.broker.generation().unwrap(),
            )
            .unwrap();
        let ToolOutcome::Success(value) = f
            .executor
            .execute(p, CancellationToken::new())
            .await
            .unwrap()
        else {
            panic!()
        };
        assert!(serde_json::to_vec(&value).unwrap().len() <= limits.tool_output_bytes);
        assert_eq!(value["truncated"], true);
        assert!(!value.to_string().contains("\\u001b"));
    }
}

#[test]
fn global_git_config_is_respected_in_child_process() {
    let dir = tempfile::tempdir().unwrap();
    let system = dir.path().join("system.conf");
    let global = dir.path().join("global.conf");
    let system_ignore = dir.path().join("system-ignore");
    let global_ignore = dir.path().join("global ignore");
    std::fs::write(&system_ignore, "system-secret\n").unwrap();
    std::fs::write(&global_ignore, "/global-secret\n").unwrap();
    std::fs::write(
        &system,
        format!("[core]\n excludesFile = {}\n", system_ignore.display()),
    )
    .unwrap();
    std::fs::write(
        &global,
        format!(
            "[core]\n excludesFile = {}\n excludesFile = \"{}\"\n",
            system_ignore.display(),
            global_ignore.display()
        ),
    )
    .unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "global_git_config_child", "--nocapture"])
        .env("GIT_CONFIG_SYSTEM", &system)
        .env("GIT_CONFIG_GLOBAL", &global)
        .env_remove("GIT_CONFIG_NOSYSTEM")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env("TURBO_RIG_CONFIG_CHILD", "precedence")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn system_git_config_is_respected_in_child_process() {
    let dir = tempfile::tempdir().unwrap();
    let system = dir.path().join("system.conf");
    let global = dir.path().join("global.conf");
    let ignore = dir.path().join("ignore");
    std::fs::write(&ignore, "global-secret\n").unwrap();
    std::fs::write(
        &system,
        format!("[core]\n excludesFile = {}\n", ignore.display()),
    )
    .unwrap();
    std::fs::write(&global, "").unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "global_git_config_child", "--nocapture"])
        .env("GIT_CONFIG_SYSTEM", &system)
        .env("GIT_CONFIG_GLOBAL", &global)
        .env_remove("GIT_CONFIG_NOSYSTEM")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env("TURBO_RIG_CONFIG_CHILD", "precedence")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn uncertain_global_config_fails_closed_in_child_process() {
    let dir = tempfile::tempdir().unwrap();
    let global = dir.path().join("global.conf");
    let system = dir.path().join("system.conf");
    std::fs::write(&system, "").unwrap();
    for config in [
        "[include]\n path = missing\n",
        "[includeIf \"gitdir:foo\"]\n path = missing\n",
        "[include] # comment\\\n path = missing\n",
        "[core]\n excludesFile = \\\"bad\n",
    ] {
        std::fs::write(&global, config).unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "global_git_config_child", "--nocapture"])
            .env("GIT_CONFIG_SYSTEM", &system)
            .env("GIT_CONFIG_GLOBAL", &global)
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env("TURBO_RIG_CONFIG_CHILD", "reject")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[tokio::test]
async fn global_git_config_child() {
    let Some(mode) = std::env::var_os("TURBO_RIG_CONFIG_CHILD") else {
        return;
    };
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    for name in ["system-secret", "global-secret", "visible"] {
        std::fs::write(root.join(name), "needle").unwrap();
    }
    let tools = BuiltinTools::register(&f.executor, root, &Limits::default()).unwrap();
    for (name, pattern) in [("search", "needle"), ("glob", "*")] {
        let p = tools
            .proposal(
                name,
                name,
                json!({"pattern": pattern}),
                root.clone(),
                f.broker.generation().unwrap(),
            )
            .unwrap();
        let result = f
            .executor
            .execute(p, CancellationToken::new())
            .await
            .unwrap();
        if mode == "reject" {
            assert!(matches!(result, ToolOutcome::Error), "{result:?}");
        } else {
            let ToolOutcome::Success(value) = result else {
                panic!("{result:?}")
            };
            assert!(!value.to_string().contains("global-secret"), "{value}");
            assert!(value.to_string().contains("system-secret"), "{value}");
            assert!(value.to_string().contains("visible"), "{value}");
        }
    }
}

#[tokio::test]
async fn search_excludes_hidden_and_ignored_files() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    std::fs::write(
        root.join(".gitignore"),
        "private.txt\n!.secret\n!.hidden/\n",
    )
    .unwrap();
    std::fs::write(root.join("private.txt"), "needle").unwrap();
    std::fs::write(root.join(".secret"), "needle").unwrap();
    std::fs::create_dir(root.join(".hidden")).unwrap();
    std::fs::write(root.join(".hidden/secret"), "needle").unwrap();
    std::fs::write(root.join("visible.txt"), "needle").unwrap();
    let tools = BuiltinTools::register(&f.executor, root, &Limits::default()).unwrap();
    let p = tools
        .proposal(
            "search",
            "ignore",
            json!({"pattern":"needle"}),
            root.clone(),
            f.broker.generation().unwrap(),
        )
        .unwrap();
    let ToolOutcome::Success(value) = f
        .executor
        .execute(p, CancellationToken::new())
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(value["matches"].as_array().unwrap().len(), 1);
    assert_eq!(value["matches"][0]["path"], "visible.txt");
    let p = tools
        .proposal(
            "glob",
            "ignore-glob",
            json!({"pattern":"**/*"}),
            root.clone(),
            f.broker.generation().unwrap(),
        )
        .unwrap();
    let ToolOutcome::Success(value) = f
        .executor
        .execute(p, CancellationToken::new())
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(value["paths"], json!(["visible.txt"]));
}

#[tokio::test]
async fn search_respects_nested_ignore_precedence_and_symlinks() {
    use std::os::unix::fs::symlink;
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    std::fs::create_dir(root.join("nested")).unwrap();
    std::fs::write(root.join(".gitignore"), "*.txt\n!allowed.txt\n").unwrap();
    std::fs::write(root.join(".ignore"), "blocked.txt\n").unwrap();
    std::fs::write(root.join("nested/.gitignore"), "!local.txt\n!blocked.txt\n").unwrap();
    for path in [
        "allowed.txt",
        "denied.txt",
        "nested/local.txt",
        "nested/blocked.txt",
    ] {
        std::fs::write(root.join(path), "needle").unwrap();
    }
    symlink("allowed.txt", root.join("linked")).unwrap();
    let tools = BuiltinTools::register(&f.executor, root, &Limits::default()).unwrap();
    let p = tools
        .proposal(
            "search",
            "nested-ignore",
            json!({"pattern":"needle"}),
            root.clone(),
            f.broker.generation().unwrap(),
        )
        .unwrap();
    let ToolOutcome::Success(value) = f
        .executor
        .execute(p, CancellationToken::new())
        .await
        .unwrap()
    else {
        panic!()
    };
    let paths: Vec<_> = value["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["allowed.txt", "nested/local.txt"]);
}

#[tokio::test]
async fn search_returns_deterministic_prefix_when_directory_exceeds_bound() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    for i in (0..160).rev() {
        std::fs::write(root.join(format!("{i:03}")), "needle").unwrap();
    }
    let limits = Limits {
        tool_output_bytes: 128,
        ..Limits::default()
    };
    let tools = BuiltinTools::register(&f.executor, root, &limits).unwrap();
    let p = tools
        .proposal(
            "search",
            "bounded-prefix",
            json!({"pattern":"needle"}),
            root.clone(),
            f.broker.generation().unwrap(),
        )
        .unwrap();
    let ToolOutcome::Success(value) = f
        .executor
        .execute(p, CancellationToken::new())
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(value["matches"][0]["path"], "000");
    assert_eq!(value["truncated"], true);
}

#[tokio::test]
async fn search_returns_sorted_matching_paths() {
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    std::fs::write(f.paths.project_root.join("z"), "needle\n").unwrap();
    std::fs::write(f.paths.project_root.join("a"), "needle\n").unwrap();
    let tools =
        BuiltinTools::register(&f.executor, &f.paths.project_root, &Limits::default()).unwrap();
    let p = tools
        .proposal(
            "search",
            "search-1",
            json!({"pattern":"needle"}),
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
        ToolOutcome::Success(v) => assert_eq!(v["matches"][0]["path"], "a"),
        other => panic!("{other:?}"),
    }
}
