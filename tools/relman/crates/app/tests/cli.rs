//! Binary-level tests: each runs the built `relman` against a throwaway
//! fixture on disk and asserts on the exit status and output.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Run `relman <args>` with `dir` as the working directory.
fn relman(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_relman"))
        .current_dir(dir)
        .args(args)
        .output()
        .expect("relman runs")
}

/// Run `git <args>` in `dir` with a throwaway identity and no ambient config.
fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env("GIT_AUTHOR_NAME", "relman-test")
        .env("GIT_AUTHOR_EMAIL", "relman-test@example.invalid")
        .env("GIT_COMMITTER_NAME", "relman-test")
        .env("GIT_COMMITTER_EMAIL", "relman-test@example.invalid")
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Run `cargo <args>` offline against the fixture workspace at `root`.
fn cargo(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO"))
        .current_dir(root)
        .args(args)
        .arg("--offline")
        .output()
        .expect("cargo runs")
}

/// A two-crate fixture workspace: `beta` depends on `alpha` through the root
/// `[workspace.dependencies]` pin, `relman.toml` governs both, and both were
/// last released at the `0.1.0` their manifests carry.
fn write_fixture_workspace(root: &Path) {
    write_released(root, "alpha = \"0.1.0\"\nbeta = \"0.1.0\"\n");
    fs::write(
        root.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\"alpha\", \"beta\"]\n\n\
         [workspace.dependencies]\nalpha = { path = \"alpha\", version = \"0.1.0\" }\n",
    )
    .expect("write root manifest");
    write_member(
        root,
        "alpha",
        "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    );
    write_member(
        root,
        "beta",
        "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\nalpha = { workspace = true }\n",
    );
    fs::write(
        root.join("relman.toml"),
        "[[target]]\nname = \"alpha\"\npath = \"alpha\"\n\n\
         [[target]]\nname = \"beta\"\npath = \"beta\"\n",
    )
    .expect("write relman.toml");
    fs::create_dir_all(root.join(".changesets")).expect("mkdir .changesets");
}

fn write_member(root: &Path, dir: &str, manifest: &str) {
    let crate_dir = root.join(dir);
    fs::create_dir_all(crate_dir.join("src")).expect("mkdir member");
    fs::write(crate_dir.join("Cargo.toml"), manifest).expect("write member manifest");
    fs::write(crate_dir.join("src/lib.rs"), "").expect("write member lib");
}

/// Write the release baseline: one `crate = "version"` line per released crate.
fn write_released(root: &Path, contents: &str) {
    fs::create_dir_all(root.join(".release")).expect("mkdir .release");
    fs::write(root.join(".release/released-versions.toml"), contents).expect("write baseline");
}

fn write_changeset(root: &Path, slug: &str, crate_name: &str, kind: &str) {
    fs::write(
        root.join(format!(".changesets/{slug}.toml")),
        format!(
            "[[changes]]\ncrate = \"{crate_name}\"\nkind = \"{kind}\"\ndescription = \"A change.\"\n"
        ),
    )
    .expect("write changeset");
}

fn read(root: &Path, path: &str) -> String {
    fs::read_to_string(root.join(path)).unwrap_or_else(|error| panic!("read {path}: {error}"))
}

/// Run `relman <args>`, which must succeed, and return its stdout.
fn relman_ok(root: &Path, args: &[&str]) -> String {
    let output = relman(root, args);
    assert!(
        output.status.success(),
        "relman {args:?} failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The fixture's lockfile still matches its manifests.
fn assert_locked(root: &Path) {
    let locked = cargo(root, &["metadata", "--format-version", "1", "--locked"]);
    assert!(
        locked.status.success(),
        "Cargo.lock is stale:\n{}",
        String::from_utf8_lossy(&locked.stderr)
    );
}

fn generate_lockfile(root: &Path) {
    let generated = cargo(root, &["generate-lockfile"]);
    assert!(
        generated.status.success(),
        "generate-lockfile failed:\n{}",
        String::from_utf8_lossy(&generated.stderr)
    );
}

fn commit_all(root: &Path, message: &str) {
    git(root, &["add", "-A"]);
    git(
        root,
        &["-c", "commit.gpgsign=false", "commit", "-q", "-m", message],
    );
}

/// `relman about` reports the tool's own version and the clock; it needs no
/// `relman.toml`, no ledger, and no repository, so it must succeed anywhere
/// `relman --version` does.
#[test]
fn about_runs_outside_a_relman_repo() {
    let dir = tempfile::tempdir().expect("temp dir");
    let output = relman(dir.path(), &["about"]);
    assert!(
        output.status.success(),
        "relman about failed outside a repo:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("relman:"));
}

/// A malformed changeset and an uncovered target are different failures: CI
/// must always fail the former and may only warn on the latter during the
/// advisory rollout, so the exit status has to tell them apart.
#[test]
fn changeset_check_distinguishes_malformed_from_uncovered() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path();
    write_fixture_workspace(root);
    git(root, &["init", "-q", "-b", "dev"]);
    commit_all(root, "base");

    // Branch one: touches governed source, adds no changeset.
    git(root, &["checkout", "-q", "-b", "uncovered"]);
    fs::write(root.join("alpha/src/lib.rs"), "pub fn a() {}\n").expect("touch alpha");
    commit_all(root, "touch alpha");
    let uncovered = relman(root, &["changeset", "check"]);
    assert!(!uncovered.status.success(), "uncovered target must fail");

    // Branch two: same source change, plus a changeset that fails to parse.
    git(root, &["checkout", "-q", "dev"]);
    git(root, &["checkout", "-q", "-b", "malformed"]);
    fs::write(root.join("alpha/src/lib.rs"), "pub fn a() {}\n").expect("touch alpha");
    fs::write(
        root.join(".changesets/pr-1.toml"),
        "[[changes]]\ncrate = \"alpha\"\nkind = \"fix\"\ndescription = \"x\"\n\
         [empty]\nreason = \"y\"\n",
    )
    .expect("write malformed changeset");
    commit_all(root, "touch alpha with a malformed changeset");
    let malformed = relman(root, &["changeset", "check"]);
    assert!(!malformed.status.success(), "malformed changeset must fail");

    assert_ne!(
        uncovered.status.code(),
        malformed.status.code(),
        "a malformed changeset and an uncovered target exit with the same code, \
         so CI cannot always fail the former while only warning on the latter"
    );
}

/// `relman bump` rewrites crate versions, so the workspace lockfile it leaves
/// behind must still be consistent: the very next `cargo --locked` in the
/// release pipeline refuses to run otherwise.
#[test]
fn bump_leaves_the_lockfile_consistent() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path();
    write_fixture_workspace(root);
    fs::write(
        root.join(".changesets/pr-1.toml"),
        "[[changes]]\ncrate = \"alpha\"\nkind = \"feature\"\ndescription = \"A feature.\"\n",
    )
    .expect("write changeset");
    let generated = cargo(root, &["generate-lockfile"]);
    assert!(
        generated.status.success(),
        "generate-lockfile failed:\n{}",
        String::from_utf8_lossy(&generated.stderr)
    );

    let bumped = relman(root, &["bump"]);
    assert!(
        bumped.status.success(),
        "relman bump failed:\n{}",
        String::from_utf8_lossy(&bumped.stderr)
    );
    let alpha_manifest = fs::read_to_string(root.join("alpha/Cargo.toml")).expect("read alpha");
    assert!(
        !alpha_manifest.contains("version = \"0.1.0\""),
        "the fixture changeset should have bumped alpha"
    );

    let locked = cargo(root, &["metadata", "--format-version", "1", "--locked"]);
    assert!(
        locked.status.success(),
        "Cargo.lock is stale after `relman bump`:\n{}",
        String::from_utf8_lossy(&locked.stderr)
    );
}

/// One release, cut the way it is meant to be: a candidate, a second candidate
/// after a further fix, then the final. Each candidate carries the target
/// version with its own suffix; nothing is bumped twice; only the final
/// release consumes the changesets and moves the baseline.
#[test]
fn candidates_then_the_final_release_count_from_one_baseline() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path();
    write_fixture_workspace(root);
    generate_lockfile(root);
    let baseline = read(root, ".release/released-versions.toml");

    // rc.1: alpha breaks (0.1.0 -> 0.2.0), so beta, released requiring alpha
    // ^0.1.0, is released again with a patch.
    write_changeset(root, "pr-1", "alpha", "breaking");
    let table = relman_ok(root, &["bump", "--rc", "1"]);
    assert!(table.contains("0.1.0 → 0.2.0-rc.1"), "{table}");
    assert!(read(root, "alpha/Cargo.toml").contains("version = \"0.2.0-rc.1\""));
    assert!(read(root, "beta/Cargo.toml").contains("version = \"0.1.1-rc.1\""));
    assert!(read(root, "Cargo.toml").contains("version = \"0.2.0-rc.1\""));
    assert_locked(root);
    // a candidate releases nothing
    assert_eq!(read(root, ".release/released-versions.toml"), baseline);
    assert!(!read(root, ".changesets/pr-1.toml").contains("consumed_in"));

    // rc.2, after a fix to beta: the same targets, a new suffix.
    write_changeset(root, "pr-2", "beta", "fix");
    relman_ok(root, &["bump", "--rc", "2"]);
    assert!(read(root, "alpha/Cargo.toml").contains("version = \"0.2.0-rc.2\""));
    assert!(read(root, "beta/Cargo.toml").contains("version = \"0.1.1-rc.2\""));
    assert_locked(root);
    relman_ok(root, &["versions"]);

    // The final release: the suffix goes, the changesets are consumed, the
    // baseline moves.
    relman_ok(root, &["bump"]);
    assert!(read(root, "alpha/Cargo.toml").contains("version = \"0.2.0\""));
    assert!(read(root, "beta/Cargo.toml").contains("version = \"0.1.1\""));
    assert_locked(root);
    assert_eq!(
        relman_ok(root, &["publish-plan"]),
        "alpha 0.2.0\nbeta 0.1.1\n"
    );
    relman_ok(root, &["changeset", "consume", "--cycle", "one", "--yes"]);
    let released = read(root, ".release/released-versions.toml");
    assert!(released.contains("alpha = \"0.2.0\""), "{released}");
    assert!(released.contains("beta = \"0.1.1\""), "{released}");
    assert!(read(root, ".changesets/pr-1.toml").contains("consumed_in = \"one\""));

    // Nothing is left to release, and bumping again changes nothing.
    assert!(relman_ok(root, &["versions"]).contains("nothing bumps"));
    relman_ok(root, &["bump"]);
    assert!(read(root, "alpha/Cargo.toml").contains("version = \"0.2.0\""));
    assert!(read(root, "beta/Cargo.toml").contains("version = \"0.1.1\""));
}

/// The state this repository was in: a release cut from a branch and never
/// merged back, so a manifest sits below what shipped, beside a crate that
/// has never shipped but already carries a later version. `versions` prints
/// the right answer and fails; `bump` writes it.
#[test]
fn a_manifest_behind_its_release_is_reported_and_bump_puts_it_right() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path();
    write_fixture_workspace(root);
    write_member(
        root,
        "beta",
        "[package]\nname = \"beta\"\nversion = \"0.5.0\"\nedition = \"2021\"\n\n\
         [dependencies]\nalpha = { workspace = true }\n",
    );
    generate_lockfile(root);
    // alpha shipped 0.3.0 elsewhere; beta has never shipped.
    write_released(root, "alpha = \"0.3.0\"\n");
    write_changeset(root, "pr-1", "alpha", "breaking");

    let versions = relman(root, &["versions"]);
    assert!(!versions.status.success(), "a manifest behind must fail");
    let table = String::from_utf8_lossy(&versions.stdout);
    assert!(table.contains("0.3.0 → 0.4.0"), "{table}");
    assert!(table.contains("unreleased → 0.1.0"), "{table}");
    let diagnostics = String::from_utf8_lossy(&versions.stderr);
    assert!(
        diagnostics.contains("`alpha` is at 0.1.0 in its manifest, below its last release 0.3.0"),
        "{diagnostics}"
    );

    relman_ok(root, &["bump"]);
    assert!(read(root, "alpha/Cargo.toml").contains("version = \"0.4.0\""));
    assert!(read(root, "beta/Cargo.toml").contains("version = \"0.1.0\""));
    assert_locked(root);
    relman_ok(root, &["versions"]);
}

