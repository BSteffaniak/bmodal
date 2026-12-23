//! What each command does.

use std::io::{IsTerminal as _, Write as _};
use std::time::SystemTime;

use anyhow::{Context as _, bail};
use bmodal_client::format::{Offset, ago, datetime, log_time, now, parse_span, parse_when};
use bmodal_client::logs::{LogLine, LogScope};
use bmodal_client::models::{Failure, FunctionStats};
use bmodal_client::{Client, MAX_LOG_WINDOW, MAX_STATS_WINDOW, Window, sort_worst_first};
use bmodal_config::{LoadOptions, Profile, Target};
use futures_util::StreamExt as _;
use serde::Serialize;

use crate::args::{Command, ConfigCommand, LogArgs};
use crate::output;

/// What every command needs.
pub struct Context {
    pub client: Client,
    pub profile: Profile,
    pub target: Target,
    pub json: bool,
    pub offset: Offset,
}

/// `bmodal config`. Works without credentials.
pub fn config(command: &ConfigCommand, options: &LoadOptions) -> anyhow::Result<()> {
    match command {
        ConfigCommand::Path => {
            for path in [&options.user, &options.fragments].into_iter().flatten() {
                output::line(&path.display().to_string())?;
            }
            Ok(())
        }
        ConfigCommand::Init => {
            let (path, created) = bmodal_config::init()?;
            let what = if created { "wrote" } else { "already there:" };
            eprintln!("{what} {}", path.display());
            Ok(())
        }
        ConfigCommand::Show => {
            let loaded = bmodal_config::load_with(options)?;
            for warning in &loaded.warnings {
                eprintln!("warning: {warning}");
            }
            for source in &loaded.sources {
                eprintln!("# from {}", source.display());
            }
            output::json(&loaded.config)
        }
        ConfigCommand::Keys => {
            let loaded = bmodal_config::load_with(options)?;
            let keymap = bmodal_app::Keymap::new(&loaded.config.keys)?;
            let rows: Vec<Vec<String>> = keymap
                .list()
                .into_iter()
                .map(|(action, keys)| {
                    vec![
                        action.scope().name().to_owned(),
                        action.name().to_owned(),
                        keys,
                        action.help().to_owned(),
                    ]
                })
                .collect();
            output::table(&["SCOPE", "ACTION", "KEYS", "WHAT IT DOES"], &rows)
        }
    }
}

impl Context {
    pub async fn run(self, command: Command) -> anyhow::Result<()> {
        match command {
            Command::Doctor => self.doctor().await,
            Command::Envs => self.envs().await,
            Command::Apps => self.apps().await,
            Command::App { app, since } => self.app(&app, &since).await,
            Command::Containers { app } => self.containers(app.as_deref()).await,
            Command::Failures {
                app: None, since, ..
            } => self.failing_functions(&since).await,
            Command::Failures {
                app: Some(app),
                function,
                since,
                limit,
                traceback,
            } => {
                self.failed_calls(&app, function.as_deref(), &since, limit, traceback)
                    .await
            }
            Command::Logs(args) => self.logs(args).await,
            Command::Stop { app, yes } => {
                let environment = self.environment().await?;
                let id = self.client.app_id(&app, &environment).await?;
                self.confirm(&format!("Stop app {app} ({id}) for good"), yes)
                    .await?;
                self.client.stop_app(&id).await?;
                eprintln!("stopped {app}");
                Ok(())
            }
            Command::StopContainer { container, yes } => {
                self.confirm(&format!("Stop container {container}"), yes)
                    .await?;
                self.client.stop_container(&container).await?;
                eprintln!("stopped {container}");
                Ok(())
            }
            Command::Rollback { app, version, yes } => {
                let environment = self.environment().await?;
                let id = self.client.app_id(&app, &environment).await?;
                self.confirm(&format!("Roll back {app} ({id}) to v{version}"), yes)
                    .await?;
                self.client.roll_back(&id, version).await?;
                eprintln!("rolled {app} back to v{version}");
                Ok(())
            }
            Command::Config { .. } => bail!("handled before connecting"),
        }
    }

