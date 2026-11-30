use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Command;

use cargo_metadata::{DependencyKind, MetadataCommand};
use relman_core::ports::{Workspace, WorkspaceError};
use relman_core::types::{CrateName, Version};

/// A [`Workspace`] backed by `cargo metadata` over the repo-root manifest.
///
/// Delegating to `cargo metadata` (rather than hand-parsing `Cargo.toml`)
/// resolves `version.workspace` and `workspace.dependencies` inheritance for
/// free, so a crate declaring `version.workspace = true` or
/// `dep = { workspace = true }` still reports its concrete version and
/// requirement. Everything is filtered to the **governed set** — the targets
/// declared in `relman.toml` — so external crates and internal-only members
/// never appear.
pub struct CargoMetadataWorkspace {
    manifest_path: PathBuf,
    governed: BTreeSet<CrateName>,
}

impl CargoMetadataWorkspace {
    /// Root the adapter at `manifest_path` (the repo-root `Cargo.toml`),
    /// restricting results to `governed`.
    pub fn new(manifest_path: PathBuf, governed: BTreeSet<CrateName>) -> Self {
        Self {
            manifest_path,
            governed,
        }
    }

    /// Run `cargo metadata` and return the resolved workspace model.
    fn metadata(&self) -> Result<cargo_metadata::Metadata, WorkspaceError> {
        MetadataCommand::new()
            .manifest_path(&self.manifest_path)
            .exec()
            .map_err(|err| WorkspaceError::Backend {
                message: err.to_string(),
            })
    }

    /// Whether `name` (a raw cargo package name) is a governed target.
    fn governed_name(&self, name: &str) -> Option<CrateName> {
        // Governed names are parsed CrateNames; a raw package name matches iff it
        // parses and is in the set. Parsing cannot widen the set, so this is a
        // pure membership test.
        let parsed = CrateName::parse(name).ok()?;
        self.governed.contains(&parsed).then_some(parsed)
    }

    /// The workspace members that are governed targets, each with its name.
    fn governed_members<'m>(
        &self,
        metadata: &'m cargo_metadata::Metadata,
    ) -> Vec<(CrateName, &'m cargo_metadata::Package)> {
        let members: BTreeSet<_> = metadata.workspace_members.iter().collect();
        metadata
            .packages
            .iter()
            .filter(|package| members.contains(&package.id))
            .filter_map(|package| Some((self.governed_name(&package.name)?, package)))
            .collect()
    }
}

/// The dependency tables of a manifest: the three kinds at the top level and
/// under every `[target.<cfg>]`.
const DEPENDENCY_TABLES: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];

/// The dependency tables directly under `parent`.
fn dependency_tables(parent: &dyn toml_edit::TableLike) -> Vec<&dyn toml_edit::TableLike> {
    DEPENDENCY_TABLES
        .iter()
        .filter_map(|kind| parent.get(kind)?.as_table_like())
        .collect()
}

/// The package names `manifest` depends on other than as `workspace = true`,
/// in any dependency table. A renamed dependency (`package = "…"`) is reported
/// under the package it names.
fn unshared_names(manifest: &toml_edit::DocumentMut) -> Vec<String> {
    let mut tables = dependency_tables(manifest.as_table());
    let per_target = manifest
        .get("target")
        .and_then(toml_edit::Item::as_table_like);
    for (_, target) in per_target.into_iter().flat_map(|targets| targets.iter()) {
        if let Some(target) = target.as_table_like() {
            tables.extend(dependency_tables(target));
        }
    }

    let mut unshared = Vec::new();
    for table in tables {
        for (key, dependency) in table.iter() {
            let spec = dependency.as_table_like();
            let shared = spec
                .and_then(|spec| spec.get("workspace")?.as_bool())
                .unwrap_or(false);
            if shared {
                continue;
            }
            let package = spec
                .and_then(|spec| spec.get("package")?.as_str())
                .unwrap_or(key);
            unshared.push(package.to_owned());
        }
    }
    unshared
}

impl Workspace for CargoMetadataWorkspace {
    fn versions(&self) -> Result<BTreeMap<CrateName, Version>, WorkspaceError> {
        let versions: BTreeMap<CrateName, Version> = self
            .governed_members(&self.metadata()?)
            .into_iter()
            .map(|(name, package)| (name, Version::from_semver(package.version.clone())))
            .collect();

        // Every governed target must be present, or the two manifests drifted.
        for target in &self.governed {
            if !versions.contains_key(target) {
                return Err(WorkspaceError::MissingTarget {
                    crate_name: target.as_str().to_owned(),
                });
            }
        }
        Ok(versions)
    }

