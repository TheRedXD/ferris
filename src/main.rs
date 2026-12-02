mod commands;
mod rustdoc;
mod spinner;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "ferris", version, about = "A bundle of useful Rust dev scripts")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// List the Cargo features of a crate on crates.io
    Features(commands::features::FeaturesArgs),

    /// Show implementors of a stdlib trait
    Trait(commands::trait_cmd::TraitArgs),

    /// Search stdlib documentation (prefix with @ to read docs, or N/ to limit)
    Whatis(commands::whatis::WhatisArgs),

    /// Search, preview, or generate open-source licenses (SPDX, choosealicense.com and GitHub)
    License(commands::license::LicenseArgs),
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Features(args) => commands::features::run(args),
        Commands::Trait(args) => commands::trait_cmd::run(args),
        Commands::Whatis(args) => commands::whatis::run(args),
        Commands::License(args) => commands::license::run(args),
    }
}
