use std::collections::BTreeMap;

use crate::ports::{Workspace, WorkspaceError};
use crate::types::{CrateName, Version};

/// An in-memory [`Workspace`] built from preset manifest versions and
/// dependency edges.
///
/// Makes derivation and guard tests deterministic and cargo-free: seed each
/// governed crate's manifest version and the `(dependent, dependency)` edges
/// among them, and the service sees exactly that crate graph. Every crate is
/// publishable and names its dependencies through the workspace unless a
/// `with_*` call says otherwise.
#[derive(Default)]
pub struct MapWorkspace {
    versions: BTreeMap<CrateName, Version>,
    internal_deps: BTreeMap<CrateName, Vec<CrateName>>,
    unpublished: Vec<CrateName>,
    unshared_deps: BTreeMap<CrateName, Vec<CrateName>>,
}

impl MapWorkspace {
    /// Build from `versions` (manifest version per governed crate) and `edges`
    /// (`dependent` depends on `dependency`).
    pub fn new(versions: Vec<(CrateName, Version)>, edges: Vec<(CrateName, CrateName)>) -> Self {
        let mut internal_deps: BTreeMap<CrateName, Vec<CrateName>> = BTreeMap::new();
        for (dependent, dependency) in edges {
            internal_deps.entry(dependent).or_default().push(dependency);
        }
        Self {
            versions: versions.into_iter().collect(),
            internal_deps,
            unpublished: Vec::new(),
            unshared_deps: BTreeMap::new(),
        }
    }

    /// Marks `name`'s manifest `publish = false`.
    pub fn with_unpublished(mut self, name: CrateName) -> Self {
        self.unpublished.push(name);
        self
    }

    /// Makes `dependent`'s manifest name `dependency` other than through the
    /// workspace.
    pub fn with_unshared_dep(mut self, dependent: CrateName, dependency: CrateName) -> Self {
        self.unshared_deps
            .entry(dependent)
            .or_default()
            .push(dependency);
        self
    }
}

impl Workspace for MapWorkspace {
    fn versions(&self) -> Result<BTreeMap<CrateName, Version>, WorkspaceError> {
        Ok(self.versions.clone())
    }

    fn internal_deps(&self) -> Result<BTreeMap<CrateName, Vec<CrateName>>, WorkspaceError> {
        Ok(self.internal_deps.clone())
    }

    fn publishable(&self) -> Result<BTreeMap<CrateName, bool>, WorkspaceError> {
        Ok(self
            .versions
            .keys()
            .map(|name| (name.clone(), !self.unpublished.contains(name)))
            .collect())
    }

    fn unshared_deps(&self) -> Result<BTreeMap<CrateName, Vec<CrateName>>, WorkspaceError> {
        Ok(self.unshared_deps.clone())
    }

    fn refresh_lockfile(&self) -> Result<(), WorkspaceError> {
        Ok(())
    }
}