    /// The Modal environment, asking for the workspace's default if none is
    /// named.
    async fn environment(&self) -> anyhow::Result<String> {
        if let Some(name) = &self.target.environment {
            return Ok(name.clone());
        }
        let all = self.client.environments().await?;
        Ok(all
            .into_iter()
            .next()
            .context("the workspace has no environments")?
            .name)
    }

    /// Refuse, or ask, before a write.
    async fn confirm(&self, what: &str, yes: bool) -> anyhow::Result<()> {
        if self.target.read_only {
            bail!("read-only: not doing this: {what}");
        }
        if yes {
            return Ok(());
        }
        if !std::io::stdin().is_terminal() {
            bail!("{what}? Pass --yes to confirm");
        }
        let environment = self.environment().await?;
        let environments = self.client.environments().await?;
        let is_default = environments
            .iter()
            .any(|e| e.default && e.name == environment);
        let expected = if self.target.needs_typed_name(is_default) {
            let name = self.target.name.as_ref().unwrap_or(&environment);
            eprint!("{what}? Type {name} to confirm: ");
            name.as_str()
        } else {
            eprint!("{what} in {environment}? [y/N] ");
            "y"
        };
        std::io::stderr().flush()?;
        let mut answer = String::new();
        std::io::stdin().read_line(&mut answer)?;
        if answer.trim() != expected {
            bail!("canceled");
        }
        Ok(())
    }

    async fn doctor(&self) -> anyhow::Result<()> {
        output::line(&format!("profile      {}", self.profile.name))?;
        output::line(&format!("server       {}", self.profile.server_url))?;
        let workspace = self.client.workspace().await?;
        output::line(&format!("workspace    {workspace}"))?;
        let environment = self.environment().await?;
        let known = self.client.environments().await?;
        if !known.iter().any(|e| e.name == environment) {
            let names: Vec<_> = known.into_iter().map(|e| e.name).collect();
            bail!(
                "no environment {environment:?} (there are: {})",
                names.join(", ")
            );
        }
        let apps = self.client.apps(&environment).await?;
        output::line(&format!("environment  {environment} ({} apps)", apps.len()))?;
        output::line("ok")
    }

    async fn envs(&self) -> anyhow::Result<()> {
        let envs = self.client.environments().await?;
        if self.json {
            return output::json(&envs);
        }
        for env in envs {
            let mark = if env.default { "  (default)" } else { "" };
            output::line(&format!("{}{mark}", env.name))?;
        }
        Ok(())
    }

    async fn apps(&self) -> anyhow::Result<()> {
        let apps = self.client.apps(&self.environment().await?).await?;
        if self.json {
            return output::json(&apps);
        }
        let rows: Vec<_> = apps
            .into_iter()
            .map(|a| {
                vec![
                    a.id,
                    a.name,
                    a.state.label().to_owned(),
                    a.containers.to_string(),
                    datetime(a.created_at, self.offset),
                ]
            })
            .collect();
        output::table(&["ID", "NAME", "STATE", "CONTAINERS", "CREATED"], &rows)
    }

    async fn app(&self, app: &str, since: &str) -> anyhow::Result<()> {
        #[derive(Serialize)]
        struct Detail {
            app_id: String,
            functions: Vec<FunctionStats>,
            deployments: Vec<bmodal_client::models::Deployment>,
        }
        let window = stats_window(since)?;
        let app_id = self.client.app_id(app, &self.environment().await?).await?;
        let (functions, deployments) = tokio::try_join!(
            self.client.function_stats(&app_id, app, window),
            self.client.deployments(&app_id),
        )?;
        if self.json {
            return output::json(&Detail {
                app_id,
                functions,
                deployments,
            });
        }
        output::line(&format!("{app}  {app_id}\n"))?;
        stats_table(&functions, false)?;
        output::line("")?;
        let rows: Vec<_> = deployments
            .into_iter()
            .map(|d| {
                let mut commit = d.commit.unwrap_or_default();
                commit.truncate(10);
                if d.dirty {
                    commit.push('*');
                }
                let note = d
                    .rolled_back_to
                    .map_or_else(String::new, |v| format!("rollback to v{v}"));
                vec![
                    format!("v{}", d.version),
                    datetime(d.deployed_at, self.offset),
                    d.deployed_by,
                    commit,
                    note,
                ]
            })
            .collect();
        output::table(&["VERSION", "DEPLOYED", "BY", "COMMIT", ""], &rows)
    }

