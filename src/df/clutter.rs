//! Developer clutter: caches, build output, agent worktrees, simulators and
//! old backups, found from the scanned tree and cleared on request.

use std::ffi::OsString;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use rayon::prelude::*;

mod apps;
mod dev;
mod leftovers;
mod personal;
mod sites;

use crate::df::history;
use crate::df::tree::{self, Index};
use crate::df::{self, Category, Progress};

/// Smaller finds are not worth a chip.
const MIN_BYTES: u64 = 50_000_000;
const MIN_DEV_BYTES: u64 = 5_000_000;
/// A worktree touched more recently than this may be in use by an agent.
const RECENT: Duration = Duration::from_secs(2 * 24 * 3600);

pub struct Item {
    pub name: String,
    /// Shown on hover: what it is, or what is kept.
    pub detail: String,
    pub category: Category,
    pub pick: Pick,
    left: AtomicU64,
    how: How,
    /// The app whose cache this is, which must be closed for it to clear.
    app: Option<&'static OpenApp>,
}

/// How safe an item is to clear, which decides where it shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pick {
    /// A tool's own download or build cache, fetched or rebuilt without
    /// asking. Cleared together from the developer caches row.
    Dev,
    /// In the treemap, selected when first shown.
    On,
    /// In the treemap, unselected: may hold your own work, or needs you to
    /// reinstall something by hand.
    Off,
}

enum How {
    /// Empty these folders, keeping the folders. Skips the listed children.
    Contents(Vec<(PathBuf, u64)>, Vec<PathBuf>),
    /// Files in these folders not changed for this long, and what they come
    /// to. Skips the listed children.
    Old(Vec<(PathBuf, Duration, u64)>, Vec<PathBuf>),
    /// Delete these folders or files outright.
    Paths(Vec<(PathBuf, u64)>),
    /// Per app data folder, caches to delete unless the app is running.
    Unlocked(Vec<(PathBuf, Vec<(PathBuf, u64)>)>),
    /// Git worktrees, removed with `git worktree remove`.
    Worktrees(Vec<(PathBuf, u64)>),
    /// Simulator device folders, deleted with `simctl`.
    Simulators(Vec<(PathBuf, u64)>),
    /// Android virtual devices: the .avd folder and its .ini.
    Emulators(Vec<(PathBuf, u64)>),
    /// A command for the program at this path (Docker, Homebrew) that frees
    /// about this many bytes.
    Run(PathBuf, &'static [&'static str], u64),
    /// A package manager's download cache outside home, emptied by the
    /// package manager itself through `pkexec`, which asks for the password.
    /// What is freed is measured again afterwards.
    System(&'static [&'static str], Vec<PathBuf>),
    /// A tool that clears its own data, like `uv cache prune`: the program,
    /// its arguments, and the folders measured before and after to see what
    /// it freed.
    Tool(PathBuf, Vec<OsString>, Vec<PathBuf>),
    /// Lines that each go their own way, picked one by one.
    Each(Vec<Step>),
    /// Time Machine snapshots on this Mac by date, each deleted by tmutil.
    /// Counted, not sized: macOS can't say what one holds.
    Snapshots(Vec<String>),
}

/// One line of [`How::Each`]: a command run for it, or with none, its paths
/// deleted like any other.
struct Step {
    /// The line's name, like a site or a device. Unique within the item.
    what: String,
    paths: Vec<PathBuf>,
    bytes: u64,
    /// The program and its arguments. Empty: `paths` are deleted. Either
    /// way, what the paths shrink by is what was freed.
    run: Vec<OsString>,
    /// What happens to it, for the confirmation.
    how: String,
}

impl Item {
    /// What it still holds: bytes, or for a counted item, how many.
    pub fn left(&self) -> u64 {
        self.left.load(Relaxed)
    }

    /// Holds things whose size isn't known, so it shows a count instead
    /// and adds nothing to totals.
    pub fn counted(&self) -> bool {
        matches!(self.how, How::Snapshots(_))
    }

    /// What it holds in bytes, for totals.
    pub fn bytes(&self) -> u64 {
        if self.counted() { 0 } else { self.left() }
    }

    /// What it holds, as shown.
    pub fn size(&self) -> String {
        match self.left() {
            _ if !self.counted() => crate::fmt::size(self.left()),
            1 => "1 snapshot".into(),
            n => format!("{n} snapshots"),
        }
    }

    /// Exactly what clearing this item touches, for the confirmation,
    /// largest first. A long tail of small lines shares one.
    pub fn targets(&self) -> Vec<Target> {
        let mut targets = self.how_targets();
        if let Some(app) = self.app {
            for t in &mut targets {
                t.how = format!("{}, unless {} is open", t.how, app.name);
            }
        }
        targets.sort_by_key(|t| std::cmp::Reverse(t.bytes));
        if targets.len() <= 8 || self.counted() {
            return targets;
        }
        let Some(small) = targets.iter().position(|t| t.bytes < SMALL) else {
            return targets;
        };
        let rest = targets.split_off(small);
        let first = &rest[0];
        // A plain name, like a chat's, has no folder to share.
        let parent = Path::new(&first.what)
            .parent()
            .filter(|p| !p.as_os_str().is_empty());
        let shared = parent.filter(|p| rest.iter().all(|t| Path::new(&t.what).starts_with(p)));
        targets.push(Target {
            what: match shared {
                Some(parent) => format!("{} more in {}", rest.len(), parent.display()),
                None => format!("{} more", rest.len()),
            },
            how: if rest.iter().all(|t| t.how == first.how) {
                format!("Each under 10 MB. {}", first.how)
            } else {
                "Each under 10 MB".into()
            },
            bytes: rest.iter().map(|t| t.bytes).sum(),
            paths: rest.into_iter().flat_map(|t| t.paths).collect(),
        });
        targets
    }

    fn how_targets(&self) -> Vec<Target> {
        let one = |what: String, how: String, bytes: u64, paths: Vec<PathBuf>| Target {
            what,
            how,
            bytes,
            paths,
        };
        let each = |list: &[(PathBuf, u64)], how: &str| {
            list.iter()
                .map(|(p, b)| one(p.display().to_string(), how.into(), *b, vec![p.clone()]))
                .collect()
        };
        match &self.how {
            How::Contents(dirs, skip) => dirs
                .iter()
                .filter(|(d, _)| d.is_dir())
                .map(|(d, b)| {
                    let kept = skip.iter().filter(|s| s.starts_with(d)).count();
                    let how = match kept {
                        0 => "Everything inside".into(),
                        1 => "Everything inside but 1 that must stay".into(),
                        n => format!("Everything inside but {n} that must stay"),
                    };
                    one(d.display().to_string(), how, *b, vec![d.clone()])
                })
                .collect(),
            How::Old(dirs, _) => dirs
                .iter()
                .filter(|(d, _, _)| d.is_dir())
                .map(|(d, age, b)| {
                    let how = format!("Files unused for {} days", age.as_secs() / 86_400);
                    one(d.display().to_string(), how, *b, vec![d.clone()])
                })
                .collect(),
            How::Paths(list) => each(list, "Deleted"),
            How::Unlocked(apps) => apps
                .iter()
                .map(|(dir, leaves)| {
                    let names: Vec<String> = leaves
                        .iter()
                        .filter_map(|(p, _)| p.strip_prefix(dir).ok())
                        .map(|p| p.display().to_string())
                        .collect();
                    one(
                        dir.display().to_string(),
                        format!("{}, unless the app is open", names.join(", ")),
                        leaves.iter().map(|(_, b)| b).sum(),
                        leaves.iter().map(|(p, _)| p.clone()).collect(),
                    )
                })
                .collect(),
            How::Worktrees(list) => each(list, "Removed with git worktree remove"),
            How::Simulators(list) => each(list, "Deleted with simctl unless running"),
            How::Emulators(list) => each(list, "Deleted with its .ini unless running"),
            How::Run(program, args, bytes) => vec![one(
                format!(
                    "{} {}",
                    program.file_name().unwrap_or_default().to_string_lossy(),
                    args.join(" ")
                ),
                format!("Runs {}", program.display()),
                *bytes,
                Vec::new(),
            )],
            How::System(command, dirs) => vec![one(
                format!("pkexec {}", command.join(" ")),
                format!(
                    "Empties {}, asks for your password",
                    dirs.iter()
                        .map(|d| d.display().to_string())
                        .collect::<Vec<_>>()
                        .join(" and ")
                ),
                self.left(),
                Vec::new(),
            )],
            How::Tool(program, args, _) => vec![one(
                command_line(program, args),
                format!("Runs {}", program.display()),
                self.left(),
                Vec::new(),
            )],
            How::Each(steps) => steps
                .iter()
                .map(|s| one(s.what.clone(), s.how.clone(), s.bytes, s.paths.clone()))
                .collect(),
            How::Snapshots(dates) => dates
                .iter()
                .map(|d| {
                    let what = format!("Snapshot of {}", snapshot_date(d));
                    // The date stands in for a path, for leaving it out.
                    one(what, "Deleted with tmutil".into(), 0, vec![d.into()])
                })
                .collect(),
        }
    }
}

/// A command as you'd type it, like `uv cache prune`.
fn command_line(program: &Path, args: &[OsString]) -> String {
    let name = program.file_name().unwrap_or_default().to_string_lossy();
    let args: Vec<_> = args.iter().map(|a| a.to_string_lossy()).collect();
    format!("{name} {}", args.join(" "))
}

/// Folders smaller than this share a line in the confirmation.
const SMALL: u64 = 10_000_000;

/// One line of the confirmation: a path or command, and what happens to it.
pub struct Target {
    pub what: String,
    pub how: String,
    /// What it frees, as of the scan.
    pub bytes: u64,
    /// What clearing leaves alone when this line is unticked. Empty for a
    /// command, which runs whole or not at all.
    pub paths: Vec<PathBuf>,
}

struct Spec {
    name: &'static str,
    detail: &'static str,
    /// Relative to home.
    paths: &'static [&'static str],
    pick: Pick,
}

const fn spec(
    name: &'static str,
    detail: &'static str,
    paths: &'static [&'static str],
    pick: Pick,
) -> Spec {
    Spec {
        name,
        detail,
        paths,
        pick,
    }
}

/// What must stay inside a spec's folder, by the start of its name: what
/// `pnpm dlx` runs from, and the completions open shells load.
const KEEP_INSIDE: &[(&str, &str)] = &[
    ("Library/Caches/pnpm", "dlx"),
    (".cache/pnpm", "dlx"),
    ("AppData/Local/pnpm-cache", "dlx"),
    (".oh-my-zsh/cache", "completions"),
];

/// The entries of the spec folder `path` (relative to home) that must stay.
fn kept_inside(home: &Path, path: &str) -> Vec<PathBuf> {
    KEEP_INSIDE
        .iter()
        .filter(|(dir, _)| *dir == path)
        .flat_map(|&(dir, start)| {
            fs::read_dir(df::join(home, dir))
                .into_iter()
                .flatten()
                .flatten()
                .filter(move |e| e.file_name().to_string_lossy().starts_with(start))
                .map(|e| e.path())
        })
        .collect()
}

const AGAIN: &str = "Downloaded again when needed.";
const REBUILT: &str = "Rebuilt on the next build.";

