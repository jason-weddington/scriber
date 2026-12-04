//! Cleanup through Claude: one long-lived `claude -p` session that the
//! cleanup pass asks instead of Ollama when `settings.json` chooses
//! `"cleanup_backend": "claude"`. This is the only path in Scriber that sends
//! text off the Mac: each transcript goes to Anthropic through the user's
//! own `claude` CLI (Claude Code), on their account.
//!
//! The session runs `claude -p` with [`claude_args`] (Sonnet at low effort,
//! stream-json in and out, no tools, no MCP servers, only project settings,
//! no slash commands, no session saved to disk) from an empty folder of its
//! own in the temporary folder, so no `CLAUDE.md`, settings or hooks load.
//! The system prompt is the core's cleanup prompt
//! ([`scriber_core::cleanup::PROMPT`]), then [`CLAUDE_REPLY_FORMAT`], then the
//! glossary part of the core's request, so the glossary is sent (and cached)
//! once per session; each dictation sends only `Transcript:` and its text as
//! one user turn. The reply is the `result` of the turn's `result` event,
//! parsed exactly like Ollama Cloud's (one optional outer ` ```json ` fence,
//! then the three-field JSON), and judged by the core's
//! `cleanup::accept_reply_with_lexicon` as every other reply is.
//!
//! The session is started again before a turn when the glossary (so the
//! system prompt) changed, after [`CLAUDE_RESTART_EVERY`] answered turns (so
//! its history never grows without bound), or when it is gone (it exited, or
//! [`Claude::stop`] killed it). A turn that fails (it could not be written,
//! the CLI stopped, answered with an error, or did not answer within the
//! timeout, [`crate::CLEANUP_TIMEOUT`]) kills the session, and the next
//! cleanup starts a new one; a reply that is not the expected JSON keeps it.
//! Every failure is an error, so the transcript stays raw, exactly as when
//! Ollama is down.
//!
//! Spawning the process and its pipes is the one real effect, behind
//! [`ClaudeLauncher`] (`claude_proc.rs` holds the real one, which the gate
//! never runs); everything here is tested against a scripted stand-in.

use std::ffi::{OsStr, OsString};
use std::io::{BufRead as _, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use scriber_core::cleanup;
use scriber_core::ports::{PortError, fail};
use scriber_core::sync::lock;
use serde_json::{Value, json};

use crate::ollama::{CLEANUP_TIMEOUT, NOTES_TIMEOUT, reply_field};
use crate::warm::Warmer;

/// The model the session asks (`--model`).
pub const CLAUDE_MODEL: &str = "sonnet";

/// How many answered turns one session serves before the next cleanup starts
/// a fresh one, so its history (every turn is kept) stays small.
pub const CLAUDE_RESTART_EVERY: u32 = 20;

/// Why cleanup with Claude failed when no `claude` CLI was found.
pub const CLAUDE_MISSING: &str =
    "Could not find the claude CLI. Install Claude Code or switch the cleanup backend to Local AI.";

/// Why cleanup with Claude failed where it is turned off
/// ([`ClaudeSource::Off`], the web server) or cannot be started
/// ([`NoLauncher`]).
pub const CLAUDE_UNAVAILABLE: &str =
    "Cleanup with Claude is not available here. Switch the cleanup backend to Local AI.";

/// What the system prompt adds after the cleanup prompt, since the CLI has
/// no structured output: the reply's shape.
pub const CLAUDE_REPLY_FORMAT: &str = "Answer with only one JSON object and nothing before or after it, in the form {\"replacements\": [{\"from\": \"...\", \"to\": \"...\"}], \"learned\": [\"...\"], \"transcript\": \"...\"}.";

/// The keep-warm thread's name for the Claude session: a name no Ollama
/// model can have (it holds spaces), so the route never mistakes one.
pub(crate) const CLAUDE_WARM: &str = "claude cli session";

/// Where the core's request turns from the glossary to the transcript.
const TRANSCRIPT: &str = "\n\nTranscript:\n";

/// The glossary part of a request with no glossary.
const NO_GLOSSARY: &str = "Glossary: none";

/// Why a turn failed when the CLI stopped before answering.
const STOPPED: &str = "the claude CLI stopped before answering";

/// Why a turn failed when it took longer than the timeout.
const TIMED_OUT: &str = "the claude CLI did not answer in time";

/// Why a turn failed when the `result` event held no text.
const NO_TEXT: &str = "the claude CLI's answer has no text";

/// Where the `claude` CLI comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ClaudeSource {
    /// The first file named `claude` in an absolute `PATH` folder, else
    /// `~/.local/bin/claude`, `~/.claude/local/claude`,
    /// `/opt/homebrew/bin/claude` or `/usr/local/bin/claude`, looked up at
    /// each session start (the default).
    #[default]
    Lookup,
    /// This file.
    Path(PathBuf),
    /// Never: cleanup with Claude fails with [`CLAUDE_UNAVAILABLE`] (the web
    /// server, so no client can make the host send text to Anthropic).
    Off,
}

/// How to start one session: the program, its arguments, its working
/// folder and the `PATH` it gets (the program's own folder first, so a
/// `#!/usr/bin/env node` launcher finds the node beside it).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSpawn {
    /// The `claude` CLI.
    pub program: PathBuf,
    /// [`claude_args`] for the session's system prompt.
    pub args: Vec<String>,
    /// The empty folder it runs in.
    pub dir: PathBuf,
    /// Its `PATH`.
    pub path: OsString,
}

/// A started session's pipes and its kill switch.
pub struct ClaudeChild {
    /// The CLI's standard input: one stream-json message per line.
    pub stdin: Box<dyn Write + Send>,
    /// The CLI's standard output: one stream-json event per line.
    pub stdout: Box<dyn Read + Send>,
    /// Kills the process (and its process group) and reaps it; calling it
    /// again does nothing. Its output then ends.
    pub kill: Arc<dyn Fn() + Send + Sync>,
}

