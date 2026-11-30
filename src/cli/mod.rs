mod demo;
mod media_check;

use anyhow::{Context as _, Result};
use clap::{Parser, Subcommand};
use feedr::{
    broker::{self, Client, Paths},
    mcp,
    model::*,
    ui,
};
use serde_json::{Value, json};
use std::{io::Read, path::PathBuf};

#[derive(Parser)]
#[command(version, about = "Your agents' resources, within reach.")]
struct Cli {
    #[arg(long, global = true, env = "FEEDR_DATA_DIR")]
    data_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Commands>,
}
#[derive(Subcommand)]
enum Commands {
    /// Connect agents and install publishing instructions across projects.
    AgentSetup {
        #[command(subcommand)]
        command: AgentSetupCommand,
    },
    #[command(hide = true)]
    AgentHook {
        #[arg(long, value_enum)]
        client: feedr::agent_setup::Agent,
        #[arg(long, value_parser = ["session-start", "stop"])]
        event: String,
    },
    /// Install a user-level feedr command and configure the shell's PATH.
    InstallCli {
        #[arg(long)]
        bin_dir: Option<PathBuf>,
        /// Leave shell profiles unchanged.
        #[arg(long)]
        no_modify_path: bool,
    },
    /// Configure opt-in mention discovery and feed completed hook text.
    Discovery {
        #[command(subcommand)]
        command: DiscoveryCommand,
    },
    /// Verify a PDF or video decoder without launching a desktop window.
    MediaCheck {
        resource: PathBuf,
    },
    /// Start the background service without opening a window.
    Start,
    /// Stop the local service after its current requests finish.
    Stop,
    /// Fetch the latest GitHub release and notes without opening a window.
    UpdateCheck,
    /// Show or change anonymous install counting and opt-in usage statistics.
    Telemetry {
        #[command(subcommand)]
        command: TelemetryCommand,
    },
    #[command(hide = true)]
    UpdateApply {
        #[arg(long)]
        plan: PathBuf,
    },
    #[command(hide = true)]
    UpdateVerify {
        #[arg(long)]
        archive: PathBuf,
    },
    /// Open the desktop feed (also the default command).
    Gui,
    /// Run the local background service in the foreground.
    Serve,
    /// Publish one or more file paths, directories or HTTP(S) URLs.
    Post {
        #[arg(long)]
        title: Option<String>,
        #[arg(long, default_value = "")]
        body: String,
        #[arg(value_name = "RESOURCE")]
        resources: Vec<String>,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        idempotency_key: Option<String>,
        #[arg(long,default_value="ready",value_parser=["creating","ready","failed"])]
        readiness: String,
        /// Read a PostInput object from a JSON file; '-' reads stdin.
        #[arg(long)]
        input: Option<String>,
    },
    /// Update a post using an UpdateInput JSON file ('-' for stdin).
    Update {
        #[arg(long)]
        input: String,
    },
    /// List cards as JSON.
    List {
        #[arg(long, default_value = "")]
        search: String,
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        archived: bool,
        #[arg(long)]
        pinned: bool,
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Show only currently available local resources and web links.
        #[arg(long)]
        available_only: bool,
    },
    Get {
        id: String,
    },
    /// List herdr sessions and their Feedr IDs as JSON.
    Sessions,
    /// Run an MCP server over stdio. Bind --session when launched globally.
    Mcp {
        #[arg(long)]
        session: Option<String>,
    },
    /// Print an MCP launch configuration using this executable.
    McpConfig {
        #[arg(long)]
        session: Option<String>,
    },
    /// Add a named/nonstandard local herdr socket to discovery.
    Connect {
        socket: PathBuf,
    },
    /// Check the local service and herdr connection status.
    Doctor,
    /// Create a labeled sample feed; optionally open it.
    Demo {
        #[arg(long)]
        no_launch: bool,
    },
}
#[derive(Subcommand)]
enum DiscoveryCommand {
    Status,
    Enable {
        #[arg(long)]
        session: Option<String>,
    },
    Disable,
    /// Replace discovery configuration with a JSON object ('-' reads stdin).
    Configure {
        #[arg(long)]
        input: String,
    },
    /// Extract mentions from completed assistant text or JSONL messages.
    Ingest {
        #[arg(long)]
        session: String,
        #[arg(long, default_value = "-")]
        input: String,
        #[arg(long, default_value = "hook")]
        source: String,
        #[arg(long, default_value="plain",value_parser=["plain","codex","claude","jsonl"])]
        format: String,
    },
    /// Watch a log bound to an explicit session; new content only by default.
    WatchLog {
        #[arg(long)]
        session: String,
        #[arg(long, default_value="jsonl",value_parser=["plain","codex","claude","jsonl"])]
        format: String,
        #[arg(long)]
        from_start: bool,
        path: PathBuf,
    },
    UnwatchLog {
        path: PathBuf,
    },
}
#[derive(Subcommand)]
enum TelemetryCommand {
    /// Print the recorded choice, install ID, pending events and an example event.
    Status,
    /// Share daily anonymous usage statistics from this data directory.
    Enable,
    /// Stop sharing, discard unsent statistics, and skip the install count if it has not been sent.
    Disable,
}
#[derive(Subcommand)]
enum AgentSetupCommand {
    Status {
        #[arg(long, value_enum)]
        client: feedr::agent_setup::Agent,
        #[arg(long)]
        config_dir: Option<PathBuf>,
    },
    Enable {
        #[arg(long, value_enum)]
        client: feedr::agent_setup::Agent,
        #[arg(long)]
        config_dir: Option<PathBuf>,
        #[arg(long)]
        no_reminders: bool,
    },
    Remove {
        #[arg(long, value_enum)]
        client: feedr::agent_setup::Agent,
        #[arg(long)]
        config_dir: Option<PathBuf>,
    },
    Test,
}
fn discovery_command(client: &Client, command: DiscoveryCommand) -> Result<()> {
    use feedr::discovery::{Config, Ingested, Input, LogSource};
    let mut config: Config = client.call("discovery.config", json!({}))?;
    match command {
        DiscoveryCommand::Status => return print(config),
        DiscoveryCommand::Enable { session } => {
            config.enabled = true;
            config.sessions = session.map(|id| vec![id]);
        }
        DiscoveryCommand::Disable => config.enabled = false,
        DiscoveryCommand::Configure { input } => config = read_json(&input)?,
        DiscoveryCommand::WatchLog {
            session,
            format,
            path,
            from_start,
        } => {
            let path = std::path::absolute(path)?.to_string_lossy().into_owned();
            config
                .logs
                .retain(|log| log.path != path || log.session_id != session);
            config.logs.push(LogSource {
                path,
                session_id: session,
                format,
                from_start,
            });
        }
        DiscoveryCommand::UnwatchLog { path } => {
            let path = std::path::absolute(path)?.to_string_lossy().into_owned();
            config.logs.retain(|log| log.path != path);
        }
        DiscoveryCommand::Ingest {
            session,
            input,
            source,
            format,
        } => {
            let mut text = String::new();
            if input == "-" {
                std::io::stdin()
                    .take(128 * 1024 + 1)
                    .read_to_string(&mut text)?;
            } else {
                std::fs::File::open(input)?
                    .take(128 * 1024 + 1)
                    .read_to_string(&mut text)?;
            }
            anyhow::ensure!(text.len() <= 128 * 1024, "Mention input exceeds 128 KiB");
            let messages = if format == "plain" {
                vec![text]
            } else {
                text.lines()
                    .flat_map(|line| feedr::discovery::log_messages(line, &format))
                    .collect()
            };
            let mut result = Ingested::default();
            for text in messages {
                let mut ingested: Ingested = client.call(
                    "discovery.ingest",
                    serde_json::to_value(Input {
                        session_id: session.clone(),
                        text,
                        source: source.clone(),
                    })?,
                )?;
                result.created.append(&mut ingested.created);
                result.matched.append(&mut ingested.matched);
            }
            return print(result);
        }
    }
    print(client.call::<Config>("discovery.configure", serde_json::to_value(config)?)?)
}
fn read_json<T: serde::de::DeserializeOwned>(file: &str) -> Result<T> {
    let mut text = String::new();
    if file == "-" {
        std::io::stdin().take(1_048_577).read_to_string(&mut text)?;
    } else {
        text = std::fs::read_to_string(file)?;
    }
    anyhow::ensure!(text.len() <= 1_048_576, "JSON input exceeds 1 MiB");
    Ok(serde_json::from_str(&text)?)
}
fn print(value: impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(&value)?);
    Ok(())
}
pub fn run() -> Result<()> {
    let Cli { data_dir, command } = Cli::parse();
    let paths = || Paths::new(data_dir.clone());
    let broker_client = || -> Result<Client> {
        let client = Client::new(paths()?);
        client.ensure_running()?;
        Ok(client)
    };
    match command.unwrap_or(Commands::Gui) {
        Commands::InstallCli {
            bin_dir,
            no_modify_path,
        } => print(feedr::cli_install::install(bin_dir, !no_modify_path)?),
        Commands::MediaCheck { resource } => media_check::run(&resource),
        Commands::UpdateApply { plan } => feedr::update::apply(&plan),
        Commands::UpdateVerify { archive } => {
            feedr::update::verify_package(&archive)?;
            print(json!({"verified":true}))
        }
        Commands::UpdateCheck => print(feedr::update::Github::new()?.latest()?),
        Commands::Telemetry { command } => telemetry_command(&paths()?, command),
        Commands::AgentHook { client, event } => agent_hook(&paths()?, client, &event),
        Commands::AgentSetup { command } => agent_setup_command(&paths()?, command),
        Commands::Serve => broker::serve(paths()?),
        Commands::McpConfig { session } => print(feedr::setup::mcp_config(
            &std::env::current_exe()?,
            &paths()?.root,
            session.as_deref(),
        )),
        Commands::Stop => print(Client::new(paths()?).call::<Value>("shutdown", json!({}))?),
        Commands::Discovery { command } => discovery_command(&broker_client()?, command),
        Commands::Start => print(broker_client()?.call::<Value>("ping", json!({}))?),
        Commands::Gui => ui::run(broker_client()?),
        Commands::Post {
            title,
            body,
            resources,
            session,
            idempotency_key,
            readiness,
            input,
        } => {
            let mut post = if let Some(file) = input {
                read_json::<PostInput>(&file)?
            } else {
                PostInput {
                    title: title.context("Supply --title or --input")?,
                    body,
                    resources: resources
                        .into_iter()
                        .map(|uri| ResourceInput { uri, kind: None })
                        .collect(),
                    context: None,
                    session_id: session,
                    idempotency_key,
                    readiness,
                }
            };
            if post.context.is_none() {
                post.context = Some(Context::from_env());
            }
            print(broker_client()?.post(post)?)
        }
        Commands::Update { input } => print(broker_client()?.update_post(read_json(&input)?)?),
        Commands::Get { id } => print(broker_client()?.get_post(id)?),
        Commands::List {
            search,
            session,
            archived,
            pinned,
            limit,
            available_only,
        } => print(broker_client()?.snapshot(&FeedQuery {
            search,
            session_id: session,
            archived,
            pinned_only: pinned,
            limit,
            available_only,
            ..Default::default()
        })?),
        Commands::Sessions => print(broker_client()?.sessions()?),
        Commands::Mcp { session } => tokio::runtime::Runtime::new()?.block_on(mcp::run(
            Client::new(paths()?),
            Context::from_env(),
            session,
        )),
        Commands::Connect { socket } => {
            let client = broker_client()?;
            broker::add_socket(&client.paths, &socket)?;
            println!("Watching {}", socket.display());
            Ok(())
        }
        Commands::Doctor => {
            let client = broker_client()?;
            let paths = &client.paths;
            let snapshot = client.snapshot(&FeedQuery {
                limit: 1,
                ..FeedQuery::default()
            })?;
            let broker = match client.call::<Value>("doctor", json!({})) {
                Ok(value) => value,
                Err(error) if error.to_string() == "Unknown method doctor" => {
                    client.call("ping", json!({}))?
                }
                Err(error) => return Err(error),
            };
            print(
                json!({"version":env!("CARGO_PKG_VERSION"),"data_dir":paths.root,"socket":paths.socket,"posts":snapshot.total,"sessions":snapshot.sessions.len(),"herdr":snapshot.connections,"broker":broker}),
            )
        }
        Commands::Demo { no_launch } => {
            let client = broker_client()?;
            demo::seed(&client)?;
            if no_launch { Ok(()) } else { ui::run(client) }
        }
    }
}