/// Folders whose contents can go, in no particular order. Paths for every
/// system are listed together; the ones that aren't there are skipped.
const CACHES: &[Spec] = &[
    spec(
        "Xcode build data",
        REBUILT,
        &[
            "Library/Developer/Xcode/DerivedData",
            "Library/Developer/Xcode/Products",
            "Library/Developer/Xcode/UserData/IB Support",
        ],
        Pick::Dev,
    ),
    spec(
        "Xcode caches",
        AGAIN,
        &["Library/Caches/com.apple.dt.Xcode"],
        Pick::Dev,
    ),
    spec(
        "Simulator caches",
        REBUILT,
        &["Library/Developer/CoreSimulator/Caches"],
        Pick::Dev,
    ),
    spec(
        "Device support",
        "Debug symbols for connected iPhones. Copied again on the next connect.",
        &[
            "Library/Developer/Xcode/iOS DeviceSupport",
            "Library/Developer/Xcode/watchOS DeviceSupport",
            "Library/Developer/Xcode/tvOS DeviceSupport",
            "Library/Developer/Xcode/visionOS DeviceSupport",
        ],
        Pick::Off,
    ),
    spec(
        "Xcode archives",
        "Builds you archived for release.",
        &["Library/Developer/Xcode/Archives"],
        Pick::Off,
    ),
    spec(
        "Gradle",
        AGAIN,
        &[".gradle/caches", ".gradle/wrapper/dists"],
        Pick::Dev,
    ),
    spec(
        "pnpm store",
        AGAIN,
        &[
            "Library/pnpm/store",
            ".local/share/pnpm/store",
            "Library/Caches/pnpm",
            ".cache/pnpm",
            "AppData/Local/pnpm/store",
            "AppData/Local/pnpm-cache",
        ],
        Pick::Dev,
    ),
    spec(
        "bun cache",
        AGAIN,
        &[".bun/install/cache", "Library/Caches/bun"],
        Pick::Dev,
    ),
    spec(
        "npm cache",
        AGAIN,
        // Not ~/.npm/_npx: running npx commands load their packages from it.
        &[
            ".npm/_cacache",
            ".npm/_logs",
            ".npm/_prebuilds",
            "AppData/Local/npm-cache/_cacache",
            "AppData/Local/npm-cache/_logs",
            "AppData/Local/npm-cache/_prebuilds",
        ],
        Pick::Dev,
    ),
    spec(
        "Yarn cache",
        AGAIN,
        &[
            "Library/Caches/Yarn",
            ".cache/yarn",
            "AppData/Local/Yarn/Cache",
            "AppData/Local/Yarn/Berry/cache",
        ],
        Pick::Dev,
    ),
    spec(
        "Go modules",
        AGAIN,
        &[
            "go/pkg/mod",
            "Library/Caches/go-build",
            ".cache/go-build",
            "Library/Caches/golangci-lint",
            ".cache/golangci-lint",
            "AppData/Local/go-build",
            "AppData/Local/golangci-lint",
        ],
        Pick::Dev,
    ),
    spec(
        "Cargo downloads",
        AGAIN,
        &[
            ".cargo/registry/cache",
            ".cargo/registry/src",
            ".cargo/git/checkouts",
            ".rustup/downloads",
            ".rustup/tmp",
        ],
        Pick::Dev,
    ),
    spec(
        "pip cache",
        AGAIN,
        &[
            "Library/Caches/pip",
            ".cache/pip",
            "AppData/Local/pip/Cache",
        ],
        Pick::Dev,
    ),
    spec(
        "Homebrew downloads",
        AGAIN,
        // The rest holds the lists Homebrew's shell completion reads.
        &[
            "Library/Caches/Homebrew/downloads",
            "Library/Caches/Homebrew/Cask",
            ".cache/Homebrew/downloads",
            ".cache/Homebrew/Cask",
        ],
        Pick::Dev,
    ),
    spec("CocoaPods", AGAIN, &["Library/Caches/CocoaPods"], Pick::Dev),
    spec(
        "Playwright browsers",
        "Reinstalled with playwright install.",
        &[
            "Library/Caches/ms-playwright",
            ".cache/ms-playwright",
            "AppData/Local/ms-playwright",
        ],
        Pick::Off,
    ),
    spec(
        "Chrome cache",
        AGAIN,
        &[
            "Library/Caches/Google/Chrome",
            ".cache/google-chrome",
            ".cache/chromium",
        ],
        Pick::On,
    ),
    spec(
        "Arc cache",
        AGAIN,
        &["Library/Caches/company.thebrowser.Browser"],
        Pick::On,
    ),
    spec(
        "Brave cache",
        AGAIN,
        &["Library/Caches/BraveSoftware", ".cache/BraveSoftware"],
        Pick::On,
    ),
    spec(
        "Firefox cache",
        AGAIN,
        // On Windows a profile's caches have a folder of their own.
        &[
            "Library/Caches/Firefox",
            ".cache/mozilla",
            "AppData/Local/Mozilla/Firefox/Profiles",
        ],
        Pick::On,
    ),
    spec(
        "Safari cache",
        AGAIN,
        &["Library/Caches/com.apple.Safari"],
        Pick::On,
    ),
    spec(
        "Maven",
        "Downloaded again when needed. Holds what you installed locally too.",
        &[".m2/repository"],
        Pick::Off,
    ),
    spec(
        "Deno cache",
        "Also holds what sites saved with Deno. Downloaded again when needed.",
        &["Library/Caches/deno", ".cache/deno", "AppData/Local/deno"],
        Pick::Off,
    ),
    spec(
        "Composer cache",
        AGAIN,
        &[
            "Library/Caches/composer",
            ".cache/composer",
            ".composer/cache",
            "AppData/Local/Composer",
        ],
        Pick::Dev,
    ),
    spec(
        "Dart and Flutter packages",
        AGAIN,
        &[
            ".pub-cache/hosted",
            ".pub-cache/git",
            "AppData/Local/Pub/Cache/hosted",
            "AppData/Local/Pub/Cache/git",
        ],
        Pick::Off,
    ),
    spec("Bazel cache", REBUILT, &[".cache/bazel"], Pick::Dev),
    spec(
        "Compiler caches",
        "ccache and sccache. Rebuilt on the next build.",
        &[
            ".ccache",
            ".cache/ccache",
            "Library/Caches/ccache",
            ".cache/sccache",
            "Library/Caches/Mozilla.sccache",
            "AppData/Local/ccache",
            "AppData/Local/Mozilla/sccache",
        ],
        Pick::Dev,
    ),
    spec(
        "node-gyp headers",
        AGAIN,
        &[
            ".cache/node-gyp",
            "Library/Caches/node-gyp",
            ".node-gyp",
            "AppData/Local/node-gyp/Cache",
        ],
        Pick::Dev,
    ),
    spec(
        "Test browsers",
        "Cypress and Puppeteer. Tests fail until you install them again.",
        &[
            ".cache/Cypress",
            "Library/Caches/Cypress",
            ".cache/puppeteer",
            "AppData/Local/Cypress/Cache",
        ],
        Pick::Off,
    ),
    spec(
        "Electron downloads",
        AGAIN,
        &[
            ".cache/electron",
            "Library/Caches/electron",
            ".cache/electron-builder",
            "Library/Caches/electron-builder",
            "AppData/Local/electron/Cache",
            "AppData/Local/electron-builder/Cache",
        ],
        Pick::Dev,
    ),
    spec("pre-commit hooks", AGAIN, &[".cache/pre-commit"], Pick::Dev),
    spec(
        "JetBrains caches",
        "Indexes and caches. Rebuilt when you open a project.",
        &[".cache/JetBrains", "Library/Caches/JetBrains"],
        Pick::Dev,
    ),
    spec(
        "VS Code caches",
        AGAIN,
        &[
            "Library/Application Support/Code/CachedData",
            "Library/Application Support/Code/CachedExtensionVSIXs",
            ".config/Code/CachedData",
            ".config/Code/CachedExtensionVSIXs",
            "AppData/Roaming/Code/CachedData",
            "AppData/Roaming/Code/CachedExtensionVSIXs",
        ],
        Pick::Dev,
    ),
    spec(
        "Zed downloads",
        "Language servers and Node.js Zed installed. Downloaded again when needed.",
        &[
            ".local/share/zed/languages",
            ".local/share/zed/node",
            ".local/share/zed/copilot",
            "Library/Application Support/Zed/languages",
            "Library/Application Support/Zed/node",
            "Library/Application Support/Zed/copilot",
            "AppData/Local/Zed/languages",
            "AppData/Local/Zed/node",
            "AppData/Local/Zed/copilot",
        ],
        Pick::Dev,
    ),
    spec(
        "Neovim plugins",
        "Plugins and tools lazy.nvim and Mason installed. Installed again when Neovim starts.",
        &[
            ".local/share/nvim/lazy",
            ".local/share/nvim/mason",
            "AppData/Local/nvim-data/lazy",
            "AppData/Local/nvim-data/mason",
        ],
        Pick::Off,
    ),
    spec(
        "AUR builds",
        "Packages yay and paru built. Built again on the next update.",
        &[".cache/yay", ".cache/paru"],
        Pick::Dev,
    ),
    spec(
        "Poetry cache",
        AGAIN,
        &[
            "Library/Caches/pypoetry/cache",
            "Library/Caches/pypoetry/artifacts",
            ".cache/pypoetry/cache",
            ".cache/pypoetry/artifacts",
            "AppData/Local/pypoetry/Cache/cache",
            "AppData/Local/pypoetry/Cache/artifacts",
        ],
        Pick::Dev,
    ),
    spec(
        "TypeScript types",
        "Types your editor downloaded. Downloaded again when needed.",
        &[
            "Library/Caches/typescript",
            ".cache/typescript",
            "AppData/Local/Microsoft/TypeScript",
        ],
        Pick::Dev,
    ),
    spec(
        "Zig cache",
        REBUILT,
        &["Library/Caches/zig", ".cache/zig", "AppData/Local/zig"],
        Pick::Dev,
    ),
    spec(
        "Turborepo cache",
        REBUILT,
        &[
            "Library/Caches/turbo",
            ".cache/turbo",
            "AppData/Local/turbo",
        ],
        Pick::Dev,
    ),
    spec("NuGet packages", AGAIN, &[".nuget/packages"], Pick::Off),
    spec(
        "NuGet cache",
        AGAIN,
        &[
            "AppData/Local/NuGet/v3-cache",
            "AppData/Local/NuGet/http-cache",
            "AppData/Local/NuGet/plugins-cache",
        ],
        Pick::Dev,
    ),
    spec(
        "Haskell packages",
        "Cabal and Stack downloads. Downloaded again when needed.",
        &[
            ".cabal/packages",
            ".stack/pantry",
            "AppData/Roaming/cabal/packages",
            "AppData/Roaming/stack/pantry",
        ],
        Pick::Off,
    ),
    spec(
        "Ruby gem cache",
        AGAIN,
        &[".bundle/cache", ".gem/cache", ".gem/specs"],
        Pick::Dev,
    ),
    spec(
        "Scala and Coursier",
        AGAIN,
        &[
            "Library/Caches/Coursier",
            ".cache/coursier",
            "AppData/Local/Coursier/Cache",
        ],
        Pick::Dev,
    ),
    spec(
        "Terraform plugins",
        AGAIN,
        &[".terraform.d/plugin-cache"],
        Pick::Dev,
    ),
    spec(
        "Swift packages",
        "Swift Package Manager and Carthage. Downloaded again when needed.",
        &[
            "Library/Caches/org.swift.swiftpm",
            "Library/Caches/org.carthage.CarthageKit",
        ],
        Pick::Dev,
    ),
    spec(
        "Xcode previews",
        REBUILT,
        &["Library/Developer/Xcode/UserData/Previews"],
        Pick::Dev,
    ),
    spec(
        "Android build cache",
        REBUILT,
        &[".android/cache", ".android/build-cache"],
        Pick::Dev,
    ),
    spec(
        "Kotlin Native",
        AGAIN,
        &[".konan/cache", ".konan/dependencies"],
        Pick::Dev,
    ),
    spec(
        "vcpkg cache",
        REBUILT,
        &[
            ".cache/vcpkg/archives",
            "Library/Caches/vcpkg",
            "AppData/Local/vcpkg/archives",
        ],
        Pick::Dev,
    ),
    spec(
        "Lint and bundler caches",
        "ESLint, Prettier, mypy, Ruff, Vite, webpack, Prisma and Terraform. Rebuilt when needed.",
        &[
            ".cache/eslint",
            ".cache/prettier",
            ".cache/mypy",
            ".cache/ruff",
            ".cache/vite",
            ".cache/webpack",
            ".cache/prisma",
            ".cache/terraform",
        ],
        Pick::Dev,
    ),
    spec(
        "Corepack downloads",
        AGAIN,
        &[
            ".cache/node/corepack",
            "Library/Caches/node/corepack",
            "AppData/Local/node/corepack",
        ],
        Pick::Dev,
    ),
    spec(
        "Version manager downloads",
        "pyenv, rbenv, opam and Hex downloads. Downloaded again when needed.",
        &[
            ".pyenv/cache",
            ".rbenv/cache",
            ".opam/download-cache",
            ".hex/cache",
        ],
        Pick::Dev,
    ),
    // Not ~/.aws/cli/cache or the rest of ~/.kube/cache: they hold sign-ins
    // and tokens, and clearing them signs you out.
    spec(
        "CLI caches",
        "Kubernetes, Docker Buildx and Oh My Zsh. Rebuilt when needed.",
        &[
            ".kube/cache/discovery",
            ".kube/cache/http",
            ".docker/buildx/cache",
            ".oh-my-zsh/cache",
        ],
        Pick::Dev,
    ),
    spec(
        "Expo caches",
        AGAIN,
        &[
            ".expo/expo-go",
            ".expo/android-apk-cache",
            ".expo/ios-simulator-app-cache",
            ".expo/native-modules-cache",
            ".expo/schema-cache",
            ".expo/template-cache",
            ".expo/versions-cache",
        ],
        Pick::Dev,
    ),
    spec(
        "PyTorch models",
        "Models you downloaded.",
        &[".cache/torch"],
        Pick::Off,
    ),
    spec(
        "Hugging Face models",
        "Models you downloaded.",
        &[".cache/huggingface/hub"],
        Pick::Off,
    ),
    spec(
        "Ollama models",
        "Models you downloaded.",
        &[".ollama/models"],
        Pick::Off,
    ),
    spec(
        "LM Studio models",
        "Models you downloaded.",
        &[".lmstudio/models"],
        Pick::Off,
    ),
    // What graphics drivers compiled for games and apps. Windows only:
    // elsewhere they are in the cache folder with the rest.
    spec(
        "Shader caches",
        "What your graphics driver compiled for games and apps. Rebuilt when needed, so a game may stutter at first.",
        &[
            "AppData/Local/D3DSCache",
            "AppData/Local/NVIDIA/DXCache",
            "AppData/Local/NVIDIA/GLCache",
            "AppData/Local/AMD/DxCache",
            "AppData/Local/AMD/DxcCache",
            "AppData/Local/AMD/VkCache",
            "AppData/Local/AMD/GLCache",
            "AppData/Local/Intel/ShaderCache",
        ],
        Pick::On,
    ),
    spec(
        "Trash",
        "Things you already deleted.",
        &[
            ".Trash",
            ".local/share/Trash/files",
            ".local/share/Trash/info",
        ],
        Pick::On,
    ),
];

