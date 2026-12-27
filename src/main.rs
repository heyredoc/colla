//! colla：部門共用的 agent 終端機。

mod boxinit;
mod check;
mod cli;
mod handoff;
mod demo;
mod hub;
mod lang;
mod node;
mod proto;
mod sprite;
mod sys;
mod tui;
mod usage;
mod wire;

fn main() {
    if let Err(e) = cli::run() {
        eprintln!("{}", lang::why(&e));
        std::process::exit(1);
    }
}
