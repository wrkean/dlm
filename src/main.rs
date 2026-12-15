use clap::{CommandFactory, Parser};

use dlm::cli::{self, Cli, Command};
use dlm::config::{Config, RuntimePaths};
use dlm::daemon;
use dlm::ipc::{self, Request, Response};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let config = Config::load(cli.config.as_deref())?;
    let paths = RuntimePaths::from_env();

    match cli.command {
        None => {
            if std::io::stdout().is_terminal() {
                daemon::ensure_running(&paths, cli.config.as_deref()).await?;
                dlm::tui::run(paths, config).await?;
            } else {
                Cli::command().print_help()?;
                println!();
            }
        }
        Some(Command::Move(args)) => {
            daemon::ensure_running(&paths, cli.config.as_deref()).await?;
            match ipc::call(
                &paths.socket,
                &Request::Move {
                    id: args.id,
                    direction: args.direction,
                },
            )
            .await?
            {
                Response::Ok => println!("moved #{}", args.id),
                Response::Error { message } => anyhow::bail!(message),
                other => anyhow::bail!("unexpected response: {other:?}"),
            }
        }
        Some(Command::Remove(args)) => {
            daemon::ensure_running(&paths, cli.config.as_deref()).await?;
            match ipc::call(
                &paths.socket,
                &Request::Remove {
                    id: args.id,
                    delete_files: args.delete_files,
                },
            )
            .await?
            {
                Response::Ok => println!("removed #{}", args.id),
                Response::Error { message } => anyhow::bail!(message),
                other => anyhow::bail!("unexpected response: {other:?}"),
            }
        }
        Some(Command::Daemon) => daemon::run(config, paths).await?,
        Some(Command::Add(args)) => {
            // "-" streams straight to stdout: no queue, no daemon.
            if args.output.as_deref() == Some(Path::new("-")) {
                if args.on_complete.is_some() {
                    anyhow::bail!("--on-complete cannot be used when streaming to stdout");
                }
                if args.source.starts_with("magnet:") || args.source.ends_with(".torrent") {
                    anyhow::bail!("streaming to stdout supports HTTP(S) downloads only");
                }
                let client = reqwest::Client::new();
                let mut stdout = tokio::io::stdout();
                dlm::core::http::stream(&client, &args.source, &mut stdout).await?;
                return Ok(());
            }

            // An explicit output file sets the destination directory and name.
            let (dir, name) = match args.output {
                Some(path) => {
                    let name = path
                        .file_name()
                        .ok_or_else(|| {
                            anyhow::anyhow!("--output needs a file name: {}", path.display())
                        })?
                        .to_string_lossy()
                        .into_owned();
                    let parent = path
                        .parent()
                        .filter(|parent| !parent.as_os_str().is_empty());
                    (
                        Some(parent.map_or_else(|| PathBuf::from("."), Path::to_path_buf)),
                        Some(name),
                    )
                }
                None => (args.dir, args.name),
            };

            daemon::ensure_running(&paths, cli.config.as_deref()).await?;
            let response = ipc::call(
                &paths.socket,
                &Request::Add {
                    source: args.source,
                    dir,
                    name,
                    hook: args
                        .on_complete
                        .map(|path| path.to_string_lossy().into_owned()),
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
        Some(Command::Pause(args)) => {
            daemon::ensure_running(&paths, cli.config.as_deref()).await?;
            let target = args.target;
            match ipc::call(&paths.socket, &Request::Pause { id: target.id() }).await? {
                Response::Ok => match target {
                    cli::Target::All => println!("paused all"),
                    cli::Target::Id(id) => println!("paused #{id}"),
                },
                Response::Error { message } => anyhow::bail!(message),
                other => anyhow::bail!("unexpected response: {other:?}"),
            }
        }
        Some(Command::Resume(args)) => {
            daemon::ensure_running(&paths, cli.config.as_deref()).await?;
            let target = args.target;
            match ipc::call(&paths.socket, &Request::Resume { id: target.id() }).await? {
                Response::Ok => match target {
                    cli::Target::All => println!("resumed all"),
                    cli::Target::Id(id) => println!("resumed #{id}"),
                },
                Response::Error { message } => anyhow::bail!(message),
                other => anyhow::bail!("unexpected response: {other:?}"),
            }
        }
    }

    Ok(())
}