/// uv's cache on Windows. Elsewhere it is in ~/.cache.
const UV_WINDOWS: &str = "AppData/Local/uv/cache";

/// The folders in AppData that items here clear, for the scan to cover on
/// Windows: tools' own caches count as Developer, the rest as Caches.
pub(crate) fn appdata_roots() -> impl Iterator<Item = (&'static str, Category)> {
    let specs = CACHES.iter().flat_map(|spec| {
        let category = match spec.pick {
            Pick::Dev => Category::Developer,
            Pick::On | Pick::Off => Category::Caches,
        };
        spec.paths.iter().map(move |path| (*path, category))
    });
    specs
        .chain([(UV_WINDOWS, Category::Developer)])
        .filter(|(path, _)| path.starts_with("AppData/"))
}

/// Where apps keep their data: Application Support on macOS, ~/.config on
/// Linux, AppData\Roaming on Windows.
fn app_support(home: &Path) -> PathBuf {
    df::join(
        home,
        if cfg!(target_os = "macos") {
            "Library/Application Support"
        } else if cfg!(windows) {
            "AppData/Roaming"
        } else {
            ".config"
        },
    )
}

/// An app whose cache breaks if cleared while it runs, and how to spot it
/// in a process's command line. Windows ones are matched ignoring case. Modules with their own items list theirs
/// in an `OPEN_APPS` of their own, chained in [`open_app`].
struct OpenApp {
    name: &'static str,
    /// The items it owns.
    items: &'static [&'static str],
    processes: &'static [&'static str],
}

/// The app that must be closed for the item named `item` to clear.
fn open_app(item: &str) -> Option<&'static OpenApp> {
    [
        OPEN_APPS,
        dev::OPEN_APPS,
        personal::OPEN_APPS,
        sites::OPEN_APPS,
    ]
    .into_iter()
    .flatten()
    .find(|a| a.items.contains(&item))
}

const OPEN_APPS: &[OpenApp] = &[
    OpenApp {
        name: "Steam",
        items: &["Steam caches"],
        processes: &[
            "Steam.app/",
            "ubuntu12_32/steam",
            "steamwebhelper",
            "\\steam.exe",
        ],
    },
    OpenApp {
        name: "Messages",
        items: &["Messages previews"],
        processes: &["Messages.app/"],
    },
    OpenApp {
        name: "Chrome",
        items: &["Chrome cache", "Chrome AI models"],
        processes: &[
            "Google Chrome.app/",
            "/opt/google/chrome/",
            "/chromium",
            "\\Google\\Chrome\\Application\\",
            "\\Chromium\\Application\\",
        ],
    },
    OpenApp {
        name: "Arc",
        items: &["Arc cache"],
        processes: &["Arc.app/"],
    },
    OpenApp {
        name: "Brave",
        items: &["Brave cache"],
        processes: &["Brave Browser.app/", "/brave", "\\brave.exe"],
    },
    OpenApp {
        name: "Firefox",
        items: &["Firefox cache"],
        processes: &["Firefox.app/", "/firefox", "\\firefox.exe"],
    },
    OpenApp {
        name: "Safari",
        items: &["Safari cache"],
        processes: &["Safari.app/"],
    },
    OpenApp {
        name: "Xcode",
        items: &["Xcode build data", "Xcode caches", "Xcode previews"],
        processes: &["Xcode.app/Contents/MacOS/Xcode"],
    },
    OpenApp {
        name: "Simulator",
        items: &["Simulator caches"],
        processes: &["Simulator.app/"],
    },
    OpenApp {
        name: "Zed",
        items: &["Zed downloads"],
        processes: &["Zed.app/", "zed-editor", "\\zed.exe"],
    },
    OpenApp {
        name: "Neovim",
        items: &["Neovim plugins"],
        processes: &["nvim"],
    },
    OpenApp {
        name: "VS Code",
        items: &["VS Code caches"],
        processes: &[
            "Visual Studio Code.app/",
            "/usr/share/code/",
            "/opt/visual-studio-code/",
            "\\Microsoft VS Code\\Code.exe",
        ],
    },
];

/// What runs right now, read at most once per clean and shared by its
/// items. On Unix each app asks pgrep instead.
#[derive(Default)]
struct Running {
    #[cfg(windows)]
    processes: std::sync::OnceLock<Option<String>>,
}

impl OpenApp {
    #[cfg(unix)]
    fn open(&self, _: &Running) -> bool {
        self.processes.iter().any(|p| {
            Command::new("/usr/bin/pgrep")
                .args(["-f", p])
                .output()
                .is_ok_and(|o| o.status.success())
        })
    }

    /// Looks through every process's path and command line, ignoring case
    /// as Windows does. When they can't be read, the app may be open.
    #[cfg(windows)]
    fn open(&self, running: &Running) -> bool {
        let Some(running) = running.processes.get_or_init(processes) else {
            return true;
        };
        self.processes
            .iter()
            .any(|p| running.contains(&p.to_lowercase()))
    }
}

/// Every process's path and command line, lowercased, one per line.
#[cfg(windows)]
fn processes() -> Option<String> {
    const LIST: &str = "Get-CimInstance Win32_Process | ForEach-Object { \"$($_.ExecutablePath) $($_.CommandLine)\" }";
    let out = run_for(
        Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", LIST]),
        Duration::from_secs(20),
    )?;
    Some(out.to_lowercase())
}

/// Caches that break something when deleted: licenses, text recognition,
/// audio, HomeKit, System Settings, search, fonts, iCloud sync, or an endless
/// rewrite loop. Some aren't caches at all: Spotify's offline songs, models
/// llama.cpp and Buzz downloaded, Raycast's clipboard history, live build
/// state, browser profiles. App caches leaves them alone, and lsd's own
/// thumbnails, and Beautiful Disk's.
fn protected_cache(name: &str) -> bool {
    const NAMES: &[&str] = &[
        "lsd",
        "beautifuldisk",
        "com.spotify.client",
        "llama.cpp",
        "Buzz",
        "mbx",
        "kitty",
        "Codex",
        "com.raycast.macos",
        "MullvadBrowser",
        "camoufox",
        "BrowserOS",
        "com.ardia.browser",
        "app.cotypist.Cotypist",
        "com.displaylink.DisplayLinkUserAgent",
        "SilverFast",
        "org.R-project.R",
        "com.apple.containermanagerd",
        "com.apple.homed",
        "com.apple.HomeKit",
        "com.apple.ap.adprivacyd",
        "com.apple.siriactionsd.ShortcutsSandboxCache",
        "com.apple.systempreferences",
        "com.apple.Settings",
        "com.apple.controlcenter",
        "com.apple.finder",
        "com.apple.dock",
        "FamilyCircle",
        "GIPPseudonymousID",
        "CCTClearcutLogger",
    ];
    let lower = name.to_lowercase();
    NAMES.contains(&name)
        || name.starts_with("CloudKit")
        || name.starts_with("com.apple.FontRegistry")
        || lower.starts_with("com.apple.spotlight")
        || name.starts_with("com.raycast-x.")
        || name.starts_with("com.apple.WorkflowKit.BackgroundShortcutRunner")
        || name.starts_with("com.apple.audio")
        || lower.contains("coreaudio")
        || lower.contains("adobe")
        || name.contains(E5RT)
}

/// Compiled models apps load at run time. Deleting one under a running app
/// breaks text recognition until it restarts, so it is kept wherever it is.
const E5RT: &str = "com.apple.e5rt.e5bundlecache";

/// Where coding agents keep their worktrees.
const AGENTS: &[(&str, &str)] = &[
    ("T3 Code", ".t3/worktrees"),
    ("Codex", ".codex/worktrees"),
    ("Cursor", ".cursor/worktrees"),
    ("Conductor", "conductor/workspaces"),
    ("Capy", ".capy/worktrees"),
    ("Verdent", ".verdent/worktrees"),
];

/// Where people keep projects: searched for node_modules, build output,
/// Claude Code worktrees and stray backups. One spelling each: macOS ignores
/// case, so "code" and "Code" would be the same folder searched twice.
pub(crate) const PROJECTS: &[&str] = &[
    "Developer",
    "Projects",
    "Documents",
    "Desktop",
    "Downloads",
    "code",
    "src",
    "dev",
    "www",
    "GitHub",
    "Repos",
    "Workspace",
    "Development",
];

/// Folders the tree must cover for detection, beyond the category roots.
pub const EXTRA_ROOTS: &[&str] = &[
    ".t3",
    ".codex",
    ".claude",
    ".cursor",
    "conductor",
    ".capy",
    ".verdent",
    ".android",
    "go",
    ".cache",
    ".ollama",
    ".lmstudio",
    ".yarn",
    ".local/share/pnpm",
    ".pub-cache",
    ".composer",
    ".ccache",
    ".config/Code",
    ".local/share/zed",
    "Library/Application Support/Zed",
    ".local/share/nvim",
    "Library/Application Support/Code",
    ".nuget",
    ".cabal",
    ".stack",
    ".bundle",
    ".gem",
    ".terraform.d",
    ".konan",
    ".node-gyp",
    ".pyenv",
    ".rbenv",
    ".opam",
    ".hex",
    ".aws",
    ".kube",
    ".docker",
    ".oh-my-zsh",
    ".expo",
];

/// The category the scan counted `path` under: its deepest root's.
fn category_of(roots: &[(PathBuf, Category)], path: &Path) -> Category {
    roots
        .iter()
        .filter(|(root, _)| path.starts_with(root))
        .max_by_key(|(root, _)| root.components().count())
        .map_or(Category::System, |(_, category)| *category)
}

/// Where the program `name` is installed: on PATH, or where installers
/// usually put it, since a terminal opened from the Dock may have a short PATH.
fn program(home: &Path, name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain([".local/bin", ".cargo/bin"].map(|dir| home.join(dir)))
        .chain(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from))
        .find_map(|dir| crate::sys::program_in(&dir, name))
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

struct Found {
    name: String,
    detail: String,
    category: Category,
    pick: Pick,
    bytes: u64,
    how: How,
}

