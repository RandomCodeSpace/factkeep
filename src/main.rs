mod api;
mod client;
mod import;
mod keys;
mod page;
mod redact;
mod server;
mod store;

use anyhow::Result;
use clap::{Parser, Subcommand};
use client::Client;
use std::{net::SocketAddr, path::PathBuf, time::Duration};

/// The release workflow gives the version. Other builds have the version 0.0.0.
pub const VERSION: &str = match option_env!("FACTKEEP_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// A shared memory for AI coding agents.
#[derive(Parser)]
#[command(version = VERSION)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the server
    Serve {
        /// The folder for the database and the keys
        #[arg(long)]
        data: PathBuf,
        #[arg(long, default_value = "127.0.0.1:8377")]
        listen: SocketAddr,
        /// Also show the memory as a read-only web page at this address. It has no login
        #[arg(long)]
        page: Option<SocketAddr>,
    },
    /// Manage access keys on the server
    Key {
        #[arg(long)]
        data: PathBuf,
        #[command(subcommand)]
        command: KeyCmd,
    },
    /// Write one complete backup file while the server runs
    Backup {
        #[arg(long)]
        data: PathBuf,
        /// The new file
        file: PathBuf,
    },
    /// Connect this machine: make a key and print its hash for the server
    Init {
        /// The address of the server
        url: String,
    },
    /// Show the state of the server and the use of the last 14 days
    Status,
    /// Offer the MCP tools on standard input and output
    Mcp,
    /// Read a Claude Code or Codex hook event and add facts to the context
    Hook,
    /// Send the text of old Claude Code and Codex sessions to the server
    Import(import::Options),
}

#[derive(Subcommand)]
enum KeyCmd {
    /// Permit a key by its hash
    Add {
        name: String,
        hash: String,
        /// Permit only this project
        #[arg(long)]
        project: Option<String>,
    },
    List,
    Revoke {
        name: String,
    },
}

fn main() -> Result<()> {
    match Cli::parse().command {
        Cmd::Serve { data, listen, page } => tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?
            .block_on(server::serve(&data, listen, page)),
        Cmd::Key { data, command } => {
            let keys = keys::Keys(data.join("keys"));
            match command {
                KeyCmd::Add { name, hash, project } => keys.add(&name, &hash, project.map(|p| p.to_lowercase())),
                KeyCmd::Revoke { name } => keys.revoke(&name),
                KeyCmd::List => {
                    for key in keys.list()? {
                        println!("{} {}", key.name, key.project.as_deref().unwrap_or("*"));
                    }
                    Ok(())
                }
            }
        }
        Cmd::Backup { data, file } => store::Store::backup(&data.join("factkeep.db"), &file),
        Cmd::Init { url } => {
            println!("{}", client::init(&url)?);
            Ok(())
        }
        Cmd::Status => {
            print!("{}", Client::new(Duration::from_secs(10))?.call("status", b"{}")?);
            Ok(())
        }
        Cmd::Mcp => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(server::stdio(Client::new(Duration::from_secs(10))?)),
        Cmd::Hook => {
            // The agent must continue without shared memory, so an error is only a message.
            if let Err(e) = client::hook() {
                eprintln!("factkeep: {e:#}");
            }
            Ok(())
        }
        Cmd::Import(options) => import::run(&options),
    }
}
