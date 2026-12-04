use std::path::PathBuf;
use std::sync::Arc;

use relman_config::ReleaseConfig;
use relman_core::ports::{ApplyBump, ApplyError, ManifestEditor, Workspace};
use relman_core::types::{CrateName, Version};

/// The `Cargo.toml` file name, joined onto a target's directory to reach its
/// crate manifest.
const MANIFEST_NAME: &str = "Cargo.toml";

/// Writes versions to the workspace manifests. Implements the [`ApplyBump`]
/// driving port over the [`ManifestEditor`] driven port and the loaded
/// [`ReleaseConfig`].
///
/// For every crate given it does two edits:
///
/// 1. sets that crate's `[package] version` in `<target path>/Cargo.toml`;
/// 2. updates the crate's pin in the root manifest's
///    `[workspace.dependencies]` — how a crate's new version reaches its
///    dependents (a crate not centrally pinned is simply skipped).
///
/// It then refreshes the workspace lockfile through the [`Workspace`] port, so
/// the tree it leaves behind passes the `--locked` checks that follow.
///
/// Every referenced crate is resolved against the config *before* any edit, so
/// a version for an unknown target fails without leaving a half-edited tree.
pub struct BumpService<W: Workspace> {
    config: ReleaseConfig,
    editor: Arc<dyn ManifestEditor>,
    workspace: Arc<W>,
}

impl<W: Workspace> BumpService<W> {
    pub fn new(config: ReleaseConfig, editor: Arc<dyn ManifestEditor>, workspace: Arc<W>) -> Self {
        Self {
            config,
            editor,
            workspace,
        }
    }

    /// Resolve `name` to its manifest path, erroring if it is not a declared
    /// target.
    fn manifest_path(&self, name: &CrateName) -> Result<PathBuf, ApplyError> {
        let target = self
            .config
            .target_by_name(name)
            .ok_or_else(|| ApplyError::UnknownTarget {
                crate_name: name.as_str().to_owned(),
            })?;
        Ok(target.path().as_path().join(MANIFEST_NAME))
    }
}

impl<W: Workspace> ApplyBump for BumpService<W> {
    fn apply(&self, versions: &[(CrateName, Version)]) -> Result<(), ApplyError> {
        // Resolve every target up front so an unknown crate aborts before we
        // touch any file.
        let manifests: Vec<PathBuf> = versions
            .iter()
            .map(|(name, _)| self.manifest_path(name))
            .collect::<Result<_, ApplyError>>()?;

        // Set each crate's own `[package] version`.
        for (manifest, (_, version)) in manifests.iter().zip(versions) {
            self.editor.set_package_version(manifest, version)?;
        }

        // Update each crate's central pin (ignoring the "not pinned" result).
        let root_manifest = self.config.options().root_manifest().as_path();
        for (name, version) in versions {
            self.editor
                .set_workspace_dep_version(root_manifest, name, version)?;
        }

        // The manifests now disagree with the lockfile's recorded member
        // versions; bring it back in step so a following `--locked` passes.
        if !versions.is_empty() {
            self.workspace.refresh_lockfile()?;
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use relman_core::mocks::{MapWorkspace, RecordingManifestEditor};
    use relman_core::types::{ReleaseOptions, Target, WorkspacePath};

    fn service(names: &[&str], editor: Arc<RecordingManifestEditor>) -> BumpService<MapWorkspace> {
        BumpService::new(config(names), editor, Arc::new(MapWorkspace::default()))
    }

    fn name(raw: &str) -> CrateName {
        CrateName::parse(raw).expect("valid crate name")
    }

    fn version(raw: &str) -> Version {
        Version::parse(raw).expect("valid version")
    }

    fn path(raw: &str) -> WorkspacePath {
        WorkspacePath::parse(raw).expect("valid path")
    }

    fn target(crate_name: &str) -> Target {
        Target::new(
            name(crate_name),
            path(&format!("packages/{crate_name}")),
            path(&format!("packages/{crate_name}/CHANGELOG.md")),
            true,
        )
    }

    fn config(names: &[&str]) -> ReleaseConfig {
        let options = ReleaseOptions::new(
            path(".changesets"),
            path("Cargo.toml"),
            path("CHANGELOG.md"),
            path(".release/consumed-ledger.toml"),
            path(".release/released-versions.toml"),
        );
        ReleaseConfig::for_test(options, names.iter().map(|n| target(n)).collect())
    }

    #[test]
    fn writes_package_versions_and_root_pins_for_every_crate() {
        let editor = Arc::new(RecordingManifestEditor::new());
        let service = service(&["zaino-state", "zainod"], editor.clone());

        // A release-candidate version is written as given.
        service
            .apply(&[
                (name("zaino-state"), version("0.7.0-rc.3")),
                (name("zainod"), version("0.4.4")),
            ])
            .expect("apply succeeds");

        assert_eq!(
            editor.package_version_calls(),
            vec![
                (
                    PathBuf::from("packages/zaino-state/Cargo.toml"),
                    version("0.7.0-rc.3")
                ),
                (
                    PathBuf::from("packages/zainod/Cargo.toml"),
                    version("0.4.4")
                ),
            ]
        );

        assert_eq!(
            editor.workspace_dep_calls(),
            vec![
                (
                    PathBuf::from("Cargo.toml"),
                    name("zaino-state"),
                    version("0.7.0-rc.3")
                ),
                (
                    PathBuf::from("Cargo.toml"),
                    name("zainod"),
                    version("0.4.4")
                ),
            ]
        );
    }

    #[test]
    fn no_versions_edit_nothing() {
        let editor = Arc::new(RecordingManifestEditor::new());
        let service = service(&["zaino-state"], editor.clone());
        service.apply(&[]).expect("apply succeeds");
        assert!(editor.package_version_calls().is_empty());
        assert!(editor.workspace_dep_calls().is_empty());
    }

    #[test]
    fn a_version_for_an_unknown_target_errors_before_any_edit() {
        let editor = Arc::new(RecordingManifestEditor::new());
        let service = service(&["zaino-state"], editor.clone());

        let err = service
            .apply(&[
                (name("zaino-state"), version("0.7.0")),
                (name("zaino-proto"), version("0.3.1")),
            ])
            .expect_err("unknown target should error");
        assert!(matches!(
            err,
            ApplyError::UnknownTarget { crate_name } if crate_name == "zaino-proto"
        ));
        assert!(editor.package_version_calls().is_empty());
        assert!(editor.workspace_dep_calls().is_empty());
    }
}