/// Everything worth offering, largest first.
pub fn detect(index: &Index, home: &Path) -> Vec<Item> {
    let mut found = Vec::new();
    let mut claimed = Vec::new();
    let roots = df::roots(home);

    for spec in CACHES {
        let paths: Vec<PathBuf> = spec.paths.iter().map(|p| df::join(home, p)).collect();
        let keep: Vec<PathBuf> = spec
            .paths
            .iter()
            .flat_map(|p| kept_inside(home, p))
            .collect();
        let sized: Vec<(PathBuf, u64)> = paths
            .iter()
            .map(|p| {
                let kept: u64 = keep
                    .iter()
                    .filter(|k| k.starts_with(p))
                    .map(|k| dir_size(k))
                    .sum();
                (p.clone(), index.size(p).saturating_sub(kept))
            })
            .collect();
        let bytes = sized.iter().map(|(_, b)| b).sum();
        // Specs list paths for both systems; categorize by the one in use.
        let main = paths
            .iter()
            .find(|p| index.size(p) > 0)
            .unwrap_or(&paths[0]);
        let category = category_of(&roots, main);
        claimed.extend(paths.iter().cloned());
        found.push(Found {
            name: spec.name.into(),
            detail: spec.detail.into(),
            category,
            pick: spec.pick,
            bytes,
            how: How::Contents(sized, keep),
        });
    }

    // uv locks its cache while it works and says never to change it by hand,
    // so uv clears it, keeping what projects still use. Without uv nothing
    // can be using it.
    let uv_cache = df::join(
        home,
        if cfg!(windows) {
            UV_WINDOWS
        } else {
            ".cache/uv"
        },
    );
    claimed.push(uv_cache.clone());
    let bytes = index.size(&uv_cache);
    found.push(Found {
        name: "uv cache".into(),
        detail: "uv removes what no project uses any more.".into(),
        category: category_of(&roots, &uv_cache),
        pick: Pick::Dev,
        bytes,
        how: match program(home, "uv") {
            Some(uv) => How::Tool(uv, vec!["cache".into(), "prune".into()], vec![uv_cache]),
            None => How::Contents(vec![(uv_cache, bytes)], Vec::new()),
        },
    });

    // Everything else in the user cache folder, minus what the specs above cover.
    // On Windows, only what tools keep in ~/.cache, as on Linux: the rest
    // of AppData is apps' data, not caches.
    let caches = df::join(
        home,
        if cfg!(target_os = "macos") {
            "Library/Caches"
        } else {
            ".cache"
        },
    );
    // One folder each, so any can be left out when clearing.
    let rest: Vec<_> = index
        .subdirs(&caches)
        .into_iter()
        .filter(|(child, _)| {
            !claimed.iter().any(|c| c.starts_with(child))
                && !child
                    .file_name()
                    .is_some_and(|n| protected_cache(&n.to_string_lossy()))
        })
        .collect();
    found.push(Found {
        name: "App caches".into(),
        detail: "Apps rebuild these when they need them.".into(),
        category: Category::Caches,
        pick: Pick::On,
        bytes: rest.iter().map(|(_, b)| b).sum(),
        how: How::Contents(rest, Vec::new()),
    });

    // Logs and window state, only once nothing has touched them in a while.
    // Codex keeps its own history in its logs.
    let keep_logs = vec![home.join("Library/Logs/com.openai.codex")];
    let logs: Vec<_> = app_logs(home)
        .into_iter()
        .map(|(dir, age)| {
            let bytes = old_size(&dir, age, &keep_logs);
            (dir, age, bytes)
        })
        .filter(|(_, _, b)| *b > 0)
        .collect();
    found.push(Found {
        name: "Old logs".into(),
        detail: "Logs older than a week, crash reports older than a month.".into(),
        category: Category::System,
        pick: Pick::On,
        bytes: logs.iter().map(|(_, _, b)| b).sum(),
        how: How::Old(logs, keep_logs),
    });
    let windows = home.join("Library/Saved Application State");
    let bytes = old_size(&windows, 30 * DAY, &[]);
    found.push(Found {
        name: "Old window state".into(),
        detail: "Windows apps saved to reopen, untouched for a month.".into(),
        category: Category::System,
        pick: Pick::On,
        bytes,
        how: How::Old(vec![(windows, 30 * DAY, bytes)], Vec::new()),
    });

    if cfg!(windows) {
        found.extend(windows_temp(home));
        found.extend(recycle_bin(index));
    } else {
        found.extend(darwin_caches());
    }
    found.extend(snapshots());

    let projects: Vec<PathBuf> = PROJECTS.iter().map(|p| home.join(p)).collect();

    let mut worktrees = Vec::new();
    for (tool, dir) in AGENTS {
        worktrees.push((tool.to_string(), find_worktrees(index, &home.join(dir))));
    }
    let claude: Vec<_> = index
        .search(&projects, |name, parent, _| {
            name == b"worktrees" && parent == b".claude"
        })
        .into_iter()
        .flat_map(|(dir, _)| find_worktrees(index, &dir))
        .collect();
    worktrees.push(("Claude Code".into(), claude));
    let all_worktrees: Vec<PathBuf> = worktrees
        .iter()
        .flat_map(|(_, w)| w.iter().map(|(p, _)| p.clone()))
        .collect();
    for (tool, list) in worktrees {
        if list.is_empty() {
            continue;
        }
        let total = list.len();
        let (keep, clear): (Vec<_>, Vec<_>) = list.into_par_iter().partition(|(p, _)| in_use(p));
        let detail = if keep.is_empty() {
            count(total, "worktree", "worktrees")
        } else {
            format!(
                "{}. Keeps {} with changes or used in the last 2 days.",
                count(total, "worktree", "worktrees"),
                keep.len()
            )
        };
        found.push(Found {
            name: format!("{tool} worktrees"),
            detail,
            category: Category::Developer,
            pick: Pick::On,
            bytes: clear.iter().map(|(_, b)| b).sum(),
            how: How::Worktrees(clear),
        });
    }

    let t3_backups = index.subdirs(&home.join(".t3/backups"));
    found.push(Found {
        name: "T3 Code backups".into(),
        detail: count(t3_backups.len(), "backup", "backups"),
        category: Category::Developer,
        pick: Pick::Off,
        bytes: t3_backups.iter().map(|(_, b)| b).sum(),
        how: How::Paths(t3_backups),
    });

    let outside_worktrees = |list: Vec<(PathBuf, u64)>| -> Vec<(PathBuf, u64)> {
        list.into_iter()
            .filter(|(p, _)| !all_worktrees.iter().any(|w| p.starts_with(w)))
            .collect()
    };
    let modules = outside_worktrees(index.search(&projects, |name, _, _| name == b"node_modules"));
    found.push(Found {
        name: "node_modules".into(),
        detail: format!(
            "{}. Reinstalled with your package manager.",
            count(modules.len(), "folder", "folders")
        ),
        category: Category::Developer,
        pick: Pick::Off,
        bytes: modules.iter().map(|(_, b)| b).sum(),
        how: How::Paths(modules),
    });
    let targets =
        outside_worktrees(index.search(&projects, |name, _, build| build && name == b"target"));
    found.push(Found {
        name: "Rust build output".into(),
        detail: format!(
            "{}. {REBUILT}",
            count(targets.len(), "target folder", "target folders")
        ),
        category: Category::Developer,
        pick: Pick::On,
        bytes: targets.iter().map(|(_, b)| b).sum(),
        how: How::Paths(targets),
    });
    let web = outside_worktrees(index.search(&projects, |name, _, _| WEB_CACHES.contains(&name)));
    found.push(Found {
        name: "Web build caches".into(),
        detail: format!(
            "{}: .next, .turbo and similar. {REBUILT}",
            count(web.len(), "folder", "folders")
        ),
        category: Category::Developer,
        pick: Pick::On,
        bytes: web.iter().map(|(_, b)| b).sum(),
        how: How::Paths(web),
    });
    let find = |want: &dyn Fn(&[u8], bool) -> bool| {
        outside_worktrees(search_projects(index, &projects, want))
    };
    let python = find(&|name, _| PYTHON_CACHES.contains(&name));
    found.push(Found {
        name: "Python caches".into(),
        detail: format!(
            "{}: __pycache__, .pytest_cache, .tox and similar. {REBUILT}",
            count(python.len(), "folder", "folders")
        ),
        category: Category::Developer,
        pick: Pick::On,
        bytes: python.iter().map(|(_, b)| b).sum(),
        how: How::Paths(python),
    });
    // Tools mark caches with a CACHEDIR.TAG; Rust's are their own item.
    // Python and web caches often carry the tag too, they stay their own items.
    let other = find(&|name, build| {
        PYTHON_CACHES.contains(&name)
            || WEB_CACHES.contains(&name)
            || build
            || name.starts_with(b"cmake-build-")
            || matches!(
                name,
                b".dart_tool"
                    | b".zig-cache"
                    | b"zig-out"
                    | b".terragrunt-cache"
                    | b".gradle"
                    | b".nx"
                    | b".nyc_output"
                    | b"_build"
            )
    })
    .into_iter()
    .filter(|(p, _)| {
        let name = p
            .file_name()
            .map(|n| n.as_encoded_bytes())
            .unwrap_or_default();
        let beside = |f: &str| p.with_file_name(f).exists();
        let tool = if name.starts_with(b"cmake-build-") {
            beside("CMakeLists.txt")
        } else if name == b"_build" {
            beside("mix.exs")
        } else {
            true
        };
        !PYTHON_CACHES.contains(&name) && !WEB_CACHES.contains(&name) && tool && build_tag(p)
    });
    let swift = find(&|name, _| name == b".build")
        .into_iter()
        .filter(|(p, _)| p.with_file_name("Package.swift").exists());
    // Maven's output shares its name with Rust's, so the search above skips it.
    let maven =
        outside_worktrees(index.search(&projects, |name, _, build| name == b"target" && !build))
            .into_iter()
            .filter(|(p, _)| p.with_file_name("pom.xml").exists());
    let other: Vec<_> = other.into_iter().chain(swift).chain(maven).collect();
    found.push(Found {
        name: "Other build caches".into(),
        detail: format!(
            "{}: Gradle, Maven, Swift, CMake, Nx and other tools' caches. {REBUILT}",
            count(other.len(), "folder", "folders")
        ),
        category: Category::Developer,
        pick: Pick::On,
        bytes: other.iter().map(|(_, b)| b).sum(),
        how: How::Paths(other),
    });
    // Folders with these names may hold your own files, so only ones next to
    // a project file that git doesn't track.
    let builds: Vec<_> = find(&|name, _| BUILT.contains(&name))
        .into_par_iter()
        .filter(|(p, _)| built_output(p))
        .collect();
    found.push(Found {
        name: "Project build folders".into(),
        detail: format!(
            "{}: dist, build, Pods, .NET, Unity, Unreal and Terraform output that git doesn't track. {REBUILT}",
            count(builds.len(), "folder", "folders")
        ),
        category: Category::Developer,
        pick: Pick::Off,
        bytes: builds.iter().map(|(_, b)| b).sum(),
        how: How::Paths(builds),
    });

    let venvs: Vec<_> = outside_worktrees(
        index.search(&projects, |name, _, _| name == b".venv" || name == b"venv"),
    )
    .into_iter()
    .filter(|(p, _)| p.ends_with(".venv") || p.join("pyvenv.cfg").exists())
    .collect();
    found.push(Found {
        name: "Python environments".into(),
        detail: format!(
            "{}. Reinstalled from your project's requirements.",
            count(venvs.len(), "environment", "environments")
        ),
        category: Category::Developer,
        pick: Pick::Off,
        bytes: venvs.iter().map(|(_, b)| b).sum(),
        how: How::Paths(venvs),
    });

    let devices: Vec<_> = index
        .subdirs(&home.join("Library/Developer/CoreSimulator/Devices"))
        .into_iter()
        .filter(|(p, _)| p.file_name().is_some_and(|n| n.len() == 36))
        .collect();
    found.push(Found {
        name: "iOS simulators".into(),
        detail: "Whole devices, with their apps and data. Running ones are kept.".into(),
        category: Category::Developer,
        pick: Pick::Off,
        bytes: devices.iter().map(|(_, b)| b).sum(),
        how: How::Simulators(devices),
    });

    let avds: Vec<_> = index
        .subdirs(&home.join(".android/avd"))
        .into_iter()
        .filter(|(p, _)| p.extension().is_some_and(|e| e == "avd"))
        .collect();
    found.push(Found {
        name: "Android emulators".into(),
        detail: format!(
            "{}. Running ones are kept.",
            count(avds.len(), "device", "devices")
        ),
        category: Category::Developer,
        pick: Pick::Off,
        bytes: avds.iter().map(|(_, b)| b).sum(),
        how: How::Emulators(avds),
    });

    let backups = outside_worktrees(index.search(&projects, |name, _, _| is_backup(name)))
        .into_iter()
        .filter(|(_, b)| *b >= MIN_BYTES)
        .collect::<Vec<_>>();
    let names: Vec<String> = backups
        .iter()
        .take(3)
        .filter_map(|(p, _)| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    found.push(Found {
        name: "Old backups".into(),
        detail: format!(
            "{}: {}.",
            count(backups.len(), "folder", "folders"),
            names.join(", ")
        ),
        category: Category::Documents,
        pick: Pick::Off,
        bytes: backups.iter().map(|(_, b)| b).sum(),
        how: How::Paths(backups),
    });

    let installers = installers(&home.join("Downloads"));
    found.push(Found {
        name: "Installers".into(),
        detail: format!(
            "{} in Downloads.",
            count(installers.len(), "installer", "installers")
        ),
        category: Category::Documents,
        pick: Pick::Off,
        bytes: installers.iter().map(|(_, b)| b).sum(),
        how: How::Paths(installers),
    });

    found.extend(docker());
    found.extend(apps::find(home, &roots));
    found.extend(dev::find(home, &roots));
    found.extend(personal::find(home, &roots));
    found.extend(sites::find(home, &roots));
    found.extend(leftovers::find(home, &roots));
    found.extend(system_caches());

    // Developer caches are cleared together, so small ones are worth it too.
    // System caches ask for a password, so they need to be worth that.
    found.retain(|f| match (f.pick, &f.how) {
        (_, How::Snapshots(dates)) => !dates.is_empty(),
        (Pick::Dev, How::Contents(..)) => f.bytes >= MIN_DEV_BYTES,
        _ => f.bytes >= MIN_BYTES,
    });
    found.sort_by_key(|f| std::cmp::Reverse(f.bytes));
    found
        .into_iter()
        .map(|f| Item {
            app: open_app(&f.name),
            name: f.name,
            detail: f.detail,
            category: f.category,
            pick: f.pick,
            left: AtomicU64::new(f.bytes),
            how: f.how,
        })
        .collect()
}

const DAY: Duration = Duration::from_secs(86_400);

/// What apps leave in the user's temp and cache folders under /var/folders:
/// files nothing changed for 3 days, and two caches that only grow, clang's
/// compiled modules and Quick Look's thumbnails.
fn darwin_caches() -> Vec<Found> {
    let dirs = darwin_dirs();
    let inside = |name: &str| -> Vec<PathBuf> {
        dirs.iter()
            .map(|d| d.join(name))
            .filter(|d| d.is_dir())
            .collect()
    };
    let modules = inside("clang/ModuleCache");
    let thumbnails = inside("com.apple.quicklook.ThumbnailsAgent");
    let skip: Vec<PathBuf> = modules.iter().chain(&thumbnails).cloned().collect();
    let age = 3 * DAY;
    let temp: Vec<_> = dirs
        .iter()
        .map(|d| (d.clone(), age, old_size(d, age, &skip)))
        .collect();
    let mut found = vec![
        Found {
            name: "Old temp files".into(),
            detail: "Files apps left in their temp folders, unused for 3 days.".into(),
            category: Category::System,
            pick: Pick::On,
            bytes: temp.iter().map(|(_, _, b)| b).sum(),
            how: How::Old(temp, skip),
        },
        Found {
            name: "Clang module cache".into(),
            detail: REBUILT.into(),
            category: Category::Developer,
            pick: Pick::Dev,
            bytes: modules.iter().map(|d| dir_size(d)).sum(),
            how: How::Contents(
                modules.iter().map(|d| (d.clone(), dir_size(d))).collect(),
                Vec::new(),
            ),
        },
    ];
    // Quick Look keeps its thumbnails in a database it holds open, so it
    // clears them itself.
    let qlmanage = PathBuf::from("/usr/bin/qlmanage");
    if qlmanage.exists() {
        found.push(Found {
            name: "Quick Look thumbnails".into(),
            detail: "Previews Finder made of your files. Made again when shown.".into(),
            category: Category::System,
            pick: Pick::On,
            bytes: thumbnails.iter().map(|d| dir_size(d)).sum(),
            how: How::Tool(qlmanage, vec!["-r".into(), "cache".into()], thumbnails),
        });
    }
    found
}

/// What apps leave in the user's temp folder, unused for 3 days. Windows
/// itself and installers fill it, and nothing ever empties it.
fn windows_temp(home: &Path) -> Vec<Found> {
    let temp = df::join(home, "AppData/Local/Temp");
    let age = 3 * DAY;
    let bytes = old_size(&temp, age, &[]);
    vec![Found {
        name: "Old temp files".into(),
        detail: "Files apps and installers left in your temp folder, unused for 3 days.".into(),
        category: Category::System,
        pick: Pick::On,
        bytes,
        how: How::Old(vec![(temp, age, bytes)], Vec::new()),
    }]
}

/// The Recycle Bin on the system drive: this user's own folder in it, all
/// but the desktop.ini that names it in Explorer.
fn recycle_bin(index: &Index) -> Vec<Found> {
    let Some(bin) = crate::places::trash_dir() else {
        return Vec::new();
    };
    let ini = bin.join("desktop.ini");
    let bytes = index.size(&bin).saturating_sub(dir_size(&ini));
    vec![Found {
        name: crate::fsops::TRASH.into(),
        detail: "Things you already deleted.".into(),
        category: Category::Trash,
        pick: Pick::On,
        bytes,
        how: How::Contents(vec![(bin, bytes)], vec![ini]),
    }]
}

/// Time Machine's snapshots on this Mac. Only Time Machine's own: other
/// backup apps manage theirs, and macOS update snapshots need an admin.
fn snapshots() -> Vec<Found> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    let Some(out) = run_for(
        Command::new(TMUTIL).args(["listlocalsnapshots", "/"]),
        Duration::from_secs(5),
    ) else {
        return Vec::new();
    };
    let dates: Vec<String> = out
        .lines()
        .filter_map(|line| {
            let date = line
                .trim()
                .strip_prefix("com.apple.TimeMachine.")?
                .strip_suffix(".local")?;
            Some(date.to_string())
        })
        .collect();
    vec![Found {
        name: "Time Machine snapshots".into(),
        detail: "Backups Time Machine keeps on this Mac until it can reach your backup disk. macOS frees them when it needs the space, so their size isn't known.".into(),
        category: Category::System,
        pick: Pick::Off,
        bytes: dates.len() as u64,
        how: How::Snapshots(dates),
    }]
}

