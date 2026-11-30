use std::sync::Arc;

use relman_config::ReleaseConfig;
use relman_core::ports::{DeriveError, GuardViolation, Guards, ReleasedVersionsStore, Workspace};

/// Checks the release rules changesets do not cover. Implements the
/// [`Guards`] driving port over the [`Workspace`] and
/// [`ReleasedVersionsStore`] driven ports and the loaded [`ReleaseConfig`].
///
/// Each rule is a way a release goes wrong that nothing else notices until
/// `cargo publish` refuses, or does not refuse:
///
/// 1. a manifest below its crate's last release (that release was not merged
///    back);
/// 2. a published crate depending on an unpublished one;
/// 3. a manifest naming a workspace crate other than as `workspace = true`
///    (`relman bump` would leave its requirement behind);
/// 4. `relman.toml` and a crate's manifest disagreeing on `publish`.
pub struct GuardService {
    config: ReleaseConfig,
    workspace: Arc<dyn Workspace>,
    released: Arc<dyn ReleasedVersionsStore>,
}

impl GuardService {
    pub fn new(
        config: ReleaseConfig,
        workspace: Arc<dyn Workspace>,
        released: Arc<dyn ReleasedVersionsStore>,
    ) -> Self {
        Self {
            config,
            workspace,
            released,
        }
    }
}