/// The release rules are checked on every pull request, with the changesets.
#[test]
fn changeset_check_fails_on_a_broken_release_rule() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path();
    write_fixture_workspace(root);
    git(root, &["init", "-q", "-b", "dev"]);
    commit_all(root, "base");
    relman_ok(root, &["changeset", "check"]);

    // beta names alpha by path and version: `relman bump` would leave that
    // version behind. The change is covered by a changeset, so only the rule
    // fails it.
    git(root, &["checkout", "-q", "-b", "unshared"]);
    write_member(
        root,
        "beta",
        "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\nalpha = { path = \"../alpha\", version = \"0.1.0\" }\n",
    );
    write_changeset(root, "pr-1", "beta", "internal");
    commit_all(root, "name alpha directly");

    let check = relman(root, &["changeset", "check"]);
    assert_eq!(
        check.status.code(),
        Some(1),
        "a broken rule fails the check"
    );
    let diagnostics = String::from_utf8_lossy(&check.stderr);
    assert!(
        diagnostics.contains("`beta` names `alpha` directly"),
        "{diagnostics}"
    );
}

/// A target `relman.toml` marks `publish = false` is versioned but is not in
/// the publish plan, and the two files must agree on it.
#[test]
fn an_unpublished_target_is_versioned_but_not_in_the_publish_plan() {
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path();
    write_fixture_workspace(root);
    write_changeset(root, "pr-1", "alpha", "fix");
    write_changeset(root, "pr-2", "beta", "fix");
    fs::write(
        root.join("relman.toml"),
        "[[target]]\nname = \"alpha\"\npath = \"alpha\"\n\n\
         [[target]]\nname = \"beta\"\npath = \"beta\"\npublish = false\n",
    )
    .expect("write relman.toml");

    // relman.toml says beta is unpublished, its manifest does not.
    let mismatch = relman(root, &["versions"]);
    assert!(!mismatch.status.success());
    assert!(
        String::from_utf8_lossy(&mismatch.stderr).contains("`beta` has publish = false"),
        "{}",
        String::from_utf8_lossy(&mismatch.stderr)
    );

    write_member(
        root,
        "beta",
        "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2021\"\npublish = false\n\n\
         [dependencies]\nalpha = { workspace = true }\n",
    );
    assert!(relman_ok(root, &["versions"]).contains("beta"));
    assert_eq!(relman_ok(root, &["publish-plan"]), "alpha 0.1.1\n");
}

/// Every relman crate root forbids unsafe code.
#[test]
fn every_crate_root_forbids_unsafe_code() {
    let crates_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let roots: Vec<PathBuf> = ["adapters", "cli", "config", "core", "domain"]
        .iter()
        .map(|name| crates_dir.join(name).join("src/lib.rs"))
        .chain(std::iter::once(crates_dir.join("app/src/main.rs")))
        .collect();
    let missing: Vec<String> = roots
        .iter()
        .filter(|root| {
            !fs::read_to_string(root)
                .expect("crate root is readable")
                .contains("#![forbid(unsafe_code)]")
        })
        .map(|root| root.display().to_string())
        .collect();
    assert!(
        missing.is_empty(),
        "crate roots without `#![forbid(unsafe_code)]`:\n{}",
        missing.join("\n")
    );
}