const TMUTIL: &str = "/usr/bin/tmutil";

/// "2026-11-30-123456" as "2026-11-30 12:34".
fn snapshot_date(date: &str) -> String {
    let Some((day, time)) = date.rsplit_once('-') else {
        return date.to_string();
    };
    match (time.get(..2), time.get(2..4)) {
        (Some(hour), Some(minute)) => format!("{day} {hour}:{minute}"),
        _ => date.to_string(),
    }
}

/// Log and crash report folders, with how old a file in each must be to go.
/// Besides the system's own, apps keep them inside their folders in
/// Application Support, ~/.config, ~/.local/share and ~/.local/state, one
/// or two levels down, like zed/logs or Code/logs.
fn app_logs(home: &Path) -> Vec<(PathBuf, Duration)> {
    const LOGS: &[&str] = &["log", "logs"];
    const CRASHES: &[&str] = &[
        "crashes",
        "crashlogs",
        "crash-reports",
        "Crash Reports",
        "CrashReporter",
    ];
    // Their logs are your chat history.
    const CHATS: &[&str] = &[
        "hexchat",
        "weechat",
        "irssi",
        "konversation",
        "quassel",
        "polari",
        "xchat",
        "purple",
        "Textual",
    ];
    let at = |rel: &str| df::join(home, rel);
    let mut found = if cfg!(target_os = "macos") {
        vec![
            (at("Library/Logs"), 7 * DAY),
            (at("Library/Application Support/CrashReporter"), 30 * DAY),
        ]
    } else if cfg!(windows) {
        // Memory dumps of apps that crashed, and Windows' error reports.
        vec![
            (at("AppData/Local/CrashDumps"), 30 * DAY),
            (at("AppData/Local/Microsoft/Windows/WER"), 30 * DAY),
        ]
    } else {
        Vec::new()
    };
    let homes: &[&str] = if cfg!(target_os = "macos") {
        &["Library/Application Support"]
    } else if cfg!(windows) {
        &["AppData/Roaming", "AppData/Local"]
    } else {
        &[".config", ".local/share", ".local/state"]
    };
    // Not logs, and too many folders to look through: Windows' temp folder
    // and every Store app's.
    const SKIP: &[&str] = &["Trash", "Temp", "Packages"];
    let age = |name: &str| {
        if LOGS.contains(&name) {
            Some(7 * DAY)
        } else if CRASHES.contains(&name) {
            Some(30 * DAY)
        } else {
            None
        }
    };
    for root in homes {
        for app in apps::children(&at(root)) {
            let name = app.file_name().map(|n| n.to_string_lossy().into_owned());
            if name.is_some_and(|n| {
                CHATS.iter().any(|c| n.eq_ignore_ascii_case(c)) || SKIP.contains(&n.as_str())
            }) {
                continue;
            }
            for dir in apps::children(&app) {
                let name = dir.file_name().map(|n| n.to_string_lossy().into_owned());
                if let Some(age) = name.as_deref().and_then(age) {
                    found.push((dir, age));
                    continue;
                }
                for inner in apps::children(&dir) {
                    let name = inner.file_name().map(|n| n.to_string_lossy().into_owned());
                    if let Some(age) = name.as_deref().and_then(age) {
                        found.push((inner, age));
                    }
                }
            }
        }
    }
    // Ollama logs every request its server handles.
    found.push((at(".ollama/logs"), 7 * DAY));
    found
}

const WEB_CACHES: &[&[u8]] = &[
    b".next",
    b".turbo",
    b".nuxt",
    b".svelte-kit",
    b".parcel-cache",
    b".angular",
    b".astro",
    b".output",
];
const PYTHON_CACHES: &[&[u8]] = &[
    b"__pycache__",
    b".pytest_cache",
    b".mypy_cache",
    b".ruff_cache",
    b".tox",
    b".nox",
];

/// Topmost project folders `want` accepts (by name, and whether a tool
/// tagged it as a cache), never looking inside folders other items cover.
fn search_projects(
    index: &Index,
    projects: &[PathBuf],
    want: impl Fn(&[u8], bool) -> bool,
) -> Vec<(PathBuf, u64)> {
    const COVERED: &[&[u8]] = &[b"node_modules", b".venv", b"venv", b".git", b"target"];
    index
        .search(projects, |name, _, build| {
            COVERED.contains(&name) || want(name, build)
        })
        .into_iter()
        .filter(|(p, _)| {
            !p.file_name()
                .is_some_and(|n| COVERED.contains(&n.as_encoded_bytes()))
        })
        .collect()
}

/// Folder names that are a project's build output when [`built_output`]
/// agrees.
const BUILT: &[&[u8]] = &[
    b"dist",
    b"build",
    b"Pods",
    b"bin",
    b"obj",
    b"Library",
    b"Intermediate",
    b"DerivedDataCache",
    b"Binaries",
    b".terraform",
    b"deps",
    b"coverage",
    b"storybook-static",
];

/// Whether `dir`, one of [`BUILT`], is a project's build output: beside the
/// file that builds it, and not tracked by git.
fn built_output(dir: &Path) -> bool {
    const PROJECT_FILES: &[&str] = &[
        "package.json",
        "pyproject.toml",
        "setup.py",
        "Cargo.toml",
        "build.gradle",
        "build.gradle.kts",
        "CMakeLists.txt",
        "meson.build",
    ];
    let Some(parent) = dir.parent() else {
        return false;
    };
    let has = |f: &str| parent.join(f).exists();
    let has_ext = |exts: &[&str]| {
        fs::read_dir(parent)
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                e.path()
                    .extension()
                    .is_some_and(|x| exts.iter().any(|ext| x == *ext))
            })
    };
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let beside = match name.as_ref() {
        "Pods" => has("Podfile"),
        "bin" | "obj" => has_ext(&["csproj", "fsproj", "vbproj"]),
        // Unity's, unless the editor has the project open.
        "Library" => has("ProjectSettings/ProjectVersion.txt") && !has("Temp/UnityLockfile"),
        "Intermediate" | "DerivedDataCache" | "Binaries" => has_ext(&["uproject"]),
        ".terraform" => has_ext(&["tf"]),
        "deps" => has("mix.exs"),
        "coverage" | "storybook-static" => has("package.json"),
        _ => PROJECT_FILES.iter().any(|f| has(f)),
    };
    if !beside {
        return false;
    }
    // Any tracked file inside means someone committed it.
    let tracked = Command::new("git")
        .arg("-C")
        .arg(parent)
        .args(["ls-files", "--"])
        .arg(dir)
        .output()
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false);
    !tracked
}

/// Whether the CACHEDIR.TAG in `dir`, if there is one, says a build tool
/// wrote it. Hugging Face and backup tools write the tag too, and what they
/// keep isn't rebuilt. Tags name their tool as "created by cargo." and the like.
fn build_tag(dir: &Path) -> bool {
    const BUILD_TOOLS: &[&str] = &[
        "cargo", "pytest", "mypy", "ruff", "swiftpm", "zig", "meson", "ccache", "sccache", "bazel",
        "gradle", "deno", "jest", "vitest", "webpack", "parcel", "babel", "tsc", "dune", "maturin",
    ];
    let Ok(text) = fs::read_to_string(dir.join("CACHEDIR.TAG")) else {
        return true;
    };
    let tool = text.split_once("created by ").and_then(|(_, rest)| {
        rest.split(|c: char| c.is_whitespace() || c == '.' || c == ',')
            .next()
    });
    tool.is_some_and(|t| BUILD_TOOLS.contains(&t.to_lowercase().as_str()))
}

fn is_backup(name: &[u8]) -> bool {
    let name = String::from_utf8_lossy(name).to_lowercase();
    name.starts_with("backup")
        || name.ends_with("backup")
        || name.ends_with("backups")
        || name.ends_with(".bak")
        || name.ends_with(".old")
}

/// Git worktrees up to three levels below `dir`.
fn find_worktrees(index: &Index, dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut found = Vec::new();
    let mut level = vec![dir.to_path_buf()];
    for _ in 0..3 {
        let mut next = Vec::new();
        for parent in level {
            for (path, bytes) in index.subdirs(&parent) {
                // A worktree's .git is a file pointing at the main repository.
                if path.join(".git").is_file() {
                    found.push((path, bytes));
                } else {
                    next.push(path);
                }
            }
        }
        level = next;
    }
    found
}

