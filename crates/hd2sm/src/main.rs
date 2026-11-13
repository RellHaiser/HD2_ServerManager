//! `hd2sm`: runs the manager and its maintenance commands (`docs/02-plan.md` §14).

#![forbid(unsafe_code)]

mod api;
mod app;
mod backups;
mod base_commands;
mod cli;
mod commands;
mod config;
mod daemon;
mod doctor;
mod import;
mod instance_commands;
mod mod_commands;
mod run;
mod setup;
mod stop;
#[cfg(test)]
mod tests;
mod user_commands;

use clap::Parser;

fn main() -> anyhow::Result<()> {
    let cli = cli::Cli::parse();
    if let Some(error) = cli::planned(&cli.command) {
        return Err(error);
    }
    let settings = config::Settings::load(&cli.config)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(commands::dispatch(settings, cli.command))
}