    async fn containers(&self, app: Option<&str>) -> anyhow::Result<()> {
        let environment = self.environment().await?;
        let app_id = match app {
            Some(app) => Some(self.client.app_id(app, &environment).await?),
            None => None,
        };
        let containers = self
            .client
            .containers(&environment, app_id.as_deref())
            .await?;
        if self.json {
            return output::json(&containers);
        }
        let now = now();
        let rows: Vec<_> = containers
            .into_iter()
            .map(|c| {
                let started = if c.started_at > 0.0 {
                    ago(c.started_at, now)
                } else {
                    "pending".to_owned()
                };
                vec![c.id, c.app, started]
            })
            .collect();
        output::table(&["ID", "APP", "STARTED"], &rows)
    }

    async fn failing_functions(&self, since: &str) -> anyhow::Result<()> {
        let window = stats_window(since)?;
        let apps = self.client.apps(&self.environment().await?).await?;
        let live = apps.iter().filter(|a| a.state.is_live()).count();
        let progress = std::io::stderr().is_terminal();
        let mut functions = Vec::new();
        let mut errors = Vec::new();
        let mut stats = std::pin::pin!(self.client.stats(&apps, window));
        let mut done = 0;
        while let Some(app) = stats.next().await {
            done += 1;
            if progress {
                eprint!("\rchecked {done} of {live} apps");
            }
            match app.functions {
                Ok(list) => functions.extend(list),
                Err(e) => errors.push(format!("{}: {e}", app.app)),
            }
        }
        if progress {
            eprint!("\r\u{1b}[K");
        }
        functions.retain(FunctionStats::has_failures);
        sort_worst_first(&mut functions);
        for error in &errors {
            eprintln!("warning: no stats for {error}");
        }
        if self.json {
            return output::json(&functions);
        }
        if functions.is_empty() {
            return output::line(&format!("nothing failed in the last {since}"));
        }
        stats_table(&functions, true)
    }

    async fn failed_calls(
        &self,
        app: &str,
        function: Option<&str>,
        since: &str,
        limit: usize,
        traceback: bool,
    ) -> anyhow::Result<()> {
        #[derive(Serialize)]
        struct Failing {
            #[serde(flatten)]
            stats: FunctionStats,
            truncated: bool,
            failures: Vec<Failure>,
        }
        let window = stats_window(since)?;
        let app_id = self.client.app_id(app, &self.environment().await?).await?;
        let mut functions = self.client.function_stats(&app_id, app, window).await?;
        if let Some(name) = function {
            functions.retain(|f| f.function == name || f.function_id == name);
            if functions.is_empty() {
                bail!("{app} has no function {name:?}");
            }
        }
        functions.retain(FunctionStats::has_failures);
        let mut out = Vec::new();
        for stats in functions {
            let report = if stats.failed > 0 {
                self.client
                    .failures(&app_id, &stats.function_id, window, limit)
                    .await?
            } else {
                bmodal_client::models::FailureReport::default()
            };
            if self.json {
                out.push(Failing {
                    stats,
                    truncated: report.truncated,
                    failures: report.failures,
                });
                continue;
            }
            output::line(&format!(
                "{}  {} of {} calls failed, {} container errors",
                stats.function, stats.failed, stats.calls, stats.container_errors
            ))?;
            for failure in &report.failures {
                self.print_failure(failure, traceback)?;
            }
            if stats.failed > 0 && report.failures.is_empty() {
                output::line("  no traceback in its logs (killed, or timed out)")?;
            }
            output::line("")?;
        }
        if self.json {
            return output::json(&out);
        }
        Ok(())
    }

    fn print_failure(&self, failure: &Failure, traceback: bool) -> anyhow::Result<()> {
        let call = &failure.call;
        output::line(&format!(
            "  {}  {}  {}",
            datetime(call.finished_at, self.offset),
            call.id,
            call.outcome.label()
        ))?;
        if traceback {
            for line in &failure.traceback {
                output::line(&format!("    {line}"))?;
            }
            return Ok(());
        }
        output::line(&format!("    {}", failure.error))
    }