/// Whether a worktree has uncommitted work or was used recently. Errs on
/// the side of keeping it.
fn in_use(worktree: &Path) -> bool {
    let Ok(link) = fs::read_to_string(worktree.join(".git")) else {
        return true;
    };
    let Some(gitdir) = link.trim().strip_prefix("gitdir: ") else {
        return true;
    };
    let recent = ["index", "HEAD", "logs/HEAD"].iter().any(|f| {
        fs::metadata(Path::new(gitdir).join(f))
            .and_then(|m| m.modified())
            .is_ok_and(|t| SystemTime::now().duration_since(t).unwrap_or_default() < RECENT)
    });
    if recent {
        return true;
    }
    let status = Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["status", "--porcelain"])
        .output();
    !matches!(status, Ok(out) if out.status.success() && out.stdout.is_empty())
}

fn installers(downloads: &Path) -> Vec<(PathBuf, u64)> {
    const EXTENSIONS: &[&str] = &[
        ".dmg",
        ".pkg",
        ".iso",
        ".xip",
        ".ipsw",
        ".deb",
        ".rpm",
        ".appimage",
        ".msi",
        ".msix",
        ".msixbundle",
        ".appx",
        ".appxbundle",
    ];
    let Ok(entries) = fs::read_dir(downloads) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            // Other programs may be ones you run from Downloads.
            let setup =
                name.ends_with(".exe") && (name.contains("setup") || name.contains("install"));
            setup || EXTENSIONS.iter().any(|ext| name.ends_with(ext))
        })
        .filter_map(|e| {
            let md = e.metadata().ok()?;
            md.is_file().then(|| (e.path(), crate::sys::allocated(&md)))
        })
        .collect()
}

/// An item to clear, and the lines of its confirmation that were unticked.
pub struct Chosen {
    pub item: usize,
    pub left_out: Vec<PathBuf>,
    /// What the unticked lines come to.
    pub left_out_bytes: u64,
}

impl Chosen {
    pub fn whole(item: usize) -> Chosen {
        Chosen {
            item,
            left_out: Vec::new(),
            left_out_bytes: 0,
        }
    }
}

/// Clears all `chosen` items at once, one thread each, sharing the pool.
pub fn clean(items: Arc<Vec<Item>>, chosen: Vec<Chosen>, progress: Arc<Progress>) {
    progress.start_cleaning();
    std::thread::spawn(move || {
        let running = Running::default();
        std::thread::scope(|scope| {
            for chosen in chosen {
                let i = chosen.item;
                let (item, progress, running) = (&items[i], &*progress, &running);
                scope.spawn(move || {
                    progress.set_cleaning(i, true);
                    let freed = |bytes: u64| {
                        let _ = item
                            .left
                            .try_update(Relaxed, Relaxed, |v| Some(v.saturating_sub(bytes)));
                        if !item.counted() {
                            progress.remove(item.category, bytes);
                        }
                    };
                    let before = item.bytes();
                    let open = item.app.filter(|a| a.open(running));
                    let kept = Mutex::new(Vec::new());
                    if let Some(app) = open {
                        // Left for next time, after the app quits.
                        kept.lock().unwrap().push(format!("{} is open", app.name));
                    } else if let Some(guard) = Guard::new(&df::home()) {
                        let clear = Clear {
                            guard: &guard,
                            progress,
                            freed: &freed,
                            kept: &kept,
                            left_out: &chosen.left_out,
                        };
                        tree::pool().install(|| run(&item.how, &clear));
                    }
                    let mut kept = kept.into_inner().unwrap();
                    // Most of it still there, with no reason known: files we
                    // weren't allowed to delete.
                    let left = item.bytes().saturating_sub(chosen.left_out_bytes);
                    let asked = before.saturating_sub(chosen.left_out_bytes);
                    if kept.is_empty() && left > 100_000_000 && left * 2 > asked {
                        kept.push("some files couldn't be deleted".into());
                    }
                    if !kept.is_empty() {
                        progress.keep(format!("{} ({})", item.name, kept.join(", ")));
                    }
                    history::record(item, before - item.bytes(), open.map(|a| a.name));
                    progress.set_cleaning(i, false);
                });
            }
        });
        progress.finish_cleaning();
    });
}

/// What clearing may touch. Every deletion goes through `check`, so a
/// wrong path, a symlink or a mounted disk can never reach system files.
struct Guard {
    /// The home folder, and on macOS the user's own temp and cache folders,
    /// on Windows the user's own folders in each drive's Recycle Bin.
    roots: Vec<PathBuf>,
    #[cfg(unix)]
    uid: u32,
}

impl Guard {
    /// None when clearing would be unsafe: running as root, or no real home.
    #[cfg(unix)]
    fn new(home: &Path) -> Option<Guard> {
        let uid = unsafe { libc::geteuid() };
        if uid == 0 || !home.is_absolute() || home.parent().is_none() || !home.is_dir() {
            return None;
        }
        let mut roots = vec![home.to_path_buf()];
        roots.extend(darwin_dirs());
        Some(Guard { roots, uid })
    }

    /// None when clearing would be unsafe: no real home.
    #[cfg(windows)]
    fn new(home: &Path) -> Option<Guard> {
        if !home.is_absolute() || home.parent().is_none() || !home.is_dir() {
            return None;
        }
        let mut roots = vec![home.to_path_buf()];
        roots.extend(
            crate::win::drives()
                .iter()
                .filter_map(|drive| crate::fsops::recycle_bin(&drive.root)),
        );
        Some(Guard { roots })
    }

    /// Whether the user owns `md`. On Windows, everything below a root is
    /// the user's: the home folder and the user's own Recycle Bin folders.
    fn owns(&self, md: &fs::Metadata) -> bool {
        #[cfg(unix)]
        return md.uid() == self.uid;
        #[cfg(windows)]
        {
            let _ = md;
            true
        }
    }

    /// The disk `path` is on, if it may be deleted: below a root, reached
    /// without a symlinked folder on the way, and owned by the user.
    fn check(&self, path: &Path) -> Option<u64> {
        let (root, below) = self
            .roots
            .iter()
            .find_map(|root| Some((root, path.strip_prefix(root).ok()?)))?;
        if below.as_os_str().is_empty() || below.components().any(|c| c.as_os_str() == "..") {
            return None;
        }
        let mut folder = root.clone();
        let mut parts = below.components().peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                break;
            }
            folder.push(part);
            if fs::symlink_metadata(&folder).ok()?.file_type().is_symlink() {
                return None;
            }
        }
        let md = fs::symlink_metadata(path).ok()?;
        self.owns(&md).then(|| crate::sys::device(&md))
    }

    /// The disk of `dir`, if what is inside it may go: a folder `check`
    /// allows, or one of the roots other than home, like the Recycle Bin.
    /// Home itself is never emptied.
    fn folder(&self, dir: &Path) -> Option<u64> {
        if !self.roots[1..].iter().any(|root| root == dir) {
            return self.check(dir);
        }
        let md = fs::symlink_metadata(dir).ok()?;
        (md.is_dir() && self.owns(&md)).then(|| crate::sys::device(&md))
    }
}

/// The temp (T) and cache (C) folders macOS gives each user under
/// /var/folders, resolved past the /var symlink. Only ones that look right
/// and belong to the user, since clearing may delete inside them.
#[cfg(target_os = "macos")]
fn darwin_dirs() -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let uid = unsafe { libc::geteuid() };
    [
        libc::_CS_DARWIN_USER_TEMP_DIR,
        libc::_CS_DARWIN_USER_CACHE_DIR,
    ]
    .into_iter()
    .filter_map(|name| {
        let mut buf = [0u8; libc::PATH_MAX as usize];
        let len = unsafe { libc::confstr(name, buf.as_mut_ptr().cast(), buf.len()) };
        if len == 0 || len > buf.len() {
            return None;
        }
        let path = std::ffi::CStr::from_bytes_until_nul(&buf).ok()?;
        let path = fs::canonicalize(std::ffi::OsStr::from_bytes(path.to_bytes())).ok()?;
        let named = path.file_name().is_some_and(|n| n == "T" || n == "C");
        let owned = fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && m.uid() == uid);
        (path.starts_with("/private/var/folders") && named && owned).then_some(path)
    })
    .collect()
}

#[cfg(not(target_os = "macos"))]
fn darwin_dirs() -> Vec<PathBuf> {
    Vec::new()
}

/// Everything a clearing worker needs.
struct Clear<'a> {
    guard: &'a Guard,
    progress: &'a Progress,
    freed: &'a (dyn Fn(u64) + Sync),
    /// Why parts were left, for the note after clearing.
    kept: &'a Mutex<Vec<String>>,
    /// Unticked in the confirmation.
    left_out: &'a [PathBuf],
}

impl Clear<'_> {
    fn wanted(&self, path: &Path) -> bool {
        !self.left_out.iter().any(|p| p == path)
    }

    /// Deletes `path` if it wasn't unticked and the guard allows it.
    fn remove(&self, path: &Path) {
        if !self.wanted(path) {
            return;
        }
        if let Some(dev) = self.guard.check(path) {
            remove_all(path, dev, self);
        }
    }
}

/// Deletes `path` for good, with the same care as clearing: only the user's
/// own files below `home`, never through a symlink or onto another disk.
/// Returns the disk space freed. Whatever is left couldn't be deleted.
pub fn delete(path: &Path, home: &Path) -> u64 {
    let Some(guard) = Guard::new(home) else {
        return 0;
    };
    let freed = AtomicU64::new(0);
    let add = |bytes| {
        freed.fetch_add(bytes, Relaxed);
    };
    let progress = Progress::default();
    let kept = Mutex::new(Vec::new());
    let clear = Clear {
        guard: &guard,
        progress: &progress,
        freed: &add,
        kept: &kept,
        left_out: &[],
    };
    tree::pool().install(|| clear.remove(path));
    freed.into_inner()
}

/// Whether an emulator has `avd` open. A running emulator writes its pid
/// into hardware-qemu.ini.lock, but a crash leaves the file behind, so the
/// pid must still be an emulator.
fn emulator_running(avd: &Path) -> bool {
    let Ok(lock) = fs::read_to_string(avd.join("hardware-qemu.ini.lock")) else {
        return false;
    };
    let Ok(pid) = lock.trim_end_matches('\0').trim().parse::<u32>() else {
        return false;
    };
    let name = process_name(pid).to_lowercase();
    name.contains("qemu") || name.contains("emulator")
}

