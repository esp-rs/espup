use clap::{ArgMatches, CommandFactory, FromArgMatches, Parser, parser::ValueSource};
use espup::{
    cli::{CompletionsOpts, InstallOpts, UninstallOpts},
    logging::{initialize_logger, initialize_logger_ignoring_env},
    toolchain::{
        InstallMode,
        gcc::uninstall_gcc_toolchains,
        install as toolchain_install,
        llvm::Llvm,
        remove_dir,
        rust::{XtensaRust, get_toolchain_path},
    },
    update::check_for_update,
};
use log::{info, warn};
use miette::Result;
use std::{env, io::stdout};

#[derive(Parser)]
#[command(about, version)]
struct Cli {
    #[command(subcommand)]
    subcommand: SubCommand,
}

#[derive(Parser)]
pub enum SubCommand {
    /// Generate completions for the given shell.
    Completions(CompletionsOpts),
    /// Installs Espressif Rust ecosystem.
    // We use a Box here to make clippy happy (see https://rust-lang.github.io/rust-clippy/master/index.html#large_enum_variant)
    Install(Box<InstallOpts>),
    /// Uninstalls Espressif Rust ecosystem.
    Uninstall(UninstallOpts),
    /// Updates Xtensa Rust toolchain.
    Update(Box<InstallOpts>),
}

/// Updates Xtensa Rust toolchain.
async fn completions(args: CompletionsOpts) -> Result<()> {
    info!("Generating completions for {} shell", args.shell);

    args.shell
        .generate(&mut Cli::command(), "espup", &mut stdout());

    info!("Completions successfully generated!");

    Ok(())
}

/// Installs or updates the Rust for ESP chips environment
async fn install(args: InstallOpts, install_mode: InstallMode) -> Result<()> {
    check_for_update(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));

    toolchain_install(args, install_mode).await?;
    Ok(())
}

/// Uninstalls the Rust for ESP chips environment
async fn uninstall(args: UninstallOpts) -> Result<()> {
    let toolchain_dir = get_toolchain_path(&args.name)?;
    check_for_update(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));

    info!("Uninstalling the Espressif Rust ecosystem");

    if toolchain_dir.exists() {
        Llvm::uninstall(&toolchain_dir).await?;

        uninstall_gcc_toolchains(&toolchain_dir, args.crosstool_toolchain_version).await?;

        XtensaRust::uninstall(&toolchain_dir).await?;

        remove_dir(&toolchain_dir).await?;

        info!("Uninstallation successfully completed!");
    } else {
        warn!(
            "Toolchain '{}' was not found in '{}', nothing was uninstalled",
            args.name,
            toolchain_dir.display()
        );
    }

    Ok(())
}

/// Initializes the logger, an explicit `--log-level` takes precedence over `RUST_LOG`
fn initialize_subcommand_logger(matches: &ArgMatches) {
    if let Some((_, args)) = matches.subcommand()
        && let Some(log_level) = args.get_one::<String>("log_level")
    {
        if args.value_source("log_level") == Some(ValueSource::CommandLine) {
            initialize_logger_ignoring_env(log_level);
        } else {
            initialize_logger(log_level);
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let matches = Cli::command().get_matches();
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|err| err.exit());
    initialize_subcommand_logger(&matches);

    match cli.subcommand {
        SubCommand::Completions(args) => completions(args).await,
        SubCommand::Install(args) => install(*args, InstallMode::Install).await,
        SubCommand::Update(args) => install(*args, InstallMode::Update).await,
        SubCommand::Uninstall(args) => uninstall(args).await,
    }
}