/// Starts the `claude` CLI ([`crate::SystemLauncher`] for the real one).
pub trait ClaudeLauncher {
    /// Starts `spawn.program` with `spawn.args` in `spawn.dir`, its standard
    /// input and output piped.
    ///
    /// # Errors
    ///
    /// The process could not be started.
    fn launch(&self, spawn: &ClaudeSpawn) -> Result<ClaudeChild, PortError>;
}

/// A launcher for an app that never starts the CLI: every launch fails with
/// [`CLAUDE_UNAVAILABLE`].
pub struct NoLauncher;

impl ClaudeLauncher for NoLauncher {
    fn launch(&self, _spawn: &ClaudeSpawn) -> Result<ClaudeChild, PortError> {
        Err(PortError(CLAUDE_UNAVAILABLE.to_string()))
    }
}

/// The session's arguments: `-p`, Sonnet at low effort, stream-json in and
/// out (`--verbose`, which the CLI requires for stream-json output with
/// `-p`), no tools, only the MCP servers of an absent `--mcp-config` (none),
/// only project settings (the empty folder has none), no slash commands, no
/// session kept on disk, and `system` as the whole system prompt.
#[must_use]
pub fn claude_args(system: &str) -> Vec<String> {
    [
        "-p",
        "--model",
        CLAUDE_MODEL,
        "--effort",
        "low",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--tools",
        "",
        "--strict-mcp-config",
        "--setting-sources",
        "project",
        "--disable-slash-commands",
        "--no-session-persistence",
        "--system-prompt",
        system,
    ]
    .map(str::to_string)
    .to_vec()
}

/// The session's system prompt: the cleanup prompt `system`, the reply's
/// shape, and the request's `glossary` part.
fn system_prompt(system: &str, glossary: &str) -> String {
    format!("{system}\n\n{CLAUDE_REPLY_FORMAT}\n\n{glossary}")
}

/// One user turn as a stream-json line.
fn turn(text: &str) -> String {
    let message = json!({
        "type": "user",
        "session_id": "",
        "parent_tool_use_id": null,
        "message": {"role": "user", "content": format!("Transcript:\n{text}")},
    });
    format!("{message}\n")
}

/// The answer in one output line: `None` for anything but a `result` event
/// (other events and lines that are not JSON are skipped), its `result`
/// text for a successful one.
fn answer(line: &str) -> Result<Option<String>, PortError> {
    let Ok(event) = serde_json::from_str::<Value>(line) else {
        return Ok(None);
    };
    if event.get("type").and_then(Value::as_str) != Some("result") {
        return Ok(None);
    }
    let text = event.get("result").and_then(Value::as_str);
    if event.get("is_error").and_then(Value::as_bool) == Some(true)
        || event.get("subtype").and_then(Value::as_str) != Some("success")
    {
        return Err(PortError(format!(
            "the claude CLI answered with an error: {}",
            text.unwrap_or("no reason given")
        )));
    }
    text.map(|t| Some(t.to_string()))
        .ok_or_else(|| PortError(NO_TEXT.to_string()))
}

/// Where [`ClaudeSource::Lookup`] looks, in order: `claude` in each absolute
/// folder of `path`, then under `home`, then Homebrew's and `/usr/local`'s.
fn candidates(path: Option<&OsStr>, home: Option<&Path>) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = path
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join("claude"))
        .collect();
    if let Some(home) = home {
        all.extend([
            home.join(".local/bin/claude"),
            home.join(".claude/local/claude"),
        ]);
    }
    all.extend(["/opt/homebrew/bin/claude", "/usr/local/bin/claude"].map(PathBuf::from));
    all
}

/// The child's `PATH`: `program`'s folder, then `path` when there is one.
fn child_path(program: &Path, path: Option<&OsStr>) -> OsString {
    let mut joined = OsString::from(program.parent().unwrap_or(program));
    if let Some(path) = path.filter(|p| !p.is_empty()) {
        joined.push(":");
        joined.push(path);
    }
    joined
}

/// A running session.
struct Session {
    stdin: Box<dyn Write + Send>,
    /// The CLI's output lines, until it ends.
    lines: Receiver<String>,
    /// The system prompt it was started with.
    system: String,
    /// The turns it has answered.
    turns: u32,
    kill: Arc<dyn Fn() + Send + Sync>,
}

impl Drop for Session {
    fn drop(&mut self) {
        (self.kill)();
    }
}

