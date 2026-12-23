#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! `bmodal`'s command line: dispatch and scriptable output. Results go to
//! stdout, everything else to stderr.

mod args;
mod commands;
mod output;

use std::process::ExitCode;

use anyhow::Context as _;
use bmodal_app::{App, Overrides};
use bmodal_client::Client;
use bmodal_client::format::local_offset;
use bmodal_config::{LoadOptions, Profile};
use clap::Parser as _;

use args::{Cli, Command};

/// Parse the command line and run it.
pub fn run() -> ExitCode {
    let cli = Cli::parse();
    // Before any thread exists; see `local_offset`.
    let offset = local_offset();
    let result = tokio::runtime::Runtime::new()
        .context("cannot start the async runtime")
        .and_then(|runtime| {
            let result = runtime.block_on(dispatch(cli, offset));
            // Do not wait for requests nobody wants any more.
            runtime.shutdown_background();
            result
        });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        // `bmodal logs … | head` is not an error.
        Err(e) if output::is_broken_pipe(&e) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn dispatch(cli: Cli, offset: output::Offset) -> anyhow::Result<()> {
    let options = LoadOptions::standard(cli.config)?;
    if let Some(Command::Config { command }) = &cli.command {
        return commands::config(command, &options);
    }
    let loaded = bmodal_config::load_with(&options)?;
    for warning in &loaded.warnings {
        eprintln!("warning: {warning}");
    }
    let overrides = Overrides {
        profile: cli.profile,
        read_only: cli.read_only,
    };
    let config = loaded.config;

    // Most specific first; none means the workspace's default.
    let named = cli
        .env
        .or_else(|| std::env::var("MODAL_ENVIRONMENT").ok())
        .or_else(|| config.default_env.clone())
        .filter(|name| !name.is_empty());
    let mut target = overrides.target(&config, named.as_deref());
    let profile = Profile::load(target.profile.as_deref())?;
    if let (None, Some(environment)) = (&target.name, &profile.environment) {
        target = overrides.target(&config, Some(environment));
    }
    let client = Client::new(&profile)?;
    let Some(command) = cli.command else {
        let state = bmodal_config::state_path().filter(|_| config.ui.remember_layout);
        let app = App::new(client, config, target, offset)?
            .reloading(options, overrides)
            .remembering(state);
        let result = bmodal_app::run(app).await;
        bmodal_app::shutdown().await;
        return Ok(result?);
    };
    let context = commands::Context {
        client,
        profile,
        target,
        json: cli.json,
        offset,
    };
    context.run(command).await
}
