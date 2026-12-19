//! `hd2sm`: runs the manager and its maintenance commands (`docs/02-plan.md` §14).

#![forbid(unsafe_code)]

mod api;
mod app;
mod autostart;
mod backups;
mod base_commands;
mod cli;
mod commands;
mod config;
mod daemon;
mod doctor;
mod host;
mod import;
mod instance_commands;
mod mod_commands;
mod run;
mod setup;
mod stop;
#[cfg(test)]
mod tests;
// Each system reads its own firewall (ufw on Linux, pf on FreeBSD); the parsing of all of them is tested
// everywhere.
#[allow(dead_code)]
mod unix_firewall;
mod unix_service;
#[cfg(unix)]
mod unix_setup;
mod user_commands;

use clap::Parser;

fn main() -> anyhow::Result<()> {
    let cli = cli::Cli::parse();
    // A file named on purpose and not there is a mistake (a service started with defaults, its data
    // folder somewhere new), not a request for the defaults.
    if let Some(config) = &cli.config
        && !config.exists()
    {
        anyhow::bail!(
            "there is no config file {}: copy hd2sm.example.toml there, or leave --config out to use \
             the defaults",
            config.display()
        );
    }
    let settings = config::Settings::load(&cli.config_file())?;
    #[cfg(unix)]
    unix_service::refuse_root(&settings, &cli.command)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(commands::dispatch(settings, cli.command))
}
