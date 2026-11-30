use std::env;
use std::process::Command;

/// What a fact reads as when neither the environment nor git gives it.
const UNKNOWN: &str = "unknown";

/// How much of the commit `zainod --version` shows.
const SHORT_COMMIT_LEN: usize = 9;

/// A git command's output, or `None` when git cannot run, fails or prints
/// nothing: a build from a source archive has no repository.
fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    non_empty(String::from_utf8(output.stdout).ok()?)
}

/// An environment variable, or `None` when it is unset or empty.
fn var(name: &str) -> Option<String> {
    non_empty(env::var(name).ok()?)
}

fn non_empty(text: String) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn main() {
    // Without these, cargo's default is "rerun if any file in the package
    // changes", which would rebuild this crate on every source edit.
    println!("cargo:rerun-if-changed=build.rs");
    for name in [
        "SOURCE_DATE_EPOCH",
        "ZAINO_GIT_COMMIT_ID",
        "ZAINO_GIT_BRANCH",
        "ZAINO_GIT_COMMIT_DATE",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    // `HEAD` changes on a checkout, its log on every commit.
    for file in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(&["rev-parse", "--git-path", file]) {
            println!("cargo:rerun-if-changed={path}");
        }
    }

    let commit = var("ZAINO_GIT_COMMIT_ID")
        .or_else(|| git(&["rev-parse", "HEAD"]))
        .unwrap_or_else(|| UNKNOWN.to_string());
    let branch = var("ZAINO_GIT_BRANCH")
        .or_else(|| git(&["rev-parse", "--abbrev-ref", "HEAD"]))
        .unwrap_or_else(|| UNKNOWN.to_string());
    println!("cargo:rustc-env=GIT_COMMIT={commit}");
    println!("cargo:rustc-env=BRANCH={branch}");

    // `zainod --version`: the crate version, then the commit when it is known.
    let version = env!("CARGO_PKG_VERSION");
    if commit == UNKNOWN {
        println!("cargo:rustc-env=ZAINOD_VERSION={version}");
    } else {
        let short: String = commit.chars().take(SHORT_COMMIT_LEN).collect();
        println!("cargo:rustc-env=ZAINOD_VERSION={version}+git.{short}");
    }

    // BUILD_DATE, in seconds since the Unix epoch: SOURCE_DATE_EPOCH
    // (https://reproducible-builds.org/docs/source-date-epoch/), else the
    // time of the commit built. Never the wall clock, which would differ on
    // every run and rebuild this crate each time.
    let build_date = var("SOURCE_DATE_EPOCH")
        .or_else(|| var("ZAINO_GIT_COMMIT_DATE"))
        .or_else(|| git(&["log", "-1", "--format=%ct"]))
        .unwrap_or_else(|| UNKNOWN.to_string());
    println!("cargo:rustc-env=BUILD_DATE={build_date}");

    let build_user = whoami::username().unwrap_or_default();
    println!("cargo:rustc-env=BUILD_USER={build_user}");
}