    async fn logs(&self, args: LogArgs) -> anyhow::Result<()> {
        let when = |text: &Option<String>| -> anyhow::Result<Option<SystemTime>> {
            text.as_ref()
                .map(|text| {
                    parse_when(text, self.offset).with_context(|| {
                        format!("cannot read time {text:?} (try 2h, 7d or 2026-01-31T14:05)")
                    })
                })
                .transpose()
        };
        let (since, until) = (when(&args.since)?, when(&args.until)?);
        let environment = self.environment().await?;
        let scope = LogScope {
            source: args.source.map(Into::into),
            search: args.search,
            ..self.client.resolve(&args.target, &environment).await?.scope
        };
        let lines = if since.is_none() && until.is_none() {
            self.client.tail(&scope, args.tail.unwrap_or(100)).await?
        } else {
            let until = until.unwrap_or_else(SystemTime::now);
            let earliest = until - MAX_LOG_WINDOW;
            let since = since.unwrap_or(earliest);
            if since < earliest {
                bail!("Modal returns at most 35 days of logs at a time");
            }
            let window = Window { since, until };
            self.client
                .logs(&scope, window, args.tail.unwrap_or(u32::MAX))
                .await?
        };
        if self.json && !args.follow {
            return output::json(&lines);
        }
        for line in &lines {
            self.print_log(line, args.timestamps)?;
        }
        if args.follow {
            let after = lines.last().map_or(0.0, |l| l.time);
            let mut stream = std::pin::pin!(self.client.follow(scope, after));
            while let Some(line) = stream.next().await {
                self.print_log(&line?, args.timestamps)?;
            }
        }
        Ok(())
    }

    fn print_log(&self, line: &LogLine, timestamps: bool) -> anyhow::Result<()> {
        if self.json {
            // One object per line while following.
            return output::line(&serde_json::to_string(line)?);
        }
        if timestamps {
            let time = log_time(line.time, self.offset);
            return output::line(&format!("{time} {} {}", line.container_id, line.text));
        }
        output::line(&line.text)
    }
}

fn stats_window(since: &str) -> anyhow::Result<Window> {
    let span = parse_span(since)
        .with_context(|| format!("cannot read --since {since:?} (try 24h or 7d)"))?;
    if span > MAX_STATS_WINDOW {
        bail!("Modal keeps at most 7 days of stats");
    }
    Ok(Window::last(span))
}

fn stats_table(functions: &[FunctionStats], with_app: bool) -> anyhow::Result<()> {
    let mut headers = vec!["FUNCTION", "CALLS", "FAILED", "CONTAINERS", "ERRORS"];
    if with_app {
        headers.insert(0, "APP");
    }
    let rows: Vec<_> = functions
        .iter()
        .map(|f| {
            let mut row = vec![
                f.function.clone(),
                f.calls.to_string(),
                f.failed.to_string(),
                f.containers.to_string(),
                f.container_errors.to_string(),
            ];
            if with_app {
                row.insert(0, f.app.clone());
            }
            row
        })
        .collect();
    output::table(&headers, &rows)
}

#[cfg(test)]
mod tests {
    use bmodal_config::Credentials;

    use super::*;

    /// A context whose server is a closed local port: nothing it does can
    /// reach Modal.
    fn offline(read_only: bool) -> Context {
        let profile = Profile {
            name: "test".to_owned(),
            credentials: Credentials {
                token_id: "ak-test".to_owned(),
                token_secret: "as-test".to_owned(),
            },
            server_url: "http://127.0.0.1:1".to_owned(),
            environment: None,
        };
        Context {
            client: Client::new(&profile).unwrap(),
            profile,
            target: Target {
                read_only,
                ..Target::default()
            },
            json: false,
            offset: Offset::UTC,
        }
    }

    #[tokio::test]
    async fn read_only_refuses_writes_even_with_yes() {
        let error = offline(true).confirm("Stop it", true).await.unwrap_err();
        assert!(error.to_string().contains("read-only"), "{error}");
        assert!(offline(false).confirm("Stop it", true).await.is_ok());
    }

    #[test]
    fn windows_are_limited_to_what_modal_keeps() {
        assert!(stats_window("7d").is_ok());
        assert!(stats_window("8d").is_err());
        assert!(stats_window("soon").is_err());
    }
}
