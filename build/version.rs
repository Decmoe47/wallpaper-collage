use std::{env, path::Path, process::Command};

const RELEASE_TAG: &str = "WALLPAPER_COLLAGE_RELEASE_TAG";

pub fn export() {
    watch(Path::new("Cargo.toml"));
    println!("cargo:rerun-if-env-changed={RELEASE_TAG}");

    let base = env::var("CARGO_PKG_VERSION").expect("Cargo must provide the package version");
    let version = match env::var(RELEASE_TAG) {
        Ok(tag) => {
            let parts: Vec<_> = base.split('.').collect();
            assert!(
                tag == format!("v{base}")
                    && parts.len() == 3
                    && parts.iter().all(|part| {
                        !part.is_empty() && part.bytes().all(|ch| ch.is_ascii_digit())
                    }),
                "release tag {tag:?} must match the numeric Cargo package version v{base}"
            );
            base
        }
        Err(env::VarError::NotPresent) => development_version(&base),
        Err(error) => panic!("invalid {RELEASE_TAG}: {error}"),
    };
    println!("cargo:rustc-env=WALLPAPER_COLLAGE_VERSION={version}");
}

fn development_version(base: &str) -> String {
    // Watch the files that determine HEAD, including the per-worktree Git paths.
    for name in ["HEAD", "index", "packed-refs", "logs/HEAD"] {
        watch_git_path(name);
    }
    if let Some(branch) = git(&["symbolic-ref", "--quiet", "HEAD"]) {
        watch_git_path(branch.trim());
        watch_git_path("refs/heads");
    }

    let mut version = format!("{base}-dev");
    let Some(hash) = git(&["rev-parse", "--short=7", "HEAD"]) else {
        return version;
    };
    let hash = hash.trim();
    if hash.is_empty() || !hash.bytes().all(|ch| ch.is_ascii_hexdigit()) {
        return version;
    }
    version.push_str("+g");
    version.push_str(hash);

    // Tracking versioned files makes the dirty marker update on the next build
    // even when an ordinary file edit does not touch the Git index.
    if let Some(files) = git(&["ls-files", "-z"]) {
        for file in files.split_terminator('\0').filter(|file| !file.is_empty()) {
            let path = Path::new(file);
            if path.exists() {
                watch(path);
            } else if let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty() && parent.exists())
            {
                watch(parent);
            }
        }
    }
    if git(&["status", "--porcelain", "--untracked-files=no"])
        .is_some_and(|status| !status.trim().is_empty())
    {
        version.push_str(".dirty");
    }
    version
}

fn watch_git_path(name: &str) {
    if let Some(path) = git(&["rev-parse", "--git-path", name]) {
        let path = Path::new(path.trim());
        if path.exists() {
            watch(path);
        }
    }
}

fn watch(path: &Path) {
    println!("cargo:rerun-if-changed={}", path.display());
}

fn git(args: &[&str]) -> Option<String> {
    let result = Command::new("git").args(args).output().ok()?;
    result
        .status
        .success()
        .then(|| String::from_utf8(result.stdout).ok())
        .flatten()
}
