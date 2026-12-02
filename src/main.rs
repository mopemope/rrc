mod config;
mod local;
mod remote;
mod utils;
mod vcs;

use anyhow::Result;
use clap::{Parser, Subcommand};
use log::debug;
use std::{
    env,
    io::{self, Write},
    path::PathBuf,
};

#[derive(Debug, Parser)]
#[command(
    name = "rrc",
    version,
    about = "A manage remote repository clones",
    arg_required_else_help = true
)]
struct Cli {
    /// Set config file (defaults to RRC_CONFIG or ~/rrc.toml)
    #[arg(short, long, value_name = "FILE")]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Clone remote repository
    Get {
        /// Select profile
        #[arg(short, long, value_name = "profile")]
        profile: Option<String>,

        /// Update local repository if cloned already
        #[arg(short, long)]
        update: bool,

        /// Look after get
        #[arg(short, long)]
        look: bool,

        /// Source repository url
        #[arg(required = true, value_name = "repository url")]
        url: Vec<String>,
    },
    /// List local repositories
    List {
        /// Select profile
        #[arg(short, long, value_name = "profile")]
        profile: Option<String>,

        /// Perform an exact match
        #[arg(short, long, value_name = "query")]
        exact: Option<String>,
    },
    /// Update local repositories
    Update {
        /// Select profile
        #[arg(short, long, value_name = "profile")]
        profile: Option<String>,

        /// Perform an exact match
        #[arg(short, long, value_name = "query")]
        exact: Option<String>,
    },
    /// Look local repository
    Look {
        /// Select profile
        #[arg(short, long, value_name = "profile")]
        profile: Option<String>,

        /// Find repositories by fuzzy path match
        #[arg(value_name = "query", value_parser = clap::builder::NonEmptyStringValueParser::new())]
        query: String,
    },
    /// Remove local repositories
    Remove {
        /// Select profile
        #[arg(short, long, value_name = "profile")]
        profile: Option<String>,

        /// Find repositories by fuzzy path match
        #[arg(value_name = "query", value_parser = clap::builder::NonEmptyStringValueParser::new())]
        query: String,
    },
    /// Execute command for each local repositories
    Each {
        /// Select profile
        #[arg(short, long, value_name = "profile")]
        profile: Option<String>,

        /// Dry run
        #[arg(short, long)]
        dry_run: bool,

        /// Perform an exact match
        #[arg(short, long, value_name = "query")]
        exact: Option<String>,

        /// Run command
        #[arg(raw = true, required = true, value_name = "command")]
        command: Vec<String>,
    },
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let config_path = cli
        .config
        .or_else(|| env::var_os("RRC_CONFIG").map(PathBuf::from));

    let mut config = config::parse_config(config_path.as_deref())?;
    debug!("config_path {config_path:?} config {config:?}");

    match &cli.command {
        Commands::Get {
            profile,
            update,
            look,
            url,
        } => {
            config.look = *look;
            config.profile = profile.as_deref();
            for url in url {
                debug!("repository url {url}");
                remote::get(&config, url, *update)?;
            }
            Ok(())
        }
        Commands::List { profile, exact } => {
            config.profile = profile.as_deref();
            local::list(&config, exact.as_deref())
        }
        Commands::Update { profile, exact } => {
            config.profile = profile.as_deref();
            local::update(&config, exact.as_deref())
        }
        Commands::Look { profile, query } => {
            config.profile = profile.as_deref();
            local::look(&config, query)
        }
        Commands::Remove { profile, query } => {
            config.profile = profile.as_deref();
            local::remove(&config, query)
        }
        Commands::Each {
            profile,
            dry_run,
            exact,
            command,
        } => {
            config.profile = profile.as_deref();
            config.dry_run = *dry_run;
            let cmd: Vec<&str> = command.iter().map(String::as_str).collect();
            config.each_cmd = Some(&cmd);
            local::each_exec(&config, exact.as_deref())
        }
    }
}

fn main() {
    env_logger::init();
    if let Err(err) = run() {
        let _ = writeln!(io::stderr().lock(), "rrc: {err:#}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn verify_cli() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parse_each_command() {
        let cli =
            Cli::try_parse_from(["rrc", "each", "-d", "-e", "foo", "--", "git", "-v"]).unwrap();
        match cli.command {
            Commands::Each {
                dry_run,
                exact,
                command,
                ..
            } => {
                assert!(dry_run);
                assert_eq!(exact.as_deref(), Some("foo"));
                assert_eq!(command, vec!["git", "-v"]);
            }
            _ => panic!("unexpected subcommand"),
        }
    }
}
