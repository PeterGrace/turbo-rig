use clap::Parser;
use turbo_rig::cli::Cli;

fn main() -> std::process::ExitCode {
    let cli = Cli::parse();
    if cli.check_config {
        eprintln!("configuration checking is not implemented yet");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}
