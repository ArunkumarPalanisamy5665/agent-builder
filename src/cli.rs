use clap::{Parser, Subcommand};
use std::path::PathBuf;

use crate::security::AgentMode;

#[derive(Parser)]
#[command(
    name = "master-agent",
    version,
    about = "Fast Rust CLI coding agent with strict free-tier routing, streaming chat, Plan/Ask/Auto modes, and snapshots"
)]
pub struct Cli {
    /// Target project root directory
    #[arg(long, global = true, default_value = ".")]
    pub root: PathBuf,

    /// Optional custom path to providers.json
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Interactive streaming CLI chat
    Chat {
        #[arg(long, value_enum, default_value_t = AgentMode::Ask)]
        mode: AgentMode,
        #[arg(long, default_value = "CODE")]
        category: String,
        #[arg(long)]
        model: Option<String>,
    },
    /// Run a single prompt end to end and exit
    Run {
        prompt: String,
        #[arg(long, value_enum, default_value_t = AgentMode::Ask)]
        mode: AgentMode,
        #[arg(long, default_value = "CODE")]
        category: String,
        #[arg(long)]
        model: Option<String>,
    },
    /// Manage API keys securely (macOS Keychain primary, 0600 .env fallback)
    Auth {
        #[command(subcommand)]
        action: AuthCommands,
    },
    /// Discover & inspect strictly verified free-tier models
    Models {
        #[arg(long)]
        refresh: bool,
    },
    /// List pre-edit snapshots
    Snapshots,
    /// Rollback a file to a previous snapshot (latest if omitted)
    Rollback {
        id: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum AuthCommands {
    /// Save an API key for a provider (openrouter, google, groq, nvidia)
    Set {
        provider: String,
        #[arg(long)]
        key: Option<String>,
    },
    /// Show configured status of providers
    Status,
    /// Remove a saved API key
    Delete { provider: String },
}
