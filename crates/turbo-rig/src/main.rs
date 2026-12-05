use clap::Parser;
use turbo_rig::cli::Cli;

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    if cli.check_config {
        let result = turbo_rig_core::config::ConfigPaths::discover(
            cli.project.as_deref(),
            cli.config_dir.as_deref(),
        )
        .and_then(|paths| {
            let env = turbo_rig_core::config::EnvOverrides::from_process()?;
            turbo_rig_core::config::ConfigLoader::load(&paths, &env, &Default::default())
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
    std::process::ExitCode::SUCCESS
}