fn telemetry_command(paths: &Paths, command: TelemetryCommand) -> Result<()> {
    use feedr::telemetry;
    if !matches!(command, TelemetryCommand::Status) {
        anyhow::ensure!(
            telemetry::available(),
            "This build has no usage statistics endpoint and never sends any"
        );
        paths.prepare()?;
        telemetry::set_enabled(&paths.root, matches!(command, TelemetryCommand::Enable))?;
    }
    print(telemetry::status(&paths.root))
}

fn agent_hook(paths: &Paths, client: feedr::agent_setup::Agent, event: &str) -> Result<()> {
    let result = (|| -> Result<Value> {
        let mut text = String::new();
        std::io::stdin()
            .take(1024 * 1024 + 1)
            .read_to_string(&mut text)?;
        anyhow::ensure!(text.len() <= 1024 * 1024, "Hook input exceeds limit");
        feedr::agent_hook::handle(
            client,
            event,
            &paths.root,
            &serde_json::from_str::<Value>(&text)?,
        )
    })();
    print(result.unwrap_or_else(|_| json!({})))
}

fn agent_setup_command(paths: &Paths, command: AgentSetupCommand) -> Result<()> {
    use feedr::agent_setup::{self, Profile};
    let exe = std::env::current_exe()?.canonicalize()?;
    match command {
        AgentSetupCommand::Status { client, config_dir } => print(agent_setup::inspect(
            &Profile::locate(client, config_dir)?,
            &exe,
            &paths.root,
        )),
        AgentSetupCommand::Enable {
            client,
            config_dir,
            no_reminders,
        } => print(agent_setup::configure(
            &Profile::locate(client, config_dir)?,
            &exe,
            &paths.root,
            !no_reminders,
            true,
        )?),
        AgentSetupCommand::Remove { client, config_dir } => print(agent_setup::configure(
            &Profile::locate(client, config_dir)?,
            &exe,
            &paths.root,
            false,
            false,
        )?),
        AgentSetupCommand::Test => print(agent_setup::test_post(&paths.root)?),
    }
}