impl Guards for GuardService {
    fn check(&self) -> Result<Vec<GuardViolation>, DeriveError> {
        let released = self.released.read()?;
        let manifests = self.workspace.versions()?;
        let publishable = self.workspace.publishable()?;
        let internal_deps = self.workspace.internal_deps()?;
        let unshared_deps = self.workspace.unshared_deps()?;

        let mut violations = Vec::new();
        for target in self.config.targets() {
            let name = target.name();

            if let (Some(manifest), Some(last)) = (manifests.get(name), released.get(name))
                && manifest.released() < *last
            {
                violations.push(GuardViolation::BelowBaseline {
                    crate_name: name.clone(),
                    manifest: manifest.clone(),
                    released: last.clone(),
                });
            }

            if let Some(&manifest) = publishable.get(name)
                && manifest != target.publish()
            {
                violations.push(GuardViolation::PublishMismatch {
                    crate_name: name.clone(),
                    declared: target.publish(),
                    manifest,
                });
            }

            if target.publish() {
                for dependency in internal_deps.get(name).into_iter().flatten() {
                    let unpublished = self
                        .config
                        .target_by_name(dependency)
                        .is_some_and(|dependency| !dependency.publish());
                    if unpublished {
                        violations.push(GuardViolation::PublishedDependsOnUnpublished {
                            dependent: name.clone(),
                            dependency: dependency.clone(),
                        });
                    }
                }
            }

            for dependency in unshared_deps.get(name).into_iter().flatten() {
                violations.push(GuardViolation::UnsharedDependency {
                    dependent: name.clone(),
                    dependency: dependency.clone(),
                });
            }
        }
        Ok(violations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use relman_core::mocks::{MapReleasedVersionsStore, MapWorkspace};
    use relman_core::types::{CrateName, ReleaseOptions, Target, Version, WorkspacePath};

    fn name(raw: &str) -> CrateName {
        CrateName::parse(raw).expect("valid crate name")
    }

    fn version(raw: &str) -> Version {
        Version::parse(raw).expect("valid version")
    }

    fn path(raw: &str) -> WorkspacePath {
        WorkspacePath::parse(raw).expect("valid path")
    }

    /// A config of `(name, publish)` targets, in the given order.
    fn config(targets: &[(&str, bool)]) -> ReleaseConfig {
        let options = ReleaseOptions::new(
            path(".changesets"),
            path("Cargo.toml"),
            path("CHANGELOG.md"),
            path(".release/consumed-ledger.toml"),
            path(".release/released-versions.toml"),
        );
        let targets = targets
            .iter()
            .map(|(crate_name, publish)| {
                Target::new(
                    name(crate_name),
                    path(&format!("packages/{crate_name}")),
                    path(&format!("packages/{crate_name}/CHANGELOG.md")),
                    *publish,
                )
            })
            .collect();
        ReleaseConfig::for_test(options, targets)
    }

    fn check(
        targets: &[(&str, bool)],
        workspace: MapWorkspace,
        released: &[(&str, &str)],
    ) -> Vec<GuardViolation> {
        let released = MapReleasedVersionsStore::with_released(
            released
                .iter()
                .map(|(n, v)| (name(n), version(v)))
                .collect(),
        );
        GuardService::new(config(targets), Arc::new(workspace), Arc::new(released))
            .check()
            .expect("the check runs")
    }

    fn manifests(versions: &[(&str, &str)]) -> Vec<(CrateName, Version)> {
        versions
            .iter()
            .map(|(n, v)| (name(n), version(v)))
            .collect()
    }

    #[test]
    fn a_sound_workspace_breaks_no_rule() {
        let workspace = MapWorkspace::new(
            manifests(&[("app", "0.11.0-rc.3"), ("lib", "0.4.0"), ("fresh", "0.1.0")]),
            vec![(name("app"), name("lib")), (name("app"), name("fresh"))],
        );
        let violations = check(
            &[("app", true), ("lib", true), ("fresh", true)],
            workspace,
            // a candidate above the release, a manifest at it, a crate with none
            &[("app", "0.10.2"), ("lib", "0.4.0")],
        );
        assert_eq!(violations, []);
    }

    #[test]
    fn a_manifest_below_its_last_release_is_refused() {
        // 0.10.2 shipped from a branch that was never merged back.
        let workspace = MapWorkspace::new(manifests(&[("app", "0.10.1")]), Vec::new());
        assert_eq!(
            check(&[("app", true)], workspace, &[("app", "0.10.2")]),
            [GuardViolation::BelowBaseline {
                crate_name: name("app"),
                manifest: version("0.10.1"),
                released: version("0.10.2"),
            }]
        );
    }

    #[test]
    fn a_candidate_is_compared_by_the_release_it_is_for() {
        // 0.10.2-rc.1 sorts below 0.10.2, but it is a candidate for 0.10.2
        // itself: not behind it.
        let workspace = MapWorkspace::new(manifests(&[("app", "0.10.2-rc.1")]), Vec::new());
        assert_eq!(check(&[("app", true)], workspace, &[("app", "0.10.2")]), []);
    }

    #[test]
    fn a_published_crate_depending_on_an_unpublished_one_is_refused() {
        let workspace = MapWorkspace::new(
            manifests(&[("app", "0.1.0"), ("private", "0.1.0"), ("tool", "0.1.0")]),
            vec![
                (name("app"), name("private")),
                // unpublished on unpublished is nobody's problem
                (name("tool"), name("private")),
            ],
        )
        .with_unpublished(name("private"))
        .with_unpublished(name("tool"));
        assert_eq!(
            check(
                &[("app", true), ("private", false), ("tool", false)],
                workspace,
                &[]
            ),
            [GuardViolation::PublishedDependsOnUnpublished {
                dependent: name("app"),
                dependency: name("private"),
            }]
        );
    }

    #[test]
    fn a_dependency_named_outside_the_workspace_table_is_refused() {
        let workspace = MapWorkspace::new(
            manifests(&[("app", "0.1.0"), ("lib", "0.1.0")]),
            vec![(name("app"), name("lib"))],
        )
        .with_unshared_dep(name("app"), name("lib"));
        assert_eq!(
            check(&[("app", true), ("lib", true)], workspace, &[]),
            [GuardViolation::UnsharedDependency {
                dependent: name("app"),
                dependency: name("lib"),
            }]
        );
    }

    #[test]
    fn relman_and_the_manifest_disagreeing_on_publish_is_refused_both_ways() {
        let workspace = MapWorkspace::new(
            manifests(&[("said-private", "0.1.0"), ("said-public", "0.1.0")]),
            Vec::new(),
        )
        .with_unpublished(name("said-public"));
        assert_eq!(
            check(
                &[("said-private", false), ("said-public", true)],
                workspace,
                &[]
            ),
            [
                GuardViolation::PublishMismatch {
                    crate_name: name("said-private"),
                    declared: false,
                    manifest: true,
                },
                GuardViolation::PublishMismatch {
                    crate_name: name("said-public"),
                    declared: true,
                    manifest: false,
                },
            ]
        );
    }

    #[test]
    fn every_message_names_the_crate_and_the_fix() {
        let below = GuardViolation::BelowBaseline {
            crate_name: name("app"),
            manifest: version("0.10.1"),
            released: version("0.10.2"),
        };
        assert!(below.message().contains("`app` is at 0.10.1"));
        assert!(below.message().contains("0.10.2"));

        let unshared = GuardViolation::UnsharedDependency {
            dependent: name("app"),
            dependency: name("lib"),
        };
        assert!(unshared.message().contains("lib = { workspace = true }"));
    }
}
