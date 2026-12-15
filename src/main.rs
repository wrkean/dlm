use clap::{CommandFactory, Parser};

use dlm::cli::{self, Cli, Command};
use dlm::config::{Config, RuntimePaths};
use dlm::daemon;
use dlm::ipc::{self, Request, Response};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let config = Config::load(cli.config.as_deref())?;
    let paths = RuntimePaths::from_env();

    match cli.command {
        None => {
            Cli::command().print_help()?;
            println!();
        }
        Some(Command::Daemon) => daemon::run(config, paths).await?,
        Some(Command::Add(args)) => {
            daemon::ensure_running(&paths, cli.config.as_deref()).await?;
            let response = ipc::call(
                &paths.socket,
                &Request::Add {
                    source: args.source,
                    dir: args.dir,
                    name: args.name,
                },
            )
            .await?;
            match response {
                Response::Added { download } => {
                    println!("Added #{}: {}", download.id, download.name);
                }
                Response::Error { message } => anyhow::bail!(message),
                other => anyhow::bail!("unexpected response: {other:?}"),
            }
        }
        Some(Command::List(args)) => {
            daemon::ensure_running(&paths, cli.config.as_deref()).await?;
            match ipc::call(&paths.socket, &Request::List).await? {
                Response::List { downloads } if args.json => {
                    println!("{}", serde_json::to_string_pretty(&downloads)?);
                }
                Response::List { downloads } => print!("{}", cli::render_list(&downloads)),
                Response::Error { message } => anyhow::bail!(message),
                other => anyhow::bail!("unexpected response: {other:?}"),
            }
        }
        Some(Command::Status(args)) => {
            daemon::ensure_running(&paths, cli.config.as_deref()).await?;
            match ipc::call(&paths.socket, &Request::Status).await? {
                Response::Status { status } if args.json => {
                    println!("{}", serde_json::to_string_pretty(&status)?);
                }
                Response::Status { status } => print!("{}", cli::render_status(&status)),
                Response::Error { message } => anyhow::bail!(message),
                other => anyhow::bail!("unexpected response: {other:?}"),
            }
        }
    }

    Ok(())
}
