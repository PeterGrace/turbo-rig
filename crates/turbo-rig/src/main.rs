use std::io::IsTerminal;

use clap::Parser;
use turbo_rig::{cli::Cli, logging, terminal};
use turbo_rig_core::{
    AppError, RuntimeCommand, SessionId,
    auth::OAuthService,
    config::{CliOverrides, ConfigLoader, ConfigPaths, EnvOverrides},
    runtime::{Runtime, RuntimeConfig, RuntimeOptions},
    sessions::SessionStore,
};

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    if cli.check_config {
        let result = ConfigPaths::discover(cli.project.as_deref(), cli.config_dir.as_deref())
            .and_then(|paths| {
                let env = EnvOverrides::from_process()?;
                ConfigLoader::load(&paths, &env, &Default::default())
            });
        return match result {
            Ok(snapshot) if snapshot.unapplied_project.is_some() => {
                eprintln!(
                    "Project settings are untrusted and were not applied; review and approve them before use."
                );
                std::process::ExitCode::FAILURE
            }
            Ok(_) => {
                println!("Configuration is valid.");
                std::process::ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("Configuration check failed: {error}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    if cli.list_sessions {
        return match list_sessions(&cli) {
            Ok(()) => std::process::ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("turbo-rig: {error}");
                std::process::ExitCode::FAILURE
            }
        };
    }
    match run(&cli) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("turbo-rig: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// The session store, unless it would sit inside the project: saved conversations can hold
/// the user's code and must not end up in a repository.
fn session_store(project_root: &std::path::Path) -> Option<SessionStore> {
    let root = match SessionStore::default_root() {
        Ok(root) => root,
        Err(error) => {
            tracing::warn!("sessions are not saved: {error}");
            return None;
        }
    };
    let store = turbo_rig::sessions::store_outside(&root, project_root);
    if store.is_none() {
        tracing::warn!("sessions are not saved: the state directory is inside the project");
    }
    store
}

/// Print this project's saved sessions, one per line: id, turns, title.
fn list_sessions(cli: &Cli) -> Result<(), AppError> {
    let paths = ConfigPaths::discover(cli.project.as_deref(), cli.config_dir.as_deref())?;
    let Some(store) = session_store(&paths.project_root) else {
        return Err(AppError::Terminal("session storage is unavailable"));
    };
    for s in store.list(&paths.project_id)? {
        let title: String = s.title.chars().filter(|c| !c.is_control()).collect();
        println!("{}\t{} turn(s)\t{title}", s.session.0, s.turns);
    }
    Ok(())
}

/// Completes on SIGHUP or SIGTERM. If the handlers cannot be installed it never completes.
async fn terminal_closed() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut hangup), Ok(mut terminate)) = (
        signal(SignalKind::hangup()),
        signal(SignalKind::terminate()),
    ) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = hangup.recv() => {}
        _ = terminate.recv() => {}
    }
}

/// Load settings, start the runtime and run the interface until the user exits.
fn run(cli: &Cli) -> Result<(), AppError> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(AppError::Terminal("an interactive terminal is required"));
    }
    let paths = ConfigPaths::discover(cli.project.as_deref(), cli.config_dir.as_deref())?;
    let env = EnvOverrides::from_process()?;
    let cli_overrides = CliOverrides::default();
    let snapshot = ConfigLoader::load(&paths, &env, &cli_overrides)?;
    logging::init_private_log(&paths.global)?;
    let ui_state = turbo_rig_tui::UiStateStore::new(&paths.global);
    tracing::info!("starting turbo-rig");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|_| AppError::Terminal("starting the async runtime"))?;
    runtime.block_on(async {
        let (events, receiver) =
            tokio::sync::mpsc::channel(snapshot.settings.limits.control_events);
        // Credentials go to the OS store; if it is unavailable they stay in memory for this
        // process only, and the interface says so. Never to a file.
        let options = RuntimeOptions {
            oauth: Some(OAuthService::with_os_store(&paths.global)),
            sessions: session_store(&paths.project_root),
            ..RuntimeOptions::default()
        };
        let handle = Runtime::start_with_options(
            RuntimeConfig {
                paths,
                env,
                cli: cli_overrides,
                snapshot: snapshot.clone(),
            },
            events,
            options,
        )?;
        if let Some(id) = &cli.resume {
            handle
                .send(RuntimeCommand::ResumeSession(SessionId(id.clone())))
                .await?;
        }
        // A closed terminal (SIGHUP) or a termination request must still stop the owned
        // processes. Shutting the runtime down while the interface still drains its events
        // ends the interface loop, which restores the terminal as on any other exit.
        let watcher = tokio::spawn({
            let handle = handle.clone();
            async move {
                terminal_closed().await;
                let _ = handle.shutdown().await;
            }
        });
        let result = terminal::run_tui(snapshot, handle.clone(), receiver, ui_state).await;
        watcher.abort();
        let _ = handle.shutdown().await;
        result
    })
}
