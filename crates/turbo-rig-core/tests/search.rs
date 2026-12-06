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

fn isolated_git(root: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .current_dir(root)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_CONFIG_SYSTEM")
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join(".fixture-config"))
        .env("GIT_AUTHOR_NAME", "fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.com")
        .env("GIT_COMMITTER_NAME", "fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.com")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git fixture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

async fn assert_search_tools(f: &Fixture, root: &std::path::Path, prefix: &str, blocked: bool) {
    let tools = BuiltinTools::register(&f.executor, root, &Limits::default()).unwrap();
    for (name, pattern) in [("search", "needle"), ("glob", "*")] {
        let id = format!("{prefix}-{name}");
        let proposal = tools
            .proposal(
                name,
                &id,
                json!({"pattern":pattern}),
                root.to_path_buf(),
                f.broker.generation().unwrap(),
            )
            .unwrap();
        let result = f
            .executor
            .execute(proposal, CancellationToken::new())
            .await
            .unwrap();
        if blocked {
            assert_eq!(result, ToolOutcome::Error, "{name}: {result:?}");
            assert!(tools.drain(std::time::Duration::from_secs(3)).await);
            let value = tools.take_result(&turbo_rig_core::CallId(id)).unwrap();
            assert_eq!(value["error"], "path_changed", "{name}: {value}");
        } else {
            let ToolOutcome::Success(value) = result else {
                panic!("{name}: {result:?}")
            };
            assert!(value.to_string().contains("visible.txt"), "{name}: {value}");
            assert!(
                !value.to_string().contains("private.txt"),
                "{name}: {value}"
            );
        }
    }
}

#[tokio::test]
async fn anchored_global_excludes_use_repository_root_from_registered_subdirectory() {
    const CHILD: &str = "TURBO_RIG_ANCHORED_EXCLUDES";
    if std::env::var_os(CHILD).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let excludes = dir.path().join("excludes");
        std::fs::write(&excludes, "").unwrap();
        let global = dir.path().join("global");
        std::fs::write(
            &global,
            format!("[core]\n excludesFile = {}\n", excludes.display()),
        )
        .unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "anchored_global_excludes_use_repository_root_from_registered_subdirectory",
                "--nocapture",
            ])
            .env(CHILD, excludes)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env("GIT_CONFIG_GLOBAL", global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let excludes = std::path::PathBuf::from(std::env::var_os(CHILD).unwrap());
    for repository in [true, false] {
        let f = Fixture::new(ApprovalMode::Dangerous, 64);
        let root = &f.paths.project_root;
        if repository {
            isolated_git(root, &["init", "-q"]);
        }
        let sub = root.join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("private.txt"), "needle\n").unwrap();
        let tools = BuiltinTools::register(&f.executor, &sub, &Limits::default()).unwrap();
        for (index, pattern) in ["/sub/private.txt", "/private.txt"].into_iter().enumerate() {
            std::fs::write(&excludes, format!("{pattern}\n")).unwrap();
            let ignored = if repository {
                let git = std::process::Command::new("git")
                    .args(["check-ignore", "--no-index", "--quiet", "sub/private.txt"])
                    .current_dir(root)
                    .output()
                    .unwrap();
                assert!(
                    matches!(git.status.code(), Some(0 | 1)),
                    "{}",
                    String::from_utf8_lossy(&git.stderr)
                );
                let ignored = git.status.success();
                assert_eq!(ignored, index == 0);
                ignored
            } else {
                index == 1
            };
            for (name, query) in [("search", "needle"), ("glob", "*")] {
                let proposal = tools
                    .proposal(
                        name,
                        &format!("anchor-{index}-{name}"),
                        json!({"pattern":query}),
                        sub.clone(),
                        f.broker.generation().unwrap(),
                    )
                    .unwrap();
                let outcome = f
                    .executor
                    .execute(proposal, CancellationToken::new())
                    .await
                    .unwrap();
                let ToolOutcome::Success(value) = outcome else {
                    panic!("{outcome:?}")
                };
                let key = if name == "search" { "matches" } else { "paths" };
                assert_eq!(
                    value[key].as_array().unwrap().is_empty(),
                    ignored,
                    "repository={repository}, {pattern}, {name}: {value}"
                );
            }
        }
    }
}

