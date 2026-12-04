//! The user's Trash. Moving a folder there is a real effect on the Mac the
//! gate runs on, so no test calls this; tests give [`crate::DataDir`] a
//! stand-in through [`crate::DataDir::with_trash`].

use std::path::Path;

use scriber_core::ports::{PortError, fail};

/// Moves the folder at `path` to the user's Trash, as [`crate::DataDir::new`]
/// does (and [`crate::Adapters::trash`] for [`crate::Engine::open`]). On macOS this goes
/// through `NSFileManager`, which needs no Automation permission for Finder
/// (the Trash's Put Back is the cost).
///
/// # Errors
///
/// The folder cannot be moved.
pub fn to_trash(path: &Path) -> Result<(), PortError> {
    #[cfg(target_os = "macos")]
    {
        use trash::macos::{DeleteMethod, TrashContextExtMacos as _};
        let mut context = trash::TrashContext::default();
        context.set_delete_method(DeleteMethod::NsFileManager);
        context.delete(path).map_err(fail)
    }
    #[cfg(not(target_os = "macos"))]
    {
        trash::delete(path).map_err(fail)
    }
}
