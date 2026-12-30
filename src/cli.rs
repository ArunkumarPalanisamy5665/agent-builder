use clap::{Parser, Subcommand};
use std::path::PathBuf;

use crate::security::AgentMode;

#[derive(Parser)]
#[command(
    name = "master-agent",
    version,
    about = "Fast Rust CLI coding agent with strict free-tier routing, streaming chat, persistent symbol index, Plan/Ask/Auto modes, and snapshots"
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
        #[arg(long)]
        max_tokens: Option<usize>,
        #[arg(long)]
        compact_at: Option<usize>,
        #[arg(long)]
        max_steps: Option<usize>,
        /// Disable persistent symbol index and hide find_symbols tool (for benchmarking)
        #[arg(long)]
        no_index: bool,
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
        #[arg(long)]
        max_tokens: Option<usize>,
        #[arg(long)]
        compact_at: Option<usize>,
        #[arg(long)]
        max_steps: Option<usize>,
        /// Disable persistent symbol index and hide find_symbols tool (for benchmarking)
        #[arg(long)]
        no_index: bool,
    },
    /// Start the localhost-only v1 web dashboard (127.0.0.1, auth token, Host/Origin checks)
    Serve {
        #[arg(long, default_value_t = 7878)]
        port: u16,
        /// Optional explicit auth token (random 64-hex token generated if omitted)
        #[arg(long)]
        token: Option<String>,
        /// Use built-in mock provider (0 API quota used)
        #[arg(long)]
        mock: bool,
        #[arg(long)]
        no_index: bool,
        /// Optional path to built dashboard/dist directory
        #[arg(long)]
        dashboard_dir: Option<PathBuf>,
    },
    /// Run MCP stdio server (user-only approvals; never accepts an `approved` argument)
    Mcp,
    /// Run local deterministic safety & index benchmark (writes .master-agent/benchmarks.json)
    Bench,
    /// Read-only Flutter device & analyzer helpers
    Device {
        #[command(subcommand)]
        action: DeviceCommands,
    },
    /// Build/sync the persistent tree-sitter + SQLite symbol index (Dart, Kotlin, Rust, TS, JS, Python)
    Index {
        /// Keep watching for file changes until Ctrl+C
        #[arg(long)]
        watch: bool,
    },
    /// Run a task via the master orchestrator (model-generated plan or --plan-file, asks before running)
    Orchestrate {
        /// Natural-language task for the model to split into a plan (shows plan & asks approval first)
        #[arg(long)]
        task: Option<String>,
        /// Optional path to an ExecutionPlan JSON file
        #[arg(long)]
        plan_file: Option<PathBuf>,
        /// Optional model override for planning
        #[arg(long)]
        model: Option<String>,
        /// Use deterministic mock planner (0 API quota)
        #[arg(long)]
        mock: bool,
        #[arg(long, value_enum, default_value_t = AgentMode::Ask)]
        mode: AgentMode,
        /// Max concurrent worktree sub-agents (default 1 for free-tier rate limits)
        #[arg(long, default_value_t = 1)]
        max_parallel: usize,
        /// Full test command run after each merge into integration branch
        #[arg(long)]
        test_cmd: Option<String>,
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
pub enum DeviceCommands {
    /// List connected Flutter devices
    List,
    /// Run `flutter analyze` inside project root
    Analyze,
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
