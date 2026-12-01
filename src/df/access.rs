//! Full Disk Access. Some app folders, like ~/Library/Containers, can only be
//! read with it, and reading them without it makes macOS ask.

use std::fs;
use std::path::Path;

/// Whether the terminal has Full Disk Access. Safari's and Mail's folders
/// are readable only with it, and reading them never prompts.
pub fn full_disk(home: &Path) -> bool {
    ["Library/Safari", "Library/Mail"]
        .iter()
        .any(|dir| fs::read_dir(home.join(dir)).is_ok())
        || fs::File::open("/Library/Application Support/com.apple.TCC/TCC.db").is_ok()
}