#[tokio::test]
async fn linked_worktree_search_and_glob_honor_common_excludes() {
    if std::env::var_os("TURBO_RIG_WORKTREE_FIXTURE").is_none() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("empty-git-config");
        std::fs::write(&global, "").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "linked_worktree_search_and_glob_honor_common_excludes",
                "--nocapture",
            ])
            .env("TURBO_RIG_WORKTREE_FIXTURE", "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", global)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    let source = f._dir.path().join("source");
    std::fs::create_dir(&source).unwrap();
    isolated_git(&source, &["init", "-q"]);
    std::fs::write(source.join("visible.txt"), "needle\n").unwrap();
    isolated_git(&source, &["add", "visible.txt"]);
    isolated_git(&source, &["commit", "-qm", "fixture"]);
    isolated_git(
        &source,
        &["worktree", "add", "-q", "--detach", root.to_str().unwrap()],
    );
    assert!(root.join(".git").is_file());
    std::fs::write(source.join(".git/info/exclude"), "private.txt\n").unwrap();
    let gitdir = std::fs::read_to_string(root.join(".git")).unwrap();
    let gitdir = std::path::PathBuf::from(gitdir.trim().strip_prefix("gitdir: ").unwrap());
    std::fs::create_dir_all(gitdir.join("info")).unwrap();
    std::fs::write(gitdir.join("info/exclude"), "visible.txt\n").unwrap();
    std::fs::write(root.join("private.txt"), "needle\n").unwrap();
    assert_search_tools(&f, root, "linked-worktree", false).await;
}

#[tokio::test]
async fn local_git_excludes_override_is_honored_by_search_and_glob() {
    if std::env::var_os("TURBO_RIG_LOCAL_EXCLUDES_FIXTURE").is_none() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("global.conf");
        let ignores = dir.path().join("global-ignore");
        std::fs::write(&ignores, "visible.txt\n").unwrap();
        std::fs::write(
            &global,
            format!("[core]\n excludesFile = {}\n", ignores.display()),
        )
        .unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "local_git_excludes_override_is_honored_by_search_and_glob",
                "--nocapture",
            ])
            .env("TURBO_RIG_LOCAL_EXCLUDES_FIXTURE", "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", global)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    isolated_git(root, &["init", "-q"]);
    let ignores = f._dir.path().join("local-ignore");
    std::fs::write(&ignores, "private.txt\n").unwrap();
    isolated_git(
        root,
        &[
            "config",
            "--local",
            "core.excludesFile",
            ignores.to_str().unwrap(),
        ],
    );
    std::fs::write(root.join("visible.txt"), "needle\n").unwrap();
    std::fs::write(root.join("private.txt"), "needle\n").unwrap();
    assert_search_tools(&f, root, "local-excludes", false).await;
}

#[tokio::test]
async fn relative_local_git_excludes_fail_closed_for_both_tools() {
    if std::env::var_os("TURBO_RIG_RELATIVE_FIXTURE").is_none() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("empty-config");
        std::fs::write(&global, "").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "relative_local_git_excludes_fail_closed_for_both_tools",
                "--nocapture",
            ])
            .env("TURBO_RIG_RELATIVE_FIXTURE", "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", global)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    isolated_git(root, &["init", "-q"]);
    isolated_git(
        root,
        &["config", "--local", "core.excludesFile", "private-ignore"],
    );
    std::fs::write(root.join("private-ignore"), "private.txt\n").unwrap();
    std::fs::write(root.join("visible.txt"), "needle\n").unwrap();
    std::fs::write(root.join("private.txt"), "needle\n").unwrap();
    assert_search_tools(&f, root, "relative-local", true).await;
}

#[tokio::test]
async fn local_git_include_fails_closed_for_search_and_glob() {
    if std::env::var_os("TURBO_RIG_LOCAL_INCLUDE_FIXTURE").is_none() {
        let dir = tempfile::tempdir().unwrap();
        let global = dir.path().join("empty-git-config");
        std::fs::write(&global, "").unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "local_git_include_fails_closed_for_search_and_glob",
                "--nocapture",
            ])
            .env("TURBO_RIG_LOCAL_INCLUDE_FIXTURE", "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", global)
            .env("HOME", dir.path())
            .env("XDG_CONFIG_HOME", dir.path())
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_DIR")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_WORK_TREE")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let f = Fixture::new(ApprovalMode::Dangerous, 64);
    let root = &f.paths.project_root;
    isolated_git(root, &["init", "-q"]);
    isolated_git(root, &["config", "--local", "include.path", "missing"]);
    std::fs::write(root.join("visible.txt"), "needle\n").unwrap();
    assert_search_tools(&f, root, "local-include", true).await;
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
