//! `scriber-mcp`: a Model Context Protocol server over stdio, so Claude Code,
//! Kiro CLI and other MCP clients can dictate with Scriber and read the
//! Scriber app's recording library.
//!
//! This file is the real-hardware glue only (the real engine, the process's
//! stdio and `$HOME`), so the gate leaves it unmeasured; every rule is in the
//! modules, tested in process over in-memory streams and a fake engine.

mod dictate;
mod library;
mod paths;
mod protocol;
#[cfg(test)]
mod tests;
mod tools;

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use scriber_engine::Engine;

fn main() -> ExitCode {
    let mut log = std::io::stderr();
    let Some(home) = std::env::var_os("HOME") else {
        let _logged = writeln!(log, "scriber-mcp: HOME is not set");
        return ExitCode::FAILURE;
    };
    let paths = paths::Paths::under_home(&PathBuf::from(home));
    let mut tools = tools::Tools::new(paths, Box::new(Engine::open));
    let served = protocol::run(
        &mut std::io::stdin().lock(),
        &mut std::io::stdout().lock(),
        &mut log,
        &mut tools,
    );
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let _logged = writeln!(log, "scriber-mcp: {e}");
            ExitCode::FAILURE
        }
    }
}
