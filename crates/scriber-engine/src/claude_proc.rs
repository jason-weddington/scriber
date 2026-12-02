//! The real `claude` CLI process. Starting it sends text to Anthropic on
//! the user's account, so no test calls this; tests give
//! [`crate::Adapters::claude`] a scripted stand-in, and `claude.rs` holds
//! every rule.

use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use scriber_core::ports::{PortError, fail};
use scriber_core::sync::lock;

use crate::claude::{ClaudeChild, ClaudeLauncher, ClaudeSpawn};

/// Starts `claude` with [`std::process::Command`]: standard input and output
/// piped, standard error discarded, in a process group of its own (so the
/// kill reaches anything it started), without `CLAUDECODE` (so a Scriber
/// started from a Claude Code terminal is not taken for a nested session).
/// The kill sends `SIGKILL` to the group with `/bin/kill`, then to the
/// process, and reaps it.
pub struct SystemLauncher;

impl ClaudeLauncher for SystemLauncher {
    fn launch(&self, spawn: &ClaudeSpawn) -> Result<ClaudeChild, PortError> {
        let mut command = Command::new(&spawn.program);
        let _command = command
            .args(&spawn.args)
            .current_dir(&spawn.dir)
            .env("PATH", &spawn.path)
            .env_remove("CLAUDECODE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt as _;
            let _grouped = command.process_group(0);
        }
        let mut child = command.spawn().map_err(fail)?;
        let pipes = (child.stdin.take(), child.stdout.take());
        let (Some(stdin), Some(stdout)) = pipes else {
            let _killed = child.kill();
            let _reaped = child.wait();
            return Err(PortError("the claude CLI has no pipes".to_string()));
        };
        let group = format!("-{}", child.id());
        let slot = Mutex::new(Some(child));
        Ok(ClaudeChild {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            kill: Arc::new(move || {
                let taken = lock(&slot).take();
                if let Some(mut running) = taken {
                    let _group = Command::new("/bin/kill")
                        .args(["-KILL", "--", &group])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status();
                    let _killed = running.kill();
                    let _reaped = running.wait();
                }
            }),
        })
    }
}
