//! The few AppKit calls the Disk place needs: which app a bundle is, whether
//! one is installed, and whether it is running. AppKit is loaded the first
//! time, so browsing never pays for it.

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::thumb::objc::{self, Pool, msg};

fn appkit() -> bool {
    !objc::dlopen(c"/System/Library/Frameworks/AppKit.framework/AppKit").is_null()
}

/// The bundle ID in an app's Info.plist.
pub fn bundle_id(app: &Path) -> Option<String> {
    let path = CString::new(app.as_os_str().as_bytes()).ok()?;
    if !appkit() {
        return None;
    }
    let _pool = Pool::new();
    // SAFETY: AppKit (and with it Foundation) is loaded, and each message
    // matches the method's signature.
    unsafe {
        let bundle =
            msg!(objc::class(c"NSBundle"), c"bundleWithPath:", objc::nsstring(&path) => Id; Id);
        if bundle.is_null() {
            return None;
        }
        objc::string(msg!(bundle, c"bundleIdentifier"; Id))
    }
}

/// Where Launch Services finds the app with bundle ID `id`. It can still
/// remember an app that was deleted, so the caller checks the path exists.
pub fn app_path(id: &str) -> Option<PathBuf> {
    let id = CString::new(id).ok()?;
    if !appkit() {
        return None;
    }
    let _pool = Pool::new();
    // SAFETY: as in `bundle_id`.
    unsafe {
        let workspace = msg!(objc::class(c"NSWorkspace"), c"sharedWorkspace"; Id);
        let url = msg!(workspace, c"URLForApplicationWithBundleIdentifier:", objc::nsstring(&id) => Id; Id);
        if url.is_null() {
            return None;
        }
        objc::string(msg!(url, c"path"; Id)).map(PathBuf::from)
    }
}

/// Whether an app with bundle ID `id` is running.
pub fn running(id: &str) -> bool {
    let Ok(id) = CString::new(id) else {
        return false;
    };
    if !appkit() {
        return false;
    }
    let _pool = Pool::new();
    // SAFETY: as in `bundle_id`.
    unsafe {
        let apps = msg!(objc::class(c"NSRunningApplication"),
            c"runningApplicationsWithBundleIdentifier:", objc::nsstring(&id) => Id; Id);
        !apps.is_null() && msg!(apps, c"count"; usize) > 0
    }
}