impl Session {
    /// Whether its output is still open, skipping what it said between
    /// turns.
    fn alive(&self) -> bool {
        loop {
            match self.lines.try_recv() {
                Ok(_) => {}
                Err(TryRecvError::Empty) => return true,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
    }

    /// Sends `text` as one turn and waits up to `timeout` for its result.
    fn ask(&mut self, text: &str, timeout: Duration) -> Result<String, PortError> {
        let started = Instant::now();
        self.stdin
            .write_all(turn(text).as_bytes())
            .and_then(|()| self.stdin.flush())
            .map_err(|e| PortError(format!("could not write to the claude CLI: {e}")))?;
        loop {
            match self
                .lines
                .recv_timeout(timeout.saturating_sub(started.elapsed()))
            {
                Ok(line) => {
                    if let Some(answered) = answer(&line)? {
                        self.turns = self.turns.saturating_add(1);
                        return Ok(answered);
                    }
                }
                Err(RecvTimeoutError::Timeout) => return Err(PortError(TIMED_OUT.to_string())),
                Err(RecvTimeoutError::Disconnected) => return Err(PortError(STOPPED.to_string())),
            }
        }
    }
}

/// What the session lock guards.
#[derive(Default)]
struct State {
    session: Option<Session>,
    /// The system prompt of the last cleanup, which a warm start reuses.
    system: Option<String>,
}

/// The Claude cleanup backend: at most one session, started on demand or by
/// the keep-warm thread ([`Warmer`]), killed by [`Self::stop`] or on drop.
pub(crate) struct Claude {
    source: ClaudeSource,
    launcher: Arc<dyn ClaudeLauncher + Send + Sync>,
    /// The empty folder the CLI runs in.
    dir: PathBuf,
    /// The `PATH` and home folder the lookup and the child use.
    path: Option<OsString>,
    home: Option<PathBuf>,
    timeout: Duration,
    state: Mutex<State>,
    /// The live session's kill switch, apart from the session lock so that
    /// [`Self::stop`] never waits for a turn; `None` once stopped.
    live: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Claude {
    /// The backend over `launcher`, finding the CLI by `source` with this
    /// process's `PATH` and `HOME`, running it in `scriber-claude` in the
    /// temporary folder, with [`CLEANUP_TIMEOUT`] per turn.
    pub(crate) fn new(
        source: ClaudeSource,
        launcher: Arc<dyn ClaudeLauncher + Send + Sync>,
    ) -> Self {
        Self::with(
            source,
            launcher,
            std::env::temp_dir().join("scriber-claude"),
            (
                std::env::var_os("PATH"),
                std::env::var_os("HOME").map(PathBuf::from),
            ),
            CLEANUP_TIMEOUT,
        )
    }

    /// [`Self::new`] in `dir`, with this `PATH` and home, and `timeout`.
    fn with(
        source: ClaudeSource,
        launcher: Arc<dyn ClaudeLauncher + Send + Sync>,
        dir: PathBuf,
        (path, home): (Option<OsString>, Option<PathBuf>),
        timeout: Duration,
    ) -> Self {
        Self {
            source,
            launcher,
            dir,
            path,
            home,
            timeout,
            state: Mutex::default(),
            live: Mutex::default(),
        }
    }

    /// The core's cleanup `request` under the cleanup prompt `system`,
    /// through the session for the request's glossary.
    pub(crate) fn clean(&self, system: &str, request: &str) -> Result<cleanup::Reply, PortError> {
        let (glossary, text) = request
            .split_once(TRANSCRIPT)
            .unwrap_or((NO_GLOSSARY, request));
        let prompt = system_prompt(system, glossary);
        let mut state = lock(&self.state);
        state.system = Some(prompt.clone());
        let answered = self
            .ready(&mut state, &prompt)
            .and_then(|session| session.ask(text, self.timeout));
        match answered {
            Ok(content) => reply_field(&content, true, false),
            Err(e) => {
                state.session = None;
                Err(e)
            }
        }
    }

    /// A meeting's notes: `transcript` as one turn of a session whose whole
    /// system prompt is `system` (so a cleanup afterwards starts its own),
    /// waiting at least [`NOTES_TIMEOUT`]. The answer is the text as it is.
    pub(crate) fn notes(&self, system: &str, transcript: &str) -> Result<String, PortError> {
        let mut state = lock(&self.state);
        let answered = self
            .ready(&mut state, system)
            .and_then(|session| session.ask(transcript, self.timeout.max(NOTES_TIMEOUT)));
        if answered.is_err() {
            state.session = None;
        }
        answered
    }

    /// Starts the session ahead of the next cleanup, with the last cleanup's
    /// system prompt (or no glossary before the first); a running one that
    /// is still usable is kept.
    fn start(&self) -> Result<(), PortError> {
        let mut state = lock(&self.state);
        let prompt = state
            .system
            .clone()
            .unwrap_or_else(|| system_prompt(cleanup::PROMPT, NO_GLOSSARY));
        self.ready(&mut state, &prompt).map(|_| ())
    }

    /// Kills the session now, without waiting for a turn in flight (which
    /// then fails); the next cleanup or warm start begins a new one.
    pub(crate) fn stop(&self) {
        let kill = lock(&self.live).take();
        if let Some(kill) = kill {
            kill();
        }
    }

    /// The session for `prompt`: the running one while it was started with
    /// `prompt`, has answered fewer than [`CLAUDE_RESTART_EVERY`] turns, was
    /// not stopped and is still open; else a new one (the old one killed
    /// first).
    fn ready<'s>(&self, state: &'s mut State, prompt: &str) -> Result<&'s mut Session, PortError> {
        let live = lock(&self.live).is_some();
        let usable = state.session.as_ref().is_some_and(|s| {
            live && s.system == prompt && s.turns < CLAUDE_RESTART_EVERY && s.alive()
        });
        // An unusable session is dropped (so killed) before the new one starts.
        let kept = state.session.take().filter(|_| usable);
        let session = match kept {
            Some(session) => session,
            None => self.spawn(prompt)?,
        };
        Ok(state.session.insert(session))
    }

    /// Starts a session with the system prompt `prompt`, its output read
    /// line by line on a `scriber-claude` thread.
    fn spawn(&self, prompt: &str) -> Result<Session, PortError> {
        let program = self.program()?;
        std::fs::create_dir_all(&self.dir).map_err(fail)?;
        let ClaudeChild {
            stdin,
            stdout,
            kill,
        } = self.launcher.launch(&ClaudeSpawn {
            path: child_path(&program, self.path.as_deref()),
            program,
            args: claude_args(prompt),
            dir: self.dir.clone(),
        })?;
        let (tx, lines) = mpsc::channel();
        // A failed spawn drops the sender, so the turn sees the CLI stopped.
        let _reader = std::thread::Builder::new()
            .name("scriber-claude".to_string())
            .spawn(move || {
                let _ended = BufReader::new(stdout)
                    .lines()
                    .map_while(Result::ok)
                    .try_for_each(|line| tx.send(line));
            });
        *lock(&self.live) = Some(Arc::clone(&kill));
        Ok(Session {
            stdin,
            lines,
            system: prompt.to_string(),
            turns: 0,
            kill,
        })
    }

    /// The CLI to start, by [`Self::source`].
    fn program(&self) -> Result<PathBuf, PortError> {
        let found = match &self.source {
            ClaudeSource::Off => return Err(PortError(CLAUDE_UNAVAILABLE.to_string())),
            ClaudeSource::Path(path) => path.is_file().then(|| path.clone()),
            ClaudeSource::Lookup => candidates(self.path.as_deref(), self.home.as_deref())
                .into_iter()
                .find(|p| p.is_file()),
        };
        found.ok_or_else(|| PortError(CLAUDE_MISSING.to_string()))
    }
}

impl Warmer for Claude {
    fn warm(&self, _model: &str) -> Result<(), PortError> {
        self.start()
    }