/// The name of the program process `pid` runs, empty when there is none.
#[cfg(unix)]
fn process_name(pid: u32) -> String {
    let out = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// The name of the program process `pid` runs, empty when there is none.
/// tasklist prints a note instead of a line when nothing matches.
#[cfg(windows)]
fn process_name(pid: u32) -> String {
    let filter = format!("PID eq {pid}");
    let out = Command::new("tasklist.exe")
        .args(["/FI", &filter, "/FO", "CSV", "/NH"])
        .output();
    let out = out
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
    // "qemu-system-x86_64.exe","1234",...
    out.lines()
        .find_map(|line| line.strip_prefix('"')?.split_once('"'))
        .map(|(name, _)| name.to_string())
        .unwrap_or_default()
}

fn run(how: &How, clear: &Clear) {
    let (progress, freed) = (clear.progress, clear.freed);
    match how {
        How::Contents(dirs, skip) => {
            for (dir, _) in dirs {
                // Read only real folders inside home, never through a symlink.
                if !clear.wanted(dir)
                    || clear.guard.folder(dir).is_none()
                    || fs::symlink_metadata(dir).is_ok_and(|m| !m.is_dir())
                {
                    continue;
                }
                let Ok(entries) = fs::read_dir(dir) else {
                    continue;
                };
                let children: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| !skip.contains(p))
                    .collect();
                children.par_iter().for_each(|p| clear.remove(p));
            }
        }
        How::Old(dirs, skip) => {
            let now = SystemTime::now();
            for (dir, age, _) in dirs {
                if !clear.wanted(dir) {
                    continue;
                }
                let Some(dev) = clear.guard.folder(dir) else {
                    continue;
                };
                if fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
                    remove_old(dir, dev, now - *age, skip, clear);
                }
            }
        }
        How::Paths(paths) => {
            paths.par_iter().for_each(|(p, _)| clear.remove(p));
        }
        How::Unlocked(apps) => {
            for (dir, leaves) in apps {
                if !apps::locked(dir) {
                    leaves.par_iter().for_each(|(p, _)| clear.remove(p));
                }
            }
        }
        How::Worktrees(list) => {
            list.par_iter().for_each(|(path, bytes)| {
                if !clear.wanted(path) || clear.guard.check(path).is_none() {
                    return;
                }
                progress.show(path);
                // Without --force, git refuses worktrees with changes.
                let removed = Command::new("git")
                    .arg("-C")
                    .arg(path)
                    .args(["worktree", "remove"])
                    .arg(path)
                    .output()
                    .is_ok_and(|o| o.status.success());
                if removed {
                    freed(*bytes);
                }
            });
        }
        How::Simulators(devices) => {
            let booted = Command::new("xcrun")
                .args(["simctl", "list", "devices", "booted"])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            let mut running = 0;
            for (path, bytes) in devices {
                let Some(udid) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if !clear.wanted(path) {
                    continue;
                }
                if booted.contains(udid) {
                    running += 1;
                    continue;
                }
                progress.show(path);
                let deleted = Command::new("xcrun")
                    .args(["simctl", "delete", udid])
                    .output()
                    .is_ok_and(|o| o.status.success());
                if deleted {
                    freed(*bytes);
                }
            }
            if running > 0 {
                let what = if running == 1 {
                    "1 is running".into()
                } else {
                    format!("{running} are running")
                };
                clear.kept.lock().unwrap().push(what);
            }
        }
        How::Emulators(avds) => {
            for (avd, _) in avds {
                if !clear.wanted(avd) {
                    continue;
                }
                if emulator_running(avd) {
                    let name = avd.file_stem().unwrap_or_default().to_string_lossy();
                    clear
                        .kept
                        .lock()
                        .unwrap()
                        .push(format!("{name} is running"));
                    continue;
                }
                clear.remove(avd);
                clear.remove(&avd.with_extension("ini"));
            }
        }
        How::Run(docker, args, bytes) => {
            progress.show(docker);
            let ok = Command::new(docker)
                .args(*args)
                .output()
                .is_ok_and(|o| o.status.success());
            if ok {
                freed(*bytes);
            }
        }
        How::System(command, dirs) => {
            let size = || dirs.iter().map(|d| dir_size(d)).sum::<u64>();
            let before = size();
            progress.show(&dirs[0]);
            let ran = Command::new(PKEXEC)
                .args(*command)
                .output()
                .is_ok_and(|o| o.status.success());
            if ran {
                freed(before.saturating_sub(size()));
            }
        }
        How::Tool(program, args, dirs) => {
            let size = || dirs.iter().map(|d| dir_size(d)).sum::<u64>();
            let before = size();
            progress.show(program);
            let ran = Command::new(program)
                .args(args)
                .output()
                .is_ok_and(|o| o.status.success());
            if ran {
                freed(before.saturating_sub(size()));
            }
        }
        How::Each(steps) => {
            for step in steps {
                // An unticked line leaves out all its paths.
                if !step.paths.iter().any(|p| clear.wanted(p)) {
                    continue;
                }
                let Some((program, args)) = step.run.split_first() else {
                    step.paths.par_iter().for_each(|p| clear.remove(p));
                    continue;
                };
                let size = || step.paths.iter().map(|p| dir_size(p)).sum::<u64>();
                let before = size();
                if let Some(first) = step.paths.first() {
                    progress.show(first);
                }
                let ran = Command::new(program)
                    .args(args)
                    .output()
                    .is_ok_and(|o| o.status.success());
                if ran {
                    freed(before.saturating_sub(size()));
                }
            }
        }
        How::Snapshots(dates) => {
            let mut failed = 0;
            for date in dates.iter().filter(|d| clear.wanted(Path::new(d))) {
                progress.show(Path::new(date));
                let deleted = Command::new(TMUTIL)
                    .args(["deletelocalsnapshots", date])
                    .output()
                    .is_ok_and(|o| o.status.success());
                if deleted {
                    freed(1);
                } else {
                    failed += 1;
                }
            }
            if failed > 0 {
                clear
                    .kept
                    .lock()
                    .unwrap()
                    .push(format!("tmutil couldn't delete {failed}"));
            }
        }
    }
}

const PKEXEC: &str = "/usr/bin/pkexec";

/// Package managers' download caches outside home. Each package manager
/// empties its own, so clearing never deletes system files itself.
fn system_caches() -> Vec<Found> {
    if cfg!(target_os = "macos") || !Path::new(PKEXEC).exists() {
        return Vec::new();
    }
    let has = |p: &str| Path::new(p).exists();
    let pacman: &'static [&'static str] = if has("/usr/bin/paccache") {
        &["/usr/bin/paccache", "-rk0"]
    } else {
        &["/usr/bin/pacman", "-Sc", "--noconfirm"]
    };
    let managers: [(&str, &str, &[&str], &[&str]); 3] = [
        (
            "pacman",
            "/usr/bin/pacman",
            pacman,
            &["/var/cache/pacman/pkg"],
        ),
        (
            "apt",
            "/usr/bin/apt-get",
            &["/usr/bin/apt-get", "clean"],
            &["/var/cache/apt/archives"],
        ),
        (
            "dnf",
            "/usr/bin/dnf",
            &["/usr/bin/dnf", "clean", "packages"],
            &["/var/cache/libdnf5", "/var/cache/dnf"],
        ),
    ];
    managers
        .into_iter()
        .filter(|(_, binary, _, _)| has(binary))
        .map(|(name, _, command, dirs)| {
            let dirs: Vec<PathBuf> = dirs.iter().map(PathBuf::from).collect();
            Found {
                name: format!("{name} packages"),
                detail: format!(
                    "Downloaded packages. {name} empties it after you enter your password."
                ),
                category: Category::System,
                pick: Pick::Dev,
                bytes: dirs.iter().map(|d| dir_size(d)).sum(),
                how: How::System(command, dirs),
            }
        })
        .collect()
}

/// Disk use of what's readable under `path`, counted like the scan.
pub(crate) fn dir_size(path: &Path) -> u64 {
    let Ok(md) = fs::symlink_metadata(path) else {
        return 0;
    };
    if !md.is_dir() {
        return crate::sys::disk_bytes(&md);
    }
    fs::read_dir(path).map_or(0, |entries| {
        entries.flatten().map(|e| dir_size(&e.path())).sum()
    })
}

/// Docker's build cache and unused images, as `docker system df` reports
/// them. Volumes and containers are never touched.
fn docker() -> Vec<Found> {
    let Some(docker) = crate::df::docker::find() else {
        return Vec::new();
    };
    let Some(out) = run_for(
        Command::new(&docker).args(["system", "df", "--format", "{{.Type}}\t{{.Reclaimable}}"]),
        Duration::from_secs(5),
    ) else {
        return Vec::new();
    };
    let reclaimable = |kind: &str| {
        out.lines()
            .find_map(|line| line.strip_prefix(kind)?.strip_prefix('\t'))
            .and_then(|r| r.split_whitespace().next())
            .and_then(docker_bytes)
            .unwrap_or(0)
    };
    let cache = reclaimable("Build Cache");
    let images = reclaimable("Images");
    vec![
        Found {
            name: "Docker build cache".into(),
            detail: REBUILT.into(),
            category: Category::System,
            pick: Pick::Dev,
            bytes: cache,
            how: How::Run(docker.clone(), &["builder", "prune", "-af"], cache),
        },
        Found {
            name: "Docker images".into(),
            detail: "Images no container uses. Pulled again when needed.".into(),
            category: Category::System,
            pick: Pick::Off,
            bytes: images,
            how: How::Run(docker, &["image", "prune", "-af"], images),
        },
    ]
}

/// Docker's sizes, like "1.25GB" or "512kB" (powers of 1000).
pub(crate) fn docker_bytes(size: &str) -> Option<u64> {
    let split = size.find(|c: char| c.is_ascii_alphabetic())?;
    let (number, unit) = size.split_at(split);
    let scale = match unit {
        "B" => 1e0,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        _ => return None,
    };
    Some((number.parse::<f64>().ok()? * scale) as u64)
}

/// Stdout of a command that succeeded within `limit`. A stopped Docker
/// daemon can hang the CLI, and detection must not wait on it.
pub(crate) fn run_for(command: &mut Command, limit: Duration) -> Option<String> {
    let mut child = command
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    // Read while it runs: output bigger than the pipe holds would stall it.
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        std::io::Read::read_to_string(&mut stdout, &mut out)
            .ok()
            .map(|_| out)
    });
    let start = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait().ok()? {
            return reader.join().ok()?.filter(|_| status.success());
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Deletes `path` and everything in it. Never follows symlinks, and skips
/// anything on another disk (`dev`) or owned by someone else.
fn remove_all(path: &Path, dev: u64, clear: &Clear) {
    let Ok(md) = fs::symlink_metadata(path) else {
        return;
    };
    if crate::sys::device(&md) != dev
        || !clear.guard.owns(&md)
        || path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().contains(E5RT))
    {
        return;
    }
    if !md.is_dir() {
        clear.progress.show(path);
        if remove_file(path, &md).is_ok() {
            // Same share-per-link counting as the scan.
            (clear.freed)(crate::sys::disk_bytes(&md));
        }
        return;
    }
    // Go's module cache is read-only; entries can't be removed until the
    // folder is writable again.
    #[cfg(unix)]
    if md.mode() & 0o700 != 0o700 {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(md.mode() | 0o700));
    }
    if let Ok(entries) = fs::read_dir(path) {
        let children: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
        children.par_iter().for_each(|p| remove_all(p, dev, clear));
    }
    let _ = fs::remove_dir(path);
}

#[cfg(unix)]
fn remove_file(path: &Path, _: &fs::Metadata) -> std::io::Result<()> {
    fs::remove_file(path)
}

/// Windows won't delete a read-only file (Git's objects are) until it is
/// writable, and removes a link to a folder, or a junction, as a folder.
/// Either way only the link goes, never what it points to.
#[cfg(windows)]
fn remove_file(path: &Path, md: &fs::Metadata) -> std::io::Result<()> {
    let mut perms = md.permissions();
    if perms.readonly() {
        // Windows has only the read-only flag, not Unix's mode bits.
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        let _ = fs::set_permissions(path, perms);
    }
    fs::remove_file(path).or_else(|err| {
        if md.file_type().is_symlink() {
            fs::remove_dir(path)
        } else {
            Err(err)
        }
    })
}

/// Deletes files under `dir` nothing has changed or read since `cutoff`, and
/// folders that leaves empty if they were that old too. Keeps `dir`, the
/// folders right inside it (apps make those once and expect them to stay),
/// anything in `skip`, and anything that isn't a plain file, like sockets.
/// Same rules as [`remove_all`]: no symlinks, no other disks, only the
/// user's files.
fn remove_old(dir: &Path, dev: u64, cutoff: SystemTime, skip: &[PathBuf], clear: &Clear) {
    sweep_old(dir, dev, cutoff, skip, clear, false);
}

fn sweep_old(
    dir: &Path,
    dev: u64,
    cutoff: SystemTime,
    skip: &[PathBuf],
    clear: &Clear,
    nested: bool,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(md) = fs::symlink_metadata(&path) else {
            continue;
        };
        if skip.contains(&path)
            || crate::sys::device(&md) != dev
            || !clear.guard.owns(&md)
            || entry.file_name().to_string_lossy().contains(E5RT)
        {
            continue;
        }
        if md.is_dir() {
            sweep_old(&path, dev, cutoff, skip, clear, true);
            // Not read time: looking inside a folder counts as reading it.
            if nested && md.modified().is_ok_and(|m| m < cutoff) {
                // Only succeeds once nothing is left in it.
                let _ = fs::remove_dir(&path);
            }
        } else if md.is_file() && unused_since(&md, cutoff) {
            clear.progress.show(&path);
            if remove_file(&path, &md).is_ok() {
                (clear.freed)(crate::sys::disk_bytes(&md));
            }
        }
    }
}

/// Nothing wrote or read it since `cutoff`. Reading counts so a tool an app
/// unpacked once and still runs stays.
fn unused_since(md: &fs::Metadata, cutoff: SystemTime) -> bool {
    md.modified().is_ok_and(|m| m < cutoff) && md.accessed().is_ok_and(|a| a < cutoff)
}

/// What [`remove_old`] would free.
fn old_size(dir: &Path, age: Duration, skip: &[PathBuf]) -> u64 {
    old_size_before(dir, SystemTime::now() - age, skip)
}

fn old_size_before(dir: &Path, cutoff: SystemTime, skip: &[PathBuf]) -> u64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| !skip.contains(p))
        .map(|p| match fs::symlink_metadata(&p) {
            Ok(md) if md.is_dir() => old_size_before(&p, cutoff, skip),
            Ok(md) if md.is_file() && unused_since(&md, cutoff) => crate::sys::disk_bytes(&md),
            _ => 0,
        })
        .sum()
}

