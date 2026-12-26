use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, bail};
use clap::{Parser, Subcommand};
use tokio::net::TcpListener;
use tracing::{error, info};

use foehn::api::{self, AppState};
use foehn::config::Config;
use foehn::device::{Device, Port};
use foehn::frame;
use foehn::registers::Model;
use foehn::store::Store;
use foehn::{device, mqtt};

/// Bridge between Stiebel Eltron LWZ / Tecalor THZ heat pumps and REST, MQTT and Home Assistant.
#[derive(Parser)]
#[command(version, about)]
struct Cli {
    /// Configuration file.
    #[arg(short, long, global = true, default_value = "/etc/foehn/config.toml")]
    config: PathBuf,
    /// More log output (-v debug, -vv every telegram).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    verbose: u8,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run the daemon (default).
    Run,
    /// List the registers of the configured firmware.
    List,
    /// Read one register and print it.
    Get { register: String },
    /// Write one register.
    Set { register: String, value: String },
    /// Read a raw register address (hex, for example FB or 0A0112).
    Raw { address: String },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let default_level = match cli.verbose {
        0 => "info",
        1 => "foehn=debug,info",
        _ => "foehn=trace,info",
    };
    let filter = std::env::var("FOEHN_LOG").unwrap_or_else(|_| default_level.to_string());
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(filter))
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
        .init();

    if let Err(e) = run(cli).await {
        error!("{e:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let config = Config::load(&cli.config)?;
    let model = Arc::new(Model::new(config.device.firmware));

    match cli.command.unwrap_or(Command::Run) {
        Command::Run => daemon(config, model).await,
        Command::List => {
            println!(
                "{:<34} {:<8} {:<11} {:<3} {:<16} unit",
                "register", "address", "category", "rw", "range"
            );
            for r in model.registers.values() {
                let range = match (&r.min, &r.max) {
                    (Some(min), Some(max)) => format!("{min} .. {max}"),
                    _ => String::new(),
                };
                println!(
                    "{:<34} {:<8} {:<11} {:<3} {:<16} {}",
                    r.name,
                    frame::hex(&r.cmd),
                    format!("{:?}", r.category).to_lowercase(),
                    if r.writable { "rw" } else { "r" },
                    range,
                    r.unit.as_deref().unwrap_or(""),
                );
            }
            Ok(())
        }
        Command::Get { register } => {
            let reg = known(&model, &register)?;
            let mut port = Port::open(&config.device, &model).await?;
            let readings = port.read(&model, reg).await?;
            println!("{}", serde_json::to_string_pretty(&readings)?);
            Ok(())
        }
        Command::Set { register, value } => {
            if config.device.read_only {
                bail!(
                    "writing is disabled, set device.read_only = false in {}",
                    cli.config.display()
                );
            }
            let mut port = Port::open(&config.device, &model).await?;
            for name in device::cascade(&model, &register) {
                let readings = port.write(&model, known(&model, &name)?, &value).await?;
                println!("{}", serde_json::to_string_pretty(&readings)?);
            }
            Ok(())
        }
        Command::Raw { address } => {
            let cmd = frame::parse_hex(&address).context("address must be hex, for example FB")?;
            let mut port = Port::open(&config.device, &model).await?;
            println!("{}", frame::hex(&port.read_raw(&cmd).await?));
            Ok(())
        }
    }
}

fn known<'a>(model: &'a Model, name: &str) -> anyhow::Result<&'a foehn::registers::Register> {
    model.register(name).with_context(|| {
        format!(
            "unknown register '{name}' for firmware {}, see `foehn list`",
            model.firmware
        )
    })
}

async fn daemon(config: Config, model: Arc<Model>) -> anyhow::Result<()> {
    info!(
        version = env!("CARGO_PKG_VERSION"),
        firmware = %model.firmware,
        registers = model.registers.len(),
        read_only = config.device.read_only,
        "starting foehn"
    );
    let store = Arc::new(Store::new());
    let (device, handle) = Device::new(
        config.device.clone(),
        config.poll.clone(),
        model.clone(),
        store.clone(),
    );
    tokio::spawn(device.run());

    if config.mqtt.enabled {
        tokio::spawn(mqtt::run(
            config.mqtt.clone(),
            config.device.read_only,
            model.clone(),
            store.clone(),
            handle.clone(),
        ));
    }

    if config.api.enabled {
        let listener = TcpListener::bind(config.api.listen)
            .await
            .with_context(|| format!("cannot listen on {}", config.api.listen))?;
        info!("REST API on http://{}", config.api.listen);
        let app = api::router(AppState {
            device: handle.clone(),
            store,
            model,
            token: config.api.token.clone(),
            read_only: config.device.read_only,
        });
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                error!("REST API stopped: {e}");
            }
        });
    }

    shutdown_signal().await;
    info!("shutting down");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = tokio::signal::ctrl_c();
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = ctrl_c => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    let _ = ctrl_c.await;
}
