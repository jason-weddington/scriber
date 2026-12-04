//! Where the server keeps its own session, where it reads the desktop app's
//! library and model, and the engine configuration that follows from both.

use std::path::{Path, PathBuf};

use scriber_core::store;
use scriber_engine::{ClaudeSource, EngineConfig, ModelSource};

/// The desktop app's bundle identifier: its data folder's name.
pub(crate) const APP_ID: &str = "com.jasonweddington.scriber";

/// This server's own data folder's name, beside the app's. Its engine keeps
/// its session here, never in the app's folder, so two engines never share a
/// session store.
pub(crate) const MCP_ID: &str = "com.jasonweddington.scriber-mcp";

/// The two data folders the server knows about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Paths {
    /// The desktop app's data folder: its library and speech model, which
    /// this server only reads.
    pub(crate) app: PathBuf,
    /// This server's own data folder: its dictation session and settings.
    pub(crate) own: PathBuf,
}

impl Paths {
    /// Both folders under `home`'s `Library/Application Support`.
    pub(crate) fn under_home(home: &Path) -> Self {
        let support = home.join("Library").join("Application Support");
        Self {
            app: support.join(APP_ID),
            own: support.join(MCP_ID),
        }
    }

    /// The desktop app's speech model file, which may not exist.
    pub(crate) fn app_model(&self) -> PathBuf {
        self.app.join(store::MODEL)
    }

    /// The engine for `dictate`: this server's own data folder, the app's
    /// model when it is on disk (else the default download into the own
    /// folder), no library summaries, and the `claude` CLI never started.
    /// [`EngineConfig::new`] already leaves out the clipboard and the library.
    pub(crate) fn engine_config(&self) -> EngineConfig {
        let model = self.app_model();
        let source = if model.is_file() {
            ModelSource::Local(model)
        } else {
            ModelSource::default()
        };
        EngineConfig {
            model: source,
            library_summaries: false,
            claude: ClaudeSource::Off,
            ..EngineConfig::new(self.own.clone())
        }
    }
}