#[cfg(test)]
impl Item {
    /// An item that deletes `paths`, for tests of the view.
    pub fn deleting(paths: &[&str]) -> Item {
        Item {
            name: "Test".into(),
            detail: String::new(),
            category: Category::Caches,
            pick: Pick::Off,
            left: AtomicU64::new(paths.len() as u64 * SMALL),
            how: How::Paths(paths.iter().map(|p| (p.into(), SMALL)).collect()),
            app: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn long_output_does_not_stall_a_command() {
        // More than a pipe holds, which stalled the command until the limit.
        let out = run_for(
            Command::new("/bin/sh").args(["-c", "yes | head -c 300000"]),
            Duration::from_secs(5),
        );
        assert_eq!(out.map(|o| o.len()), Some(300_000));
    }

    #[test]
    fn stale_emulator_locks_are_not_running() {
        let avd = std::env::temp_dir().join(format!("bd-avd-{}/phone.avd", std::process::id()));
        fs::create_dir_all(&avd).unwrap();
        assert!(!emulator_running(&avd));
        // Left by a crash: the pid is ours now, and we aren't an emulator.
        let lock = avd.join("hardware-qemu.ini.lock");
        fs::write(&lock, format!("{}\0", std::process::id())).unwrap();
        fs::write(avd.join("multiinstance.lock"), "").unwrap();
        assert!(!emulator_running(&avd));
        fs::remove_dir_all(avd.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn clearing_stays_inside_home() {
        let root = std::env::temp_dir().join(format!("bd-guard-{}", std::process::id()));
        let (home, outside) = (root.join("home"), root.join("outside"));
        let cache = home.join(".cache");
        fs::create_dir_all(cache.join("tool")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(cache.join("tool/blob"), "x").unwrap();
        fs::write(outside.join("keep"), "x").unwrap();
        // A link inside a cache, a cache folder that is a link, and a path
        // outside home: none may reach `outside`.
        std::os::unix::fs::symlink(&outside, cache.join("link")).unwrap();
        std::os::unix::fs::symlink(&outside, home.join("linked")).unwrap();

        let guard = Guard::new(&home).unwrap();
        let progress = Progress::default();
        let clear = Clear {
            guard: &guard,
            progress: &progress,
            freed: &|_| {},
            kept: &Mutex::default(),
            left_out: &[],
        };
        run(
            &How::Contents(
                vec![(cache.clone(), 0), (home.join("linked"), 0)],
                Vec::new(),
            ),
            &clear,
        );
        run(&How::Paths(vec![(outside.clone(), 0)]), &clear);
        run(&How::Paths(vec![(home.join("linked/keep"), 0)]), &clear);
        run(&How::Paths(vec![(cache.join("../../outside"), 0)]), &clear);

        assert!(!cache.join("tool").exists());
        assert!(fs::symlink_metadata(cache.join("link")).is_err());
        assert!(outside.join("keep").exists());
        assert!(Guard::new(Path::new("/")).is_none());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_build_tools_tags_mark_build_caches() {
        let dir = std::env::temp_dir().join(format!("bd-tag-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(build_tag(&dir));
        let tag = |text: &str| {
            fs::write(dir.join("CACHEDIR.TAG"), text).unwrap();
            build_tag(&dir)
        };
        assert!(tag(
            "Signature: 8a477f597d28d172789f06886806bc55\n# created by cargo.\n"
        ));
        assert!(!tag(
            "Signature: 8a477f597d28d172789f06886806bc55\n# created by restic\n"
        ));
        assert!(!tag("Signature: 8a477f597d28d172789f06886806bc55\n"));
        fs::remove_dir_all(&dir).unwrap();
    }

    // The scan covers Program Files on Windows, which takes long on CI.
    #[cfg(unix)]
    #[test]
    fn finds_project_caches_but_not_your_files() {
        let home = std::env::temp_dir().join(format!("bd-proj-{}", std::process::id()));
        let dev = home.join("Developer");
        let files = [
            "web/package.json",
            "web/dist/app.js",
            "web/node_modules/pkg/dist/x.js",
            "web/node_modules/pkg/__pycache__/x.pyc",
            "py/pyproject.toml",
            "py/src/__pycache__/m.pyc",
            "py/.mypy_cache/CACHEDIR.TAG",
            "py/.tox/x",
            "notes/dist/mine.txt",
            "tagged/tool-cache/CACHEDIR.TAG",
            "shipped/package.json",
            "shipped/build/out.js",
            "api/api.csproj",
            "api/bin/api.dll",
            "game/ProjectSettings/ProjectVersion.txt",
            "game/Library/x",
            "open/ProjectSettings/ProjectVersion.txt",
            "open/Library/x",
            "open/Temp/UnityLockfile",
            "infra/main.tf",
            "infra/.terraform/x",
            "notes/Library/mine.txt",
        ];
        for f in files {
            let path = dev.join(f);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "x").unwrap();
        }
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(dev.join("shipped"))
                .args(args)
                .output()
                .unwrap()
                .status
                .success();
            assert!(ok);
        };
        git(&["init", "-q"]);
        git(&["add", "build/out.js"]);

        let tree = crate::df::tree::Tree::scan(&home, &Progress::default());
        let index = tree.index();
        let projects = [dev.clone()];
        let names = |mut found: Vec<(PathBuf, u64)>| {
            found.sort();
            found
                .into_iter()
                .map(|(p, _)| p.strip_prefix(&dev).unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();

        let python = search_projects(&index, &projects, |name, _| PYTHON_CACHES.contains(&name));
        assert_eq!(
            names(python),
            paths(&["py/.mypy_cache", "py/.tox", "py/src/__pycache__"])
        );
        let tagged = search_projects(&index, &projects, |name, build| {
            build && !PYTHON_CACHES.contains(&name)
        });
        assert_eq!(names(tagged), paths(&["tagged/tool-cache"]));
        let builds: Vec<_> = search_projects(&index, &projects, |name, _| BUILT.contains(&name))
            .into_iter()
            .filter(|(p, _)| built_output(p))
            .collect();
        // Not Unity's Library while the editor has it open.
        assert_eq!(
            names(builds),
            paths(&["api/bin", "game/Library", "infra/.terraform", "web/dist"])
        );
        fs::remove_dir_all(&home).unwrap();
    }

    // Windows opens a folder to age it only with a flag std doesn't set.
    #[cfg(unix)]
    #[test]
    fn old_files_go_and_kept_ones_stay() {
        let home = std::env::temp_dir().join(format!("bd-old-{}", std::process::id()));
        let logs = home.join("Library/Logs");
        fs::create_dir_all(logs.join("app")).unwrap();
        fs::create_dir_all(logs.join("codex")).unwrap();
        fs::create_dir_all(logs.join("cache/com.apple.e5rt.e5bundlecache")).unwrap();
        fs::create_dir_all(logs.join("app/old")).unwrap();
        let month_ago = SystemTime::now() - Duration::from_secs(30 * 86_400);
        let age = |f: &str, times: fs::FileTimes| {
            fs::File::options()
                .write(true)
                .open(logs.join(f))
                .unwrap()
                .set_times(times)
                .unwrap();
        };
        for f in [
            "app/old.log",
            "app/old/old.log",
            "app/read.log",
            "codex/old.log",
            "cache/com.apple.e5rt.e5bundlecache/m",
        ] {
            fs::write(logs.join(f), "x").unwrap();
            let times = fs::FileTimes::new()
                .set_modified(month_ago)
                .set_accessed(month_ago);
            age(f, times);
        }
        fs::write(logs.join("app/new.log"), "x").unwrap();
        // Written long ago but still read, like a tool an app runs.
        age(
            "app/read.log",
            fs::FileTimes::new()
                .set_modified(month_ago)
                .set_accessed(SystemTime::now()),
        );
        let old_dir = fs::File::open(logs.join("app/old")).unwrap();
        old_dir.set_modified(month_ago).unwrap();

        let guard = Guard::new(&home).unwrap();
        let progress = Progress::default();
        let clear = Clear {
            guard: &guard,
            progress: &progress,
            freed: &|_| {},
            kept: &Mutex::default(),
            left_out: &[],
        };
        let week = Duration::from_secs(7 * 86_400);
        run(
            &How::Old(vec![(logs.clone(), week, 0)], vec![logs.join("codex")]),
            &clear,
        );
        assert!(!logs.join("app/old.log").exists());
        assert!(!logs.join("app/old").exists());
        assert!(logs.join("app/new.log").exists());
        assert!(logs.join("app/read.log").exists());
        assert!(logs.join("codex/old.log").exists());
        // Compiled models are kept even inside something being cleared.
        run(&How::Paths(vec![(logs.join("cache"), 0)]), &clear);
        assert!(logs.join("cache/com.apple.e5rt.e5bundlecache/m").exists());
        assert!(protected_cache("com.adobe.acc.AdobeDesktopService"));
        // Spotify keeps offline songs in its cache folder.
        assert!(protected_cache("com.spotify.client"));
        assert!(protected_cache("CloudKit"));
        assert!(!protected_cache("com.tinyspeck.slackmacgap"));
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn unticked_lines_are_kept() {
        let home = std::env::temp_dir().join(format!("bd-untick-{}", std::process::id()));
        let (a, b, c) = (home.join("a"), home.join("b"), home.join("c"));
        for dir in [&a, &b, &c] {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("f"), "x").unwrap();
        }
        let guard = Guard::new(&home).unwrap();
        let progress = Progress::default();
        let clear = Clear {
            guard: &guard,
            progress: &progress,
            freed: &|_| {},
            kept: &Mutex::default(),
            left_out: &[b.clone(), c.clone()],
        };
        run(
            &How::Contents(vec![(a.clone(), 0), (b.clone(), 0)], Vec::new()),
            &clear,
        );
        run(&How::Paths(vec![(c.clone(), 0)]), &clear);
        assert!(!a.join("f").exists());
        assert!(b.join("f").exists());
        assert!(c.join("f").exists());
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn finds_app_logs_but_not_chat_history() {
        let home = std::env::temp_dir().join(format!("bd-logs-{}", std::process::id()));
        let support = app_support(&home);
        for dir in [
            "zed/logs",
            "MongoDB Compass/CrashReporter",
            "google-chrome/Crash Reports",
            "hexchat/logs",
            "notes/journal",
        ] {
            fs::create_dir_all(support.join(dir)).unwrap();
        }
        let mut found: Vec<_> = app_logs(&home)
            .into_iter()
            .filter_map(|(d, _)| d.strip_prefix(&support).ok().map(Path::to_path_buf))
            // macOS's own crash reports folder.
            .filter(|d| d != Path::new("CrashReporter"))
            .collect();
        found.sort();
        let want: Vec<PathBuf> = [
            "MongoDB Compass/CrashReporter",
            "google-chrome/Crash Reports",
            "zed/logs",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(found, want);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn roots_never_overlap() {
        let home = std::env::temp_dir().join(format!("bd-roots-{}", std::process::id()));
        let roots = df::roots(&home);
        for (i, (a, _)) in roots.iter().enumerate() {
            for (b, _) in &roots[i + 1..] {
                assert!(!a.starts_with(b) && !b.starts_with(a), "{a:?} and {b:?}");
            }
        }
        // On Windows each AppData folder an item clears is scanned, or it
        // would always look empty.
        if cfg!(windows) {
            for (path, _) in appdata_roots() {
                let path = df::join(&home, path);
                assert!(
                    roots.iter().any(|(root, _)| path.starts_with(root)),
                    "{path:?}"
                );
            }
        }
    }

    #[test]
    fn paths_read_with_the_system_separator() {
        let path = df::join(Path::new("home"), "AppData/Local/npm-cache");
        assert_eq!(
            path,
            Path::new("home")
                .join("AppData")
                .join("Local")
                .join("npm-cache")
        );
        let shown = path.display().to_string();
        let other = if cfg!(windows) { '/' } else { '\\' };
        assert!(!shown.contains(other), "{shown}");
    }

    /// Like the Recycle Bin: a root other than home whose contents go, while
    /// it stays, along with what must stay inside it. Home is never emptied.
    #[test]
    fn empties_a_bin_but_never_home() {
        let root = std::env::temp_dir().join(format!("bd-bin-{}", std::process::id()));
        let (home, bin) = (root.join("home"), root.join("bin"));
        fs::create_dir_all(bin.join("folder")).unwrap();
        fs::create_dir_all(&home).unwrap();
        for f in [
            "bin/$RABC.txt",
            "bin/$IABC.txt",
            "bin/desktop.ini",
            "bin/folder/f",
            "home/mine",
        ] {
            fs::write(root.join(f), "x").unwrap();
        }
        let mut guard = Guard::new(&home).unwrap();
        guard.roots.push(bin.clone());
        let progress = Progress::default();
        let clear = Clear {
            guard: &guard,
            progress: &progress,
            freed: &|_| {},
            kept: &Mutex::default(),
            left_out: &[],
        };
        let ini = bin.join("desktop.ini");
        run(
            &How::Contents(vec![(bin.clone(), 0), (home.clone(), 0)], vec![ini.clone()]),
            &clear,
        );
        run(&How::Paths(vec![(bin.clone(), 0)]), &clear);
        let mut left: Vec<_> = fs::read_dir(&bin)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["desktop.ini"]);
        assert!(home.join("mine").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    /// The process list is how Windows tells whether an app is open.
    #[cfg(windows)]
    #[test]
    fn lists_running_processes() {
        let me = std::env::current_exe().unwrap();
        let running = processes().expect("PowerShell lists processes");
        assert!(running.contains(&me.to_string_lossy().to_lowercase()));
    }

    #[test]
    fn reads_docker_sizes() {
        assert_eq!(docker_bytes("1.25GB"), Some(1_250_000_000));
        assert_eq!(docker_bytes("512kB"), Some(512_000));
        assert_eq!(docker_bytes("0B"), Some(0));
        assert_eq!(docker_bytes("12%"), None);
    }
}
