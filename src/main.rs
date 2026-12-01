mod archive;
mod cli;
mod commands;
mod config;
mod desktop;
mod forge;
mod state;
mod util;
mod web;

use clap::Parser;

fn main() {
    if let Err(e) = commands::run(cli::Cli::parse()) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}
