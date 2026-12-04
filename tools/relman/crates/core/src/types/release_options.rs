use crate::types::WorkspacePath;

/// Workspace-wide release options (the `[options]` table of `relman.toml`).
///
/// Every field is a resolved [`WorkspacePath`]; defaults are applied at the
/// config boundary, so by the time an `ReleaseOptions` exists each location is
/// concrete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseOptions {
    changesets_dir: WorkspacePath,
    root_manifest: WorkspacePath,
    workspace_changelog: WorkspacePath,
    consumed_ledger: WorkspacePath,
    released_versions: WorkspacePath,
}

impl ReleaseOptions {
    /// Construct options from already-validated paths.
    pub fn new(
        changesets_dir: WorkspacePath,
        root_manifest: WorkspacePath,
        workspace_changelog: WorkspacePath,
        consumed_ledger: WorkspacePath,
        released_versions: WorkspacePath,
    ) -> Self {
        Self {
            changesets_dir,
            root_manifest,
            workspace_changelog,
            consumed_ledger,
            released_versions,
        }
    }

    /// The release baseline: the last released version of each crate, which
    /// every next version is derived from.
    pub fn released_versions(&self) -> &WorkspacePath {
        &self.released_versions
    }

    /// Directory holding the pending `.changesets/` files.
    pub fn changesets_dir(&self) -> &WorkspacePath {
        &self.changesets_dir
    }

    /// The root manifest carrying `[workspace.dependencies]` pins.
    pub fn root_manifest(&self) -> &WorkspacePath {
        &self.root_manifest
    }

    /// The workspace-level changelog.
    pub fn workspace_changelog(&self) -> &WorkspacePath {
        &self.workspace_changelog
    }

    /// The consumed-UID ledger listing every already-shipped changeset id. CI
    /// refreshes this file from `origin/stable` before a derivation so dedup does
    /// not depend on the per-file `consumed_in` mark having backported to `dev`.
    pub fn consumed_ledger(&self) -> &WorkspacePath {
        &self.consumed_ledger
    }
}