    fn internal_deps(&self) -> Result<BTreeMap<CrateName, Vec<CrateName>>, WorkspaceError> {
        let mut edges = BTreeMap::new();
        for (dependent, package) in self.governed_members(&self.metadata()?) {
            // A dependency can appear under several kinds/targets: the set
            // dedups it. Dev dependencies are excluded: they are not part of
            // the crate's published dependency contract.
            let dependencies: BTreeSet<CrateName> = package
                .dependencies
                .iter()
                .filter(|dep| dep.kind != DependencyKind::Development)
                .filter_map(|dep| self.governed_name(&dep.name))
                .filter(|dependency| *dependency != dependent) // never a self-edge
                .collect();
            if !dependencies.is_empty() {
                edges.insert(dependent, dependencies.into_iter().collect());
            }
        }
        Ok(edges)
    }

    fn publishable(&self) -> Result<BTreeMap<CrateName, bool>, WorkspaceError> {
        Ok(self
            .governed_members(&self.metadata()?)
            .into_iter()
            // `publish = false` reaches cargo metadata as an empty registry list
            .map(|(name, package)| {
                let refused = package
                    .publish
                    .as_ref()
                    .is_some_and(|registries| registries.is_empty());
                (name, !refused)
            })
            .collect())
    }

    fn unshared_deps(&self) -> Result<BTreeMap<CrateName, Vec<CrateName>>, WorkspaceError> {
        let mut unshared = BTreeMap::new();
        for (dependent, package) in self.governed_members(&self.metadata()?) {
            let manifest = std::fs::read_to_string(&package.manifest_path)
                .map_err(|err| WorkspaceError::Backend {
                    message: format!("failed to read {}: {err}", package.manifest_path),
                })?
                .parse::<toml_edit::DocumentMut>()
                .map_err(|err| WorkspaceError::Backend {
                    message: format!("failed to parse {}: {err}", package.manifest_path),
                })?;
            let named: BTreeSet<CrateName> = unshared_names(&manifest)
                .into_iter()
                .filter_map(|name| self.governed_name(&name))
                .filter(|dependency| *dependency != dependent)
                .collect();
            if !named.is_empty() {
                unshared.insert(dependent, named.into_iter().collect());
            }
        }
        Ok(unshared)
    }