    fn release(&self, _model: &str) -> Result<(), PortError> {
        self.stop();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::ffi::OsString;
    use std::io::{self, Read, Write};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use scriber_core::cleanup::{self, Replacement};
    use scriber_core::ports::PortError;
    use tempfile::TempDir;

    use super::{
        CLAUDE_MISSING, CLAUDE_MODEL, CLAUDE_REPLY_FORMAT, CLAUDE_RESTART_EVERY,
        CLAUDE_UNAVAILABLE, Claude, ClaudeChild, ClaudeLauncher, ClaudeSource, ClaudeSpawn,
        NoLauncher, Warmer, answer, candidates, child_path, claude_args, turn,
    };

    /// What the fake CLI does with one turn.
    #[derive(Clone)]
    enum Step {
        /// Prints these lines.
        Say(Vec<String>),
        /// Says nothing (so the turn times out).
        Silent,
        /// Exits.
        Exit,
        /// Prints these lines after this long.
        Late(Duration, Vec<String>),
    }

    /// A result event answering `text`.
    fn result(text: &str) -> String {
        serde_json::json!({
            "type": "result", "subtype": "success", "is_error": false,
            "result": text, "total_cost_usd": 0.0025,
        })
        .to_string()
    }

    /// The fake CLI's whole answer to a turn: an assistant event, then the
    /// result carrying `reply`.
    fn answers(reply: &str) -> Step {
        Step::Say(vec![
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"…"}]}}"#
                .to_string(),
            result(reply),
        ])
    }

    /// A JSON reply whose transcript is `text`.
    fn json_reply(text: &str) -> String {
        serde_json::json!({"replacements": [], "learned": [], "transcript": text}).to_string()
    }

    type Out = Arc<Mutex<Option<Sender<Vec<u8>>>>>;

    /// The fake CLI's output: blocks until a line or the end.
    struct FakeOut {
        rx: Receiver<Vec<u8>>,
        buf: VecDeque<u8>,
    }

    impl Read for FakeOut {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.buf.is_empty() {
                // The end leaves the buffer empty, so the read answers 0.
                self.buf.extend(self.rx.recv().unwrap_or_default());
            }
            let n = out.len().min(self.buf.len());
            for (slot, byte) in out.iter_mut().zip(self.buf.drain(..n)) {
                *slot = byte;
            }
            Ok(n)
        }
    }

    /// The fake CLI's input: each line it receives plays the next step.
    struct FakeIn {
        steps: VecDeque<Step>,
        out: Out,
        written: Arc<Mutex<Vec<String>>>,
        broken: bool,
    }

    impl Write for FakeIn {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.broken {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken pipe"));
            }
            self.written
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(buf).into_owned());
            match self.steps.pop_front().unwrap_or(Step::Silent) {
                Step::Say(lines) => {
                    for tx in self.out.lock().unwrap().iter() {
                        for line in &lines {
                            tx.send(format!("{line}\n").into_bytes()).unwrap();
                        }
                    }
                }
                Step::Silent => {}
                Step::Exit => drop(self.out.lock().unwrap().take()),
                Step::Late(after, lines) => {
                    let tx = self.out.lock().unwrap().clone();
                    let _late = std::thread::spawn(move || {
                        std::thread::sleep(after);
                        for line in &lines {
                            let _sent = tx
                                .iter()
                                .try_for_each(|t| t.send(format!("{line}\n").into_bytes()));
                        }
                    });
                }
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// One scripted process: what it prints at start, then per turn.
    #[derive(Clone, Default)]
    struct Script {
        start: Vec<String>,
        steps: Vec<Step>,
        broken: bool,
    }

    /// A launcher that starts scripted processes, one per launch.
    #[derive(Default)]
    struct FakeLauncher {
        scripts: Mutex<VecDeque<Script>>,
        spawns: Mutex<Vec<ClaudeSpawn>>,
        written: Arc<Mutex<Vec<String>>>,
        kills: Arc<AtomicUsize>,
        outs: Mutex<Vec<Out>>,
        refuse: bool,
    }

    impl FakeLauncher {
        fn with(scripts: Vec<Script>) -> Arc<Self> {
            Arc::new(Self {
                scripts: Mutex::new(scripts.into()),
                ..Self::default()
            })
        }

        fn spawns(&self) -> Vec<ClaudeSpawn> {
            self.spawns.lock().unwrap().clone()
        }

        fn kills(&self) -> usize {
            self.kills.load(Ordering::SeqCst)
        }

        fn written(&self) -> Vec<String> {
            self.written.lock().unwrap().clone()
        }

        /// Makes the `n`th process exit on its own.
        fn exit(&self, n: usize) {
            drop(self.outs.lock().unwrap()[n].lock().unwrap().take());
        }
    }

    impl ClaudeLauncher for FakeLauncher {
        fn launch(&self, spawn: &ClaudeSpawn) -> Result<ClaudeChild, PortError> {
            if self.refuse {
                return Err(PortError("no such file".to_string()));
            }
            self.spawns.lock().unwrap().push(spawn.clone());
            let script = self.scripts.lock().unwrap().pop_front().unwrap_or_default();
            let (tx, rx) = mpsc::channel();
            for line in &script.start {
                tx.send(format!("{line}\n").into_bytes()).unwrap();
            }
            let out: Out = Arc::new(Mutex::new(Some(tx)));
            self.outs.lock().unwrap().push(Arc::clone(&out));
            let (kills, killed) = (Arc::clone(&self.kills), Arc::clone(&out));
            Ok(ClaudeChild {
                stdin: Box::new(FakeIn {
                    steps: script.steps.into(),
                    out,
                    written: Arc::clone(&self.written),
                    broken: script.broken,
                }),
                stdout: Box::new(FakeOut {
                    rx,
                    buf: VecDeque::new(),
                }),
                kill: Arc::new(move || {
                    if killed.lock().unwrap().take().is_some() {
                        let _before = kills.fetch_add(1, Ordering::SeqCst);
                    }
                }),
            })
        }
    }

    /// A temporary folder holding an executable-looking `claude` file.
    fn installed() -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let program = dir.path().join("bin").join("claude");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(&program, "#!/bin/sh\n").unwrap();
        (dir, program)
    }

    /// The backend over `launcher` running `program`, with `timeout`.
    fn backend(
        dir: &TempDir,
        program: &Path,
        launcher: &Arc<FakeLauncher>,
        timeout: Duration,
    ) -> Claude {
        Claude::with(
            ClaudeSource::Path(program.to_path_buf()),
            shared(launcher),
            dir.path().join("work"),
            (Some(OsString::from("/usr/bin:/bin")), None),
            timeout,
        )
    }

    /// `launcher` as the backend takes it.
    fn shared(launcher: &Arc<FakeLauncher>) -> Arc<dyn ClaudeLauncher + Send + Sync> {
        Arc::<FakeLauncher>::clone(launcher)
    }

    const LONG: Duration = Duration::from_secs(20);

    /// The core's request for `text` with `terms`.
    fn request(text: &str, terms: &[&str]) -> String {
        let terms: Vec<String> = terms.iter().map(|t| (*t).to_string()).collect();
        cleanup::request(text, &terms, &[])
    }

    #[test]
    fn the_arguments_are_the_roadmaps_and_the_system_prompt_is_last() {
        assert_eq!(CLAUDE_MODEL, "sonnet");
        assert_eq!(CLAUDE_RESTART_EVERY, 20);
        assert_eq!(
            claude_args("SYSTEM"),
            [
                "-p",
                "--model",
                "sonnet",
                "--effort",
                "low",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--tools",
                "",
                "--strict-mcp-config",
                "--setting-sources",
                "project",
                "--disable-slash-commands",
                "--no-session-persistence",
                "--system-prompt",
                "SYSTEM",
            ]
        );
    }

    #[test]
    fn a_turn_is_one_stream_json_user_message_with_only_the_transcript() {
        let line = turn("hello \"world\"\nagain");
        assert!(line.ends_with("}\n"), "one line: {line}");
        assert_eq!(line.matches('\n').count(), 1, "newlines escaped: {line}");
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "type": "user", "session_id": "", "parent_tool_use_id": null,
                "message": {"role": "user", "content": "Transcript:\nhello \"world\"\nagain"},
            })
        );
    }

    #[test]
    fn only_a_result_event_answers() {
        assert_eq!(answer("not json").unwrap(), None, "noise is skipped");
        assert_eq!(answer("").unwrap(), None, "blank");
        assert_eq!(
            answer(r#"{"type":"system","subtype":"init"}"#).unwrap(),
            None
        );
        assert_eq!(answer("[1,2]").unwrap(), None, "not an event");
        assert_eq!(answer(&result("hi")).unwrap(), Some("hi".to_string()));
        assert_eq!(
            answer(r#"{"type":"result","subtype":"success","is_error":true,"result":"Invalid API key · Please run /login"}"#)
                .unwrap_err()
                .0,
            "the claude CLI answered with an error: Invalid API key · Please run /login"
        );
        assert_eq!(
            answer(r#"{"type":"result","subtype":"error_during_execution","is_error":false}"#)
                .unwrap_err()
                .0,
            "the claude CLI answered with an error: no reason given"
        );
        assert_eq!(
            answer(r#"{"type":"result","subtype":"success"}"#)
                .unwrap_err()
                .0,
            "the claude CLI's answer has no text"
        );
        assert_eq!(
            answer(r#"{"type":"result","subtype":"success","is_error":false,"result":7}"#)
                .unwrap_err()
                .0,
            "the claude CLI's answer has no text"
        );
    }

    #[test]
    fn the_lookup_tries_path_then_the_usual_places() {
        assert_eq!(
            candidates(
                Some(&OsString::from("/a/bin:relative:/b")),
                Some(Path::new("/Users/me"))
            ),
            [
                "/a/bin/claude",
                "/b/claude",
                "/Users/me/.local/bin/claude",
                "/Users/me/.claude/local/claude",
                "/opt/homebrew/bin/claude",
                "/usr/local/bin/claude",
            ]
            .map(PathBuf::from)
        );
        assert_eq!(
            candidates(None, None),
            ["/opt/homebrew/bin/claude", "/usr/local/bin/claude"].map(PathBuf::from)
        );
    }

    #[test]
    fn the_child_path_starts_with_the_programs_folder() {
        assert_eq!(
            child_path(
                Path::new("/opt/x/claude"),
                Some(&OsString::from("/usr/bin"))
            ),
            "/opt/x:/usr/bin"
        );
        assert_eq!(child_path(Path::new("/opt/x/claude"), None), "/opt/x");
        assert_eq!(
            child_path(Path::new("/opt/x/claude"), Some(&OsString::new())),
            "/opt/x"
        );
        assert_eq!(child_path(Path::new("/"), None), "/");
    }

    #[test]
    fn a_cleanup_starts_a_session_and_reads_the_result() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![Script {
            start: vec![
                r#"{"type":"system","subtype":"init"}"#.to_string(),
                "a warning that is not JSON".to_string(),
            ],
            steps: vec![answers(
                r#"```json
{"replacements":[{"from":"said","to":"Zed"}],"learned":["Zed"],"transcript":"Zed world"}
```"#,
            )],
            ..Script::default()
        }]);
        let claude = backend(&dir, &program, &launcher, LONG);
        let reply = claude
            .clean(
                cleanup::PROMPT,
                &request("said world", &["Zed", "Kubernetes"]),
            )
            .unwrap();
        assert_eq!(
            reply,
            cleanup::Reply {
                replacements: vec![Replacement {
                    from: "said".to_string(),
                    to: "Zed".to_string()
                }],
                learned: vec!["Zed".to_string()],
                transcript: "Zed world".to_string(),
            }
        );
        let system = format!(
            "{}\n\n{CLAUDE_REPLY_FORMAT}\n\nGlossary:\nZed\nKubernetes",
            cleanup::PROMPT
        );
        assert_eq!(
            launcher.spawns(),
            [ClaudeSpawn {
                program: program.clone(),
                args: claude_args(&system),
                dir: dir.path().join("work"),
                path: OsString::from(format!(
                    "{}:/usr/bin:/bin",
                    program.parent().unwrap().display()
                )),
            }]
        );
        assert!(dir.path().join("work").is_dir(), "its folder is made");
        assert_eq!(
            launcher.written(),
            [turn("said world")],
            "only the transcript"
        );
        assert_eq!(launcher.kills(), 0, "kept running");
        drop(claude);
        assert_eq!(launcher.kills(), 1, "killed with the backend");
    }

    #[test]
    fn the_session_is_reused_until_the_restart_count() {
        let (dir, program) = installed();
        let first = Script {
            steps: (0..CLAUDE_RESTART_EVERY)
                .map(|n| answers(&json_reply(&format!("turn {n}"))))
                .collect(),
            ..Script::default()
        };
        let second = Script {
            steps: vec![answers(&json_reply("fresh"))],
            ..Script::default()
        };
        let launcher = FakeLauncher::with(vec![first, second]);
        let claude = backend(&dir, &program, &launcher, LONG);
        for n in 0..CLAUDE_RESTART_EVERY {
            let reply = claude
                .clean(cleanup::PROMPT, &request("x", &["Zed"]))
                .unwrap();
            assert_eq!(reply.transcript, format!("turn {n}"));
        }
        assert_eq!(launcher.spawns().len(), 1, "one session for 20 turns");
        assert_eq!(launcher.kills(), 0);
        let reply = claude
            .clean(cleanup::PROMPT, &request("x", &["Zed"]))
            .unwrap();
        assert_eq!(reply.transcript, "fresh");
        assert_eq!(launcher.spawns().len(), 2, "the 21st starts a new one");
        assert_eq!(launcher.kills(), 1, "the old one is killed");
    }

    #[test]
    fn a_glossary_change_restarts_the_session() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![
            Script {
                steps: vec![answers(&json_reply("a")), answers(&json_reply("b"))],
                ..Script::default()
            },
            Script {
                steps: vec![answers(&json_reply("c"))],
                ..Script::default()
            },
        ]);
        let claude = backend(&dir, &program, &launcher, LONG);
        for (text, terms) in [("a", &["Zed"][..]), ("b", &["Zed"][..])] {
            assert_eq!(
                claude
                    .clean(cleanup::PROMPT, &request(text, terms))
                    .unwrap()
                    .transcript,
                text
            );
        }
        assert_eq!(launcher.spawns().len(), 1, "same glossary, same session");
        let reply = claude.clean(cleanup::PROMPT, &request("c", &[])).unwrap();
        assert_eq!(reply.transcript, "c");
        let spawns = launcher.spawns();
        assert_eq!(spawns.len(), 2, "a new glossary, a new session");
        assert!(
            spawns[1]
                .args
                .last()
                .unwrap()
                .ends_with("\n\nGlossary: none"),
            "the new glossary is in its system prompt"
        );
        assert_eq!(launcher.kills(), 1, "the old one is killed");
    }

    #[test]
    fn a_request_without_the_transcript_mark_is_sent_whole() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![Script {
            steps: vec![answers(&json_reply("raw"))],
            ..Script::default()
        }]);
        let claude = backend(&dir, &program, &launcher, LONG);
        let _reply = claude.clean("PROMPT", "just text").unwrap();
        assert_eq!(launcher.written(), [turn("just text")]);
        assert_eq!(
            launcher.spawns()[0].args.last().unwrap(),
            &format!("PROMPT\n\n{CLAUDE_REPLY_FORMAT}\n\nGlossary: none")
        );
    }

    #[test]
    fn a_timeout_kills_the_session_and_the_next_cleanup_starts_another() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![
            Script {
                steps: vec![Step::Silent],
                ..Script::default()
            },
            Script {
                steps: vec![answers(&json_reply("later"))],
                ..Script::default()
            },
        ]);
        let claude = backend(&dir, &program, &launcher, Duration::from_millis(200));
        let started = Instant::now();
        let err = claude
            .clean(cleanup::PROMPT, &request("x", &[]))
            .unwrap_err();
        assert_eq!(err.0, "the claude CLI did not answer in time");
        assert!(started.elapsed() >= Duration::from_millis(200), "waited");
        assert!(started.elapsed() < Duration::from_secs(10), "not forever");
        assert_eq!(launcher.kills(), 1, "killed on timeout");
        assert_eq!(
            claude
                .clean(cleanup::PROMPT, &request("x", &[]))
                .unwrap()
                .transcript,
            "later"
        );
        assert_eq!(launcher.spawns().len(), 2, "restarted");
    }

    #[test]
    fn noise_never_resets_the_timeout() {
        let (dir, program) = installed();
        let noise: Vec<String> = (0..3).map(|n| format!("noise {n}")).collect();
        let launcher = FakeLauncher::with(vec![Script {
            steps: vec![Step::Say(noise)],
            ..Script::default()
        }]);
        let claude = backend(&dir, &program, &launcher, Duration::from_millis(200));
        let err = claude
            .clean(cleanup::PROMPT, &request("x", &[]))
            .unwrap_err();
        assert_eq!(err.0, "the claude CLI did not answer in time");
    }

    #[test]
    fn a_cli_that_exits_mid_turn_fails_it_and_the_next_cleanup_restarts() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![
            Script {
                steps: vec![Step::Exit],
                ..Script::default()
            },
            Script {
                steps: vec![answers(&json_reply("ok"))],
                ..Script::default()
            },
        ]);
        let claude = backend(&dir, &program, &launcher, LONG);
        assert_eq!(
            claude
                .clean(cleanup::PROMPT, &request("x", &[]))
                .unwrap_err()
                .0,
            "the claude CLI stopped before answering"
        );
        assert_eq!(
            claude
                .clean(cleanup::PROMPT, &request("x", &[]))
                .unwrap()
                .transcript,
            "ok"
        );
        assert_eq!(launcher.spawns().len(), 2);
    }

    #[test]
    fn a_session_that_exited_between_turns_is_replaced_without_a_failure() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![
            Script {
                steps: vec![answers(&json_reply("one"))],
                ..Script::default()
            },
            Script {
                steps: vec![answers(&json_reply("two"))],
                ..Script::default()
            },
        ]);
        let claude = backend(&dir, &program, &launcher, LONG);
        let _one = claude.clean(cleanup::PROMPT, &request("x", &[])).unwrap();
        launcher.exit(0);
        // The reader sees the end on its own thread: wait for it to pass it on.
        let deadline = Instant::now().checked_add(LONG).unwrap();
        while !matches!(
            claude
                .state
                .lock()
                .unwrap()
                .session
                .as_ref()
                .map(super::Session::alive),
            Some(false)
        ) {
            assert!(Instant::now() < deadline, "the end never arrived");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            claude
                .clean(cleanup::PROMPT, &request("x", &[]))
                .unwrap()
                .transcript,
            "two"
        );
        assert_eq!(launcher.spawns().len(), 2, "replaced");
    }

    #[test]
    fn an_error_result_fails_the_turn_and_kills_the_session() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![Script {
            steps: vec![Step::Say(vec![
                r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in"}"#
                    .to_string(),
            ])],
            ..Script::default()
        }]);
        let claude = backend(&dir, &program, &launcher, LONG);
        assert_eq!(
            claude
                .clean(cleanup::PROMPT, &request("x", &[]))
                .unwrap_err()
                .0,
            "the claude CLI answered with an error: Not logged in"
        );
        assert_eq!(launcher.kills(), 1);
    }

    #[test]
    fn a_reply_that_is_not_json_fails_but_keeps_the_session() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![Script {
            steps: vec![answers("Sure! Here it is."), answers(&json_reply("fine"))],
            ..Script::default()
        }]);
        let claude = backend(&dir, &program, &launcher, LONG);
        assert_eq!(
            claude
                .clean(cleanup::PROMPT, &request("x", &[]))
                .unwrap_err()
                .0,
            "the reply is not JSON: Sure! Here it is."
        );
        assert_eq!(
            claude
                .clean(cleanup::PROMPT, &request("x", &[]))
                .unwrap()
                .transcript,
            "fine"
        );
        assert_eq!(launcher.spawns().len(), 1, "kept");
        assert_eq!(launcher.kills(), 0);
    }

    #[test]
    fn a_turn_that_cannot_be_written_fails_and_kills_the_session() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![Script {
            broken: true,
            ..Script::default()
        }]);
        let claude = backend(&dir, &program, &launcher, LONG);
        assert_eq!(
            claude
                .clean(cleanup::PROMPT, &request("x", &[]))
                .unwrap_err()
                .0,
            "could not write to the claude CLI: broken pipe"
        );
        assert_eq!(launcher.kills(), 1);
    }

    #[test]
    fn a_missing_cli_fails_with_the_sentence_and_starts_nothing() {
        let (dir, _program) = installed();
        let launcher = FakeLauncher::with(vec![]);
        let claude = backend(&dir, &dir.path().join("nowhere"), &launcher, LONG);
        let err = claude
            .clean(cleanup::PROMPT, &request("x", &[]))
            .unwrap_err();
        assert_eq!(err.0, CLAUDE_MISSING);
        assert_eq!(
            CLAUDE_MISSING,
            "Could not find the claude CLI. Install Claude Code or switch the cleanup backend to Local AI."
        );
        let folder = backend(&dir, dir.path(), &launcher, LONG);
        assert_eq!(
            folder.start().unwrap_err().0,
            CLAUDE_MISSING,
            "a folder is not the CLI"
        );
        assert_eq!(launcher.spawns(), []);
    }

    #[test]
    fn the_lookup_finds_the_cli_on_path_or_reports_it_missing() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![]);
        let bin = program.parent().unwrap().as_os_str().to_owned();
        let found = Claude::with(
            ClaudeSource::Lookup,
            shared(&launcher),
            dir.path().join("work"),
            (Some(bin), Some(dir.path().to_path_buf())),
            LONG,
        );
        found.start().unwrap();
        assert_eq!(launcher.spawns()[0].program, program);
        // A missing CLI under Lookup is not asserted: Homebrew's and
        // /usr/local's may hold a real one on the Mac that runs the tests
        // (the sentence itself is pinned with ClaudeSource::Path).
    }

    #[test]
    fn liveness_skips_what_the_cli_said_between_turns_and_sees_its_end() {
        let (tx, lines) = mpsc::channel();
        let kills = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&kills);
        let session = super::Session {
            stdin: Box::new(io::sink()),
            lines,
            system: String::new(),
            turns: 0,
            kill: Arc::new(move || {
                let _before = counted.fetch_add(1, Ordering::SeqCst);
            }),
        };
        tx.send("late noise".to_string()).unwrap();
        tx.send(r#"{"type":"system"}"#.to_string()).unwrap();
        assert!(session.alive(), "still open");
        assert!(session.alive(), "nothing left to skip");
        drop(tx);
        assert!(!session.alive(), "ended");
        drop(session);
        assert_eq!(
            kills.load(Ordering::SeqCst),
            1,
            "a dropped session is killed"
        );
    }

    #[test]
    fn off_and_no_launcher_are_unavailable() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![]);
        let off = Claude::with(
            ClaudeSource::Off,
            shared(&launcher),
            dir.path().join("work"),
            (None, None),
            LONG,
        );
        assert_eq!(off.clean("P", "x").unwrap_err().0, CLAUDE_UNAVAILABLE);
        assert_eq!(launcher.spawns(), [], "never started");
        let none = Claude::with(
            ClaudeSource::Path(program),
            Arc::new(NoLauncher),
            dir.path().join("work"),
            (None, None),
            LONG,
        );
        assert_eq!(none.clean("P", "x").unwrap_err().0, CLAUDE_UNAVAILABLE);
        assert_eq!(
            CLAUDE_UNAVAILABLE,
            "Cleanup with Claude is not available here. Switch the cleanup backend to Local AI."
        );
    }

    #[test]
    fn a_launch_failure_is_the_error() {
        let (dir, program) = installed();
        let launcher = Arc::new(FakeLauncher {
            refuse: true,
            ..FakeLauncher::default()
        });
        let claude = backend(&dir, &program, &launcher, LONG);
        assert_eq!(claude.clean("P", "x").unwrap_err().0, "no such file");
    }

    #[test]
    fn a_folder_that_cannot_be_made_is_the_error() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![]);
        let claude = Claude::with(
            ClaudeSource::Path(program.clone()),
            shared(&launcher),
            program.join("work"),
            (None, None),
            LONG,
        );
        assert!(claude.start().is_err(), "under a file");
        assert_eq!(launcher.spawns(), []);
        drop(dir);
    }

    #[test]
    fn warming_starts_the_session_once_and_releasing_kills_it() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![
            Script::default(),
            Script {
                steps: vec![answers(&json_reply("x"))],
                ..Script::default()
            },
            Script::default(),
        ]);
        let claude = backend(&dir, &program, &launcher, LONG);
        claude.warm("ignored").unwrap();
        claude.warm("ignored").unwrap();
        assert_eq!(launcher.spawns().len(), 1, "a running session is kept");
        assert_eq!(
            launcher.spawns()[0].args.last().unwrap(),
            &format!(
                "{}\n\n{CLAUDE_REPLY_FORMAT}\n\nGlossary: none",
                cleanup::PROMPT
            ),
            "no glossary before the first cleanup"
        );
        claude.release("ignored").unwrap();
        assert_eq!(launcher.kills(), 1, "released");
        claude.release("ignored").unwrap();
        assert_eq!(launcher.kills(), 1, "once");
        let _reply = claude
            .clean(cleanup::PROMPT, &request("x", &["Zed"]))
            .unwrap();
        assert_eq!(launcher.spawns().len(), 2, "a stopped session is replaced");
        claude.stop();
        claude.warm("ignored").unwrap();
        let spawns = launcher.spawns();
        assert_eq!(spawns.len(), 3);
        assert!(
            spawns[2]
                .args
                .last()
                .unwrap()
                .ends_with("\n\nGlossary:\nZed"),
            "warmed with the last cleanup's glossary"
        );
    }

    #[test]
    fn stop_kills_a_turn_in_flight_without_waiting_for_it() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![Script {
            steps: vec![Step::Silent],
            ..Script::default()
        }]);
        let claude = Arc::new(backend(&dir, &program, &launcher, LONG));
        let asking = Arc::clone(&claude);
        let turn = std::thread::spawn(move || asking.clean("P", "x"));
        let deadline = Instant::now().checked_add(LONG).unwrap();
        while launcher.written().is_empty() {
            assert!(Instant::now() < deadline, "the turn never started");
            std::thread::sleep(Duration::from_millis(5));
        }
        let started = Instant::now();
        claude.stop();
        assert_eq!(
            turn.join().unwrap().unwrap_err().0,
            "the claude CLI stopped before answering"
        );
        assert!(started.elapsed() < Duration::from_secs(10), "at once");
        assert_eq!(launcher.kills(), 1);
    }

    #[test]
    fn notes_are_one_turn_under_their_own_prompt_and_answer_the_text() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![
            Script {
                steps: vec![answers("## Summary\nWe met.")],
                ..Script::default()
            },
            Script {
                steps: vec![answers(&json_reply("cleaned"))],
                ..Script::default()
            },
        ]);
        let claude = backend(&dir, &program, &launcher, LONG);
        assert_eq!(
            claude.notes("NOTES PROMPT", "You: hi").unwrap(),
            "## Summary\nWe met.",
            "the text as it is"
        );
        assert_eq!(
            launcher.spawns()[0].args,
            claude_args("NOTES PROMPT"),
            "the whole system prompt"
        );
        assert_eq!(launcher.written(), [turn("You: hi")], "the transcript");
        let reply = claude.clean(cleanup::PROMPT, &request("x", &[])).unwrap();
        assert_eq!(reply.transcript, "cleaned", "a cleanup afterwards");
        assert_eq!(launcher.spawns().len(), 2, "starts its own session");
        assert_eq!(launcher.kills(), 1, "the notes session is killed");
    }

    #[test]
    fn notes_wait_longer_than_a_cleanup() {
        let (dir, program) = installed();
        let late = Step::Late(Duration::from_millis(400), vec![result("## Summary\nlate")]);
        let launcher = FakeLauncher::with(vec![Script {
            steps: vec![late],
            ..Script::default()
        }]);
        let claude = backend(&dir, &program, &launcher, Duration::from_millis(100));
        assert_eq!(
            claude.notes("P", "x").unwrap(),
            "## Summary\nlate",
            "waited past the cleanup timeout"
        );
    }

    #[test]
    fn failed_notes_drop_the_session() {
        let (dir, program) = installed();
        let launcher = FakeLauncher::with(vec![
            Script {
                steps: vec![
                    Step::Say(vec![
                        r#"{"type":"result","subtype":"success","is_error":true,"result":"overloaded"}"#
                            .to_string(),
                    ]),
                    answers("kept"),
                ],
                ..Script::default()
            },
            Script {
                steps: vec![answers("again")],
                ..Script::default()
            },
        ]);
        let claude = backend(&dir, &program, &launcher, LONG);
        assert!(claude.notes("P", "x").is_err(), "failed");
        assert_eq!(launcher.kills(), 1, "the live session is killed");
        assert_eq!(claude.notes("P", "x").unwrap(), "again", "a fresh session");
        assert_eq!(launcher.spawns().len(), 2, "restarted");
    }
}
