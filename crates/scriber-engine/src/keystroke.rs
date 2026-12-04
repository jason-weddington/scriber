//! The real paste keystroke. Posting ⌘V into another app is a real effect on
//! the Mac the gate runs on (and needs the Accessibility permission), so no
//! test calls this; tests give [`crate::Adapters::paster`] a stand-in.

use scriber_core::ports::PortError;

use crate::paste::Paster;

/// Posts ⌘V through Quartz events (`CGEventPost`), checks and asks for the
/// permission with `CGPreflightPostEventAccess` / `CGRequestPostEventAccess`
/// (no Automation prompt, no `osascript`), and asks `NSRunningApplication`
/// whether Scriber is the active app. Elsewhere than macOS it is never
/// allowed and never pastes.
pub struct SystemPaster;

/// `kVK_ANSI_V`: the V key's virtual key code on every Mac layout's
/// physical position.
#[cfg(target_os = "macos")]
const KEY_V: u16 = 9;

#[cfg(target_os = "macos")]
impl Paster for SystemPaster {
    fn allowed(&self) -> bool {
        objc2_core_graphics::CGPreflightPostEventAccess()
    }

    fn request(&self) -> bool {
        objc2_core_graphics::CGRequestPostEventAccess()
    }

    fn scriber_frontmost(&self) -> bool {
        objc2_app_kit::NSRunningApplication::currentApplication().isActive()
    }

    fn paste(&self) -> Result<(), PortError> {
        use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventTapLocation};
        for down in [true, false] {
            let event = CGEvent::new_keyboard_event(None, KEY_V, down)
                .ok_or_else(|| PortError("could not make the keystroke".to_string()))?;
            CGEvent::set_flags(Some(&event), CGEventFlags::MaskCommand);
            CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
impl Paster for SystemPaster {
    fn allowed(&self) -> bool {
        false
    }

    fn request(&self) -> bool {
        false
    }

    fn scriber_frontmost(&self) -> bool {
        false
    }

    fn paste(&self) -> Result<(), PortError> {
        Err(PortError("pasting needs macOS".to_string()))
    }
}
