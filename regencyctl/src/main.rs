//! regencyctl: `init` sets a regency instance up (D15); every other
//! command is the remote CLI of an instance, a gRPC client of api with
//! kubectl-like contexts (D42), including the MCP server (D55).

mod config;
mod init;
mod permissions;
mod remote;

use clap::{CommandFactory, Parser, Subcommand};
use tracing::error;

#[derive(Parser)]
#[command(name = "regencyctl", version, about = "regency CLI")]
struct Args {
    /// Used by `init` and `rabbitmq-permissions` only (broker and database
    /// admin credentials).
    #[arg(short, long, global = true, default_value_t = regencylib::config::default_path("regencyctl"))]
    config: String,
    #[command(flatten)]
    globals: remote::Globals,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Create (idempotently) the RabbitMQ vhost, users, permissions and
    /// topology, and the CouchDB databases, users, settings and bootstrap admin.
    Init {
        #[arg(long)]
        skip_rabbitmq: bool,
        #[arg(long)]
        skip_couchdb: bool,
        /// Shared RabbitMQ (D40): its administrator created the vhost, the
        /// service users and their permissions (`rabbitmq-permissions`);
        /// only the topology is declared, with a user of that vhost.
        #[arg(long)]
        skip_rabbitmq_accounts: bool,
    },
    /// Print the `rabbitmqctl` commands giving each service account its
    /// permissions in the configured vhost, for a shared RabbitMQ (D40).
    RabbitmqPermissions,
    /// Shell completion script.
    Completion { shell: clap_complete::Shell },
    #[command(flatten)]
    Remote(Box<remote::commands::Remote>),
}

#[tokio::main]
async fn main() {
    let args = Args::parse();
    let command = match args.command {
        Commands::Remote(command) => {
            // `regencyctl … | head` ends quietly, like any Unix tool
            #[cfg(unix)]
            // SAFETY: restores the default disposition, before any output
            unsafe {
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            }
            let code = match remote::commands::run(*command, &args.globals).await {
                Ok(code) => code,
                Err(e) => {
                    let (code, message) = remote::outcome(&e);
                    eprintln!("regencyctl: {message}");
                    code
                }
            };
            std::process::exit(code);
        }
        Commands::Completion { shell } => {
            clap_complete::generate(
                shell,
                &mut Args::command(),
                "regencyctl",
                &mut std::io::stdout(),
            );
            return;
        }
        command => command,
    };
    let config: config::Config =
        match regencylib::config::load_own(&args.config, &config::TOP_LEVEL) {
            Ok(config) => config,
            Err(e) => {
                eprintln!("regencyctl: {e}");
                std::process::exit(2);
            }
        };
    regencylib::logging::init(&config.log, "regencyctl", env!("CARGO_PKG_VERSION"), "cli");
    regencylib::security::enforce_at_startup(&config.security, [init::check(&config)]);
    let result = match command {
        Commands::Init {
            skip_rabbitmq,
            skip_couchdb,
            skip_rabbitmq_accounts,
        } => {
            async {
                let init = init::Init {
                    config: &config,
                    secrets: config.secrets.pool()?,
                };
                if !skip_couchdb {
                    init.couchdb().await?;
                }
                if !skip_rabbitmq {
                    init.rabbitmq(!skip_rabbitmq_accounts).await?;
                }
                anyhow::Ok(())
            }
            .await
        }
        Commands::RabbitmqPermissions => {
            for line in init::permission_commands(&config) {
                println!("{line}");
            }
            Ok(())
        }
        Commands::Remote(_) | Commands::Completion { shell: _ } => Ok(()),
    };
    if let Err(e) = result {
        error!(error = %format!("{e:#}"), "regencyctl failed");
        std::process::exit(1);
    }
}
