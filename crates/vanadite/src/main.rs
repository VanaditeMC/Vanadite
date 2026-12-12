//! `vanadite` executable.

use std::io::BufRead;
use std::path::PathBuf;
use std::process::ExitCode;

use tracing_subscriber::EnvFilter;
use vanadite_server::config::Config;

const USAGE: &str = "Usage: vanadite [--config <file>] [--dir <directory>] [--port <port>]

Options:
  --config <file>     configuration file (default: vanadite.toml in the server directory)
  --dir <directory>   server directory holding the world, icon and crash reports (default: .)
  --port <port>       listen on this port instead of the one in the configuration
  --version           print the version and exit
  --help              print this help

Log verbosity can be changed with the RUST_LOG environment variable, e.g. RUST_LOG=debug.";

struct Args {
    config: Option<PathBuf>,
    dir: PathBuf,
    port: Option<u16>,
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut args = Args {
        config: None,
        dir: PathBuf::from("."),
        port: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--config" => args.config = Some(it.next().ok_or("--config needs a file")?.into()),
            "--dir" => args.dir = it.next().ok_or("--dir needs a directory")?.into(),
            "--port" => {
                let value = it.next().ok_or("--port needs a port number")?;
                match value.parse::<u16>() {
                    Ok(port) if port > 0 => args.port = Some(port),
                    _ => return Err(format!("invalid port {value}")),
                }
            }
            "--version" | "-V" => {
                println!(
                    "Vanadite {} for Minecraft {} (protocol {})",
                    env!("CARGO_PKG_VERSION"),
                    vanadite_server_data_version().0,
                    vanadite_server_data_version().1
                );
                return Ok(None);
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(None);
            }
            other => return Err(format!("unknown argument {other}\n\n{USAGE}")),
        }
    }
    Ok(Some(args))
}

fn vanadite_server_data_version() -> (&'static str, i32) {
    vanadite_server::version()
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(a)) => a,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_target(false)
        .init();
    vanadite_server::crash::install(args.dir.join("crash-reports"));

    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> anyhow::Result<()> {
    std::fs::create_dir_all(&args.dir)?;
    let config_path = args
        .config
        .unwrap_or_else(|| args.dir.join("vanadite.toml"));
    let (mut config, created) = Config::load_or_create(&config_path)?;
    if let Some(port) = args.port {
        config.server.bind.set_port(port);
    }
    if created {
        tracing::info!("Created default configuration at {}", config_path.display());
    }
    let server = vanadite_server::start(config, &args.dir)?;

    // Console: every line on standard input is a command.
    let commands = server.commands();
    std::thread::Builder::new()
        .name("vanadite-console".into())
        .spawn(move || {
            for line in std::io::stdin().lock().lines() {
                match line {
                    Ok(line) => {
                        if !commands.send(line) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        })?;

    // Ctrl+C / SIGTERM stop the server cleanly.
    let commands = server.commands();
    if let Some(rt) = server.runtime() {
        rt.spawn(async move {
            wait_for_signal().await;
            tracing::info!("Received stop signal");
            commands.send("stop");
        });
    }
    tracing::info!("Type \"help\" for a list of console commands");
    server.wait()
}

#[cfg(unix)]
async fn wait_for_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut term) => {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        }
        Err(_) => {
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

#[cfg(not(unix))]
async fn wait_for_signal() {
    let _ = tokio::signal::ctrl_c().await;
}