    fn refresh_lockfile(&self) -> Result<(), WorkspaceError> {
        // `--workspace` rewrites only the members' own lock entries, leaving
        // every third-party pin as it was; `--offline` keeps the refresh from
        // touching the registry, which the member-only update never needs.
        let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
        let output = Command::new(cargo)
            .arg("update")
            .arg("--workspace")
            .arg("--offline")
            .arg("--manifest-path")
            .arg(&self.manifest_path)
            .output()
            .map_err(|err| WorkspaceError::Backend {
                message: format!("failed to run cargo update: {err}"),
            })?;
        if output.status.success() {
            return Ok(());
        }
        Err(WorkspaceError::Backend {
            message: format!(
                "cargo update --workspace failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn name(raw: &str) -> CrateName {
        CrateName::parse(raw).expect("valid crate name")
    }

    /// Write a member crate `<root>/<dir>/{Cargo.toml,src/lib.rs}`.
    fn write_member(root: &Path, dir: &str, manifest: &str) {
        let crate_dir = root.join(dir);
        fs::create_dir_all(crate_dir.join("src")).expect("mkdir");
        fs::write(crate_dir.join("Cargo.toml"), manifest).expect("write manifest");
        fs::write(crate_dir.join("src/lib.rs"), "").expect("write lib");
    }

    /// A tiny path-only workspace (no crates.io deps → `cargo metadata` runs
    /// fully offline): `dependent` 0.5.0 depends on `dependency` 0.3.1 with the
    /// given `req`, plus an ungoverned `internal` crate that must be filtered out.
    fn build_workspace(root: &Path, req: &str) {
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\n\
             members = [\"dependency\", \"dependent\", \"internal\"]\n",
        )
        .expect("write root");

        write_member(
            root,
            "dependency",
            "[package]\nname = \"dependency\"\nversion = \"0.3.1\"\nedition = \"2021\"\n",
        );
        write_member(
            root,
            "dependent",
            &format!(
                "[package]\nname = \"dependent\"\nversion = \"0.5.0\"\nedition = \"2021\"\n\
                 [dependencies]\ndependency = {{ path = \"../dependency\", version = \"{req}\" }}\n"
            ),
        );
        // Not in the governed set; its edge to `dependency` must not appear.
        write_member(
            root,
            "internal",
            "[package]\nname = \"internal\"\nversion = \"0.0.1\"\nedition = \"2021\"\n\
             [dependencies]\ndependency = { path = \"../dependency\", version = \"0.3\" }\n",
        );
    }

    fn adapter(root: &Path) -> CargoMetadataWorkspace {
        CargoMetadataWorkspace::new(
            root.join("Cargo.toml"),
            [name("dependency"), name("dependent")]
                .into_iter()
                .collect(),
        )
    }

    #[test]
    fn reads_governed_versions_only() {
        let tmp = tempfile::tempdir().expect("temp dir");
        build_workspace(tmp.path(), "0.3");
        let versions = adapter(tmp.path()).versions().expect("versions");

        assert_eq!(versions.len(), 2, "ungoverned `internal` must be excluded");
        assert_eq!(
            versions.get(&name("dependency")).map(|v| v.to_string()),
            Some("0.3.1".to_owned())
        );
        assert_eq!(
            versions.get(&name("dependent")).map(|v| v.to_string()),
            Some("0.5.0".to_owned())
        );
    }

    #[test]
    fn reads_internal_dep_edges() {
        let tmp = tempfile::tempdir().expect("temp dir");
        build_workspace(tmp.path(), "0.3");
        let deps = adapter(tmp.path()).internal_deps().expect("edges");

        // Only the governed dependent has an edge; `internal` is filtered out.
        assert_eq!(
            deps.get(&name("dependent")).expect("dependent has edges"),
            &[name("dependency")]
        );
        assert!(
            !deps.contains_key(&name("internal")),
            "ungoverned crate must not appear as a dependent"
        );
    }

    #[test]
    fn a_dev_dependency_is_not_an_edge() {
        let tmp = tempfile::tempdir().expect("temp dir");
        build_workspace(tmp.path(), "0.3");
        write_member(
            tmp.path(),
            "dependent",
            "[package]\nname = \"dependent\"\nversion = \"0.5.0\"\nedition = \"2021\"\n\
             [dev-dependencies]\ndependency = { path = \"../dependency\" }\n",
        );
        let deps = adapter(tmp.path()).internal_deps().expect("edges");
        assert!(!deps.contains_key(&name("dependent")), "{deps:?}");
    }

    #[test]
    fn reads_publish_false_from_the_manifest() {
        let tmp = tempfile::tempdir().expect("temp dir");
        build_workspace(tmp.path(), "0.3");
        write_member(
            tmp.path(),
            "dependency",
            "[package]\nname = \"dependency\"\nversion = \"0.3.1\"\nedition = \"2021\"\n\
             publish = false\n",
        );
        let publishable = adapter(tmp.path()).publishable().expect("publish flags");
        assert_eq!(publishable.get(&name("dependency")), Some(&false));
        assert_eq!(publishable.get(&name("dependent")), Some(&true));
        assert_eq!(publishable.len(), 2, "ungoverned `internal` is excluded");
    }

    /// The fixture names `dependency` by path and version, not through the
    /// workspace: that is the unshared form.
    #[test]
    fn reports_a_dependency_named_outside_the_workspace_table() {
        let tmp = tempfile::tempdir().expect("temp dir");
        build_workspace(tmp.path(), "0.3");
        let unshared = adapter(tmp.path()).unshared_deps().expect("unshared");
        assert_eq!(
            unshared
                .get(&name("dependent"))
                .expect("dependent reported"),
            &[name("dependency")]
        );
        assert!(!unshared.contains_key(&name("dependency")));
    }

    #[test]
    fn unshared_names_cover_every_table_and_skip_workspace_true() {
        let manifest: toml_edit::DocumentMut = "\
[package]
name = \"app\"

[dependencies]
shared = { workspace = true }
dotted.workspace = true
with-features = { workspace = true, features = [\"x\"] }
plain = \"1\"
pathed = { path = \"../pathed\" }
renamed = { package = \"real-name\", path = \"../real\" }

[dev-dependencies]
app = { path = \".\", features = [\"testing\"] }
dev-shared.workspace = true

[build-dependencies]
builder = { version = \"2\" }

[target.'cfg(unix)'.dependencies]
unix-only = { path = \"../unix\" }
unix-shared = { workspace = true }
"
        .parse()
        .expect("valid manifest");

        let mut names = unshared_names(&manifest);
        names.sort();
        assert_eq!(
            names,
            [
                "app",
                "builder",
                "pathed",
                "plain",
                "real-name",
                "unix-only"
            ]
        );
    }

    /// A crate's dev-dependency on itself turns on its own test features. It
    /// cannot be inherited from the workspace, and cargo drops it on publish.
    #[test]
    fn a_dev_dependency_on_itself_is_not_reported() {
        let tmp = tempfile::tempdir().expect("temp dir");
        build_workspace(tmp.path(), "0.3");
        write_member(
            tmp.path(),
            "dependency",
            "[package]\nname = \"dependency\"\nversion = \"0.3.1\"\nedition = \"2021\"\n\
             [features]\ntesting = []\n\
             [dev-dependencies]\ndependency = { path = \".\", features = [\"testing\"] }\n",
        );
        let unshared = adapter(tmp.path()).unshared_deps().expect("unshared");
        assert!(!unshared.contains_key(&name("dependency")), "{unshared:?}");
    }

    /// Every workspace member that a governed target depends on through a
    /// `path` + `version` requirement is published alongside it, so it must be
    /// governed too; otherwise `cargo publish` of the dependent resolves the
    /// requirement against crates.io, where the ungoverned crate is absent or
    /// stale, and nothing in relman notices the gap beforehand.
    #[test]
    fn every_published_dependency_of_a_governed_target_is_governed() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..");
        let config =
            relman_config::load(&repo_root.join("relman.toml")).expect("repo relman.toml loads");
        let governed: BTreeSet<CrateName> = config
            .targets()
            .iter()
            .map(|target| target.name().clone())
            .collect();

        let metadata = MetadataCommand::new()
            .manifest_path(repo_root.join("Cargo.toml"))
            .no_deps()
            .exec()
            .expect("cargo metadata --no-deps over the repo root");
        let members: BTreeSet<_> = metadata.workspace_members.iter().collect();
        let member_names: BTreeSet<&str> = metadata
            .packages
            .iter()
            .filter(|package| members.contains(&package.id))
            .map(|package| package.name.as_str())
            .collect();

        let mut ungoverned: BTreeSet<String> = BTreeSet::new();
        for package in &metadata.packages {
            if !members.contains(&package.id) || !governed.contains(&name(&package.name)) {
                continue;
            }
            for dep in &package.dependencies {
                let published_edge = dep.kind != DependencyKind::Development
                    && dep.path.is_some()
                    && dep.req != semver::VersionReq::STAR;
                if published_edge
                    && member_names.contains(dep.name.as_str())
                    && !governed.contains(&name(&dep.name))
                {
                    ungoverned.insert(format!("{} -> {}", package.name, dep.name));
                }
            }
        }
        assert!(
            ungoverned.is_empty(),
            "governed targets depend on workspace crates relman.toml does not govern:\n{}",
            ungoverned.into_iter().collect::<Vec<_>>().join("\n")
        );
    }

    #[test]
    fn refresh_lockfile_records_a_changed_member_version() {
        let tmp = tempfile::tempdir().expect("temp dir");
        build_workspace(tmp.path(), "0.3");
        let adapter = adapter(tmp.path());
        adapter
            .versions()
            .expect("first metadata run writes Cargo.lock");

        write_member(
            tmp.path(),
            "dependency",
            "[package]\nname = \"dependency\"\nversion = \"0.3.2\"\nedition = \"2021\"\n",
        );
        adapter.refresh_lockfile().expect("refresh succeeds");

        let lock = fs::read_to_string(tmp.path().join("Cargo.lock")).expect("read lock");
        assert!(
            lock.contains("version = \"0.3.2\""),
            "lock not refreshed:\n{lock}"
        );
    }

    #[test]
    fn missing_governed_target_errors() {
        let tmp = tempfile::tempdir().expect("temp dir");
        build_workspace(tmp.path(), "0.3");
        // Govern a crate the workspace does not contain.
        let adapter = CargoMetadataWorkspace::new(
            tmp.path().join("Cargo.toml"),
            [name("dependency"), name("nonexistent")]
                .into_iter()
                .collect(),
        );
        let err = adapter.versions().expect_err("missing target should error");
        assert!(matches!(
            err,
            WorkspaceError::MissingTarget { crate_name } if crate_name == "nonexistent"
        ));
    }
}
