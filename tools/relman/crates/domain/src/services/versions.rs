use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use relman_config::ReleaseConfig;
use relman_core::ports::{ChangesetStore, DeriveError, ReleasedVersionsStore, Versions, Workspace};
use relman_core::types::{
    Bump, BumpTable, ChangeKind, Changeset, ChangesetError, ConsumedLedger, CrateBump, CrateName,
    ReleasedVersions, StoredChangeset, Version,
};

use super::entries::unshipped_entries;

/// Derives the per-crate version [`BumpTable`] from the release baseline, the
/// accumulated changesets and the workspace crate graph. Implements the
/// [`Versions`] driving port over the [`ChangesetStore`],
/// [`ReleasedVersionsStore`] and [`Workspace`] driven ports and the loaded
/// [`ReleaseConfig`].
///
/// The derivation is deterministic and read-only over the *whole* `.changesets/`
/// set (it never consumes or clears). Every version is counted from the
/// baseline, never from a manifest, so a manifest left behind by an unmerged
/// release, or carrying a release-candidate suffix, changes nothing:
///
/// 1. **First releases** — a target the baseline does not hold takes `0.1.0`,
///    whatever its changesets say.
/// 2. **Direct bumps** — group every `[[changes]]` entry by crate, take the
///    highest [`ChangeKind`], and map it to a [`Bump`] against the crate's
///    released version (applying the pre-1.0 relaxation).
/// 3. **Transitive bumps** — to a fixpoint, a released dependent was published
///    requiring each dependency at its released version (`^x.y.z`). When a
///    dependency's next version falls outside that, or the dependency is
///    first released now, the dependent's manifest must change, forcing at
///    least a `Patch` bump.
pub struct VersionService {
    config: ReleaseConfig,
    store: Arc<dyn ChangesetStore>,
    workspace: Arc<dyn Workspace>,
    released: Arc<dyn ReleasedVersionsStore>,
    /// The already-shipped changeset ids to exclude, on top of the per-file
    /// `consumed_in` mark. A pure derivation input, loaded once at the CLI
    /// boundary and held here so the service stays unit-testable in memory.
    ledger: ConsumedLedger,
}

/// The direct-bump inputs collected from the changeset set, per crate: the
/// highest kind seen, and the descriptions (in encounter order) that become
/// changelog reasons.
#[derive(Default)]
struct DirectInputs {
    highest_kind: BTreeMap<CrateName, ChangeKind>,
    reasons: BTreeMap<CrateName, Vec<String>>,
}

impl VersionService {
    pub fn new(
        config: ReleaseConfig,
        store: Arc<dyn ChangesetStore>,
        workspace: Arc<dyn Workspace>,
        released: Arc<dyn ReleasedVersionsStore>,
        ledger: ConsumedLedger,
    ) -> Self {
        Self {
            config,
            store,
            workspace,
            released,
            ledger,
        }
    }

    /// A service released at every version `workspace`'s manifests carry: a
    /// repository whose last release is merged and that has cut no candidate.
    #[cfg(test)]
    pub(crate) fn released_as_manifests<W: Workspace + 'static>(
        config: ReleaseConfig,
        store: Arc<dyn ChangesetStore>,
        workspace: Arc<W>,
        ledger: ConsumedLedger,
    ) -> Self {
        let released = workspace.versions().expect("mock versions");
        let released = relman_core::mocks::MapReleasedVersionsStore::with_released(
            released.into_iter().collect(),
        );
        Self::new(config, store, workspace, Arc::new(released), ledger)
    }

    /// Whether `name` is a governed target declared in `relman.toml`.
    fn is_target(&self, name: &CrateName) -> bool {
        self.config.target_by_name(name).is_some()
    }

    /// Folds each unshipped entry into per-crate highest kind + reasons
    /// - entry naming a non-target crate = hard error
    fn collect_direct(&self) -> Result<DirectInputs, DeriveError> {
        let mut inputs = DirectInputs::default();
        for entry in unshipped_entries(self.store.as_ref(), &self.ledger)? {
            let name = entry.crate_name();
            if !self.is_target(name) {
                return Err(DeriveError::UnknownTarget {
                    crate_name: name.as_str().to_owned(),
                });
            }
            inputs
                .highest_kind
                .entry(name.clone())
                .and_modify(|k| *k = (*k).max(entry.kind()))
                .or_insert(entry.kind());
            inputs
                .reasons
                .entry(name.clone())
                .or_default()
                .push(entry.description().as_str().to_owned());
        }
        Ok(inputs)
    }

    /// The next version `name` takes under `chosen`, if it is released at all.
    fn next_version(
        name: &CrateName,
        chosen: &BTreeMap<CrateName, Bump>,
        released: &ReleasedVersions,
    ) -> Option<Version> {
        let bump = chosen.get(name)?;
        Some(match released.get(name) {
            Some(current) => bump.apply(current),
            None => Bump::first_release(),
        })
    }

    /// Why a released dependent of `dependency` must be released again, if it
    /// must: its published manifest requires `dependency` at its released
    /// version, which `dependency`'s next version no longer satisfies, or
    /// names no version of it at all because it was never released.
    fn crossing(
        dependency: &CrateName,
        chosen: &BTreeMap<CrateName, Bump>,
        released: &ReleasedVersions,
    ) -> Option<String> {
        let next = Self::next_version(dependency, chosen, released)?;
        let Some(current) = released.get(dependency) else {
            return Some(format!(
                "dependency `{dependency}` is first released, at {next}"
            ));
        };
        let requirement = current.compatible_requirement();
        (!requirement.matches(next.as_semver())).then(|| {
            format!(
                "dependency `{dependency}` {current}→{next} crossed the requirement `{requirement}`"
            )
        })
    }

    /// Grow `chosen` to a fixpoint: every released dependent a dependency's
    /// next version [crosses](Self::crossing) gains at least a `Patch`. Since
    /// `Patch` is the minimum bump, this only ever *adds* crates — it never
    /// lowers an existing (possibly larger) bump.
    fn apply_transitive(
        chosen: &mut BTreeMap<CrateName, Bump>,
        internal_deps: &BTreeMap<CrateName, Vec<CrateName>>,
        released: &ReleasedVersions,
    ) {
        loop {
            let mut changed = false;
            for (dependent, dependencies) in internal_deps {
                if chosen.contains_key(dependent) {
                    continue; // Already bumping; a crossing cannot lower it.
                }
                if dependencies
                    .iter()
                    .any(|dependency| Self::crossing(dependency, chosen, released).is_some())
                {
                    chosen.insert(dependent.clone(), Bump::Patch);
                    changed = true;
                }
            }
            if !changed {
                return;
            }
        }
    }

    /// Explain each transitive crossing, for every released dependent that
    /// bumps. Runs after the fixpoint so every referenced next version is
    /// final. A first release needs no explanation beyond being one.
    fn transitive_reasons(
        chosen: &BTreeMap<CrateName, Bump>,
        internal_deps: &BTreeMap<CrateName, Vec<CrateName>>,
        released: &ReleasedVersions,
    ) -> BTreeMap<CrateName, Vec<String>> {
        let mut reasons: BTreeMap<CrateName, Vec<String>> = BTreeMap::new();
        for (dependent, dependencies) in internal_deps {
            if !chosen.contains_key(dependent) || released.get(dependent).is_none() {
                continue;
            }
            for dependency in dependencies {
                if let Some(reason) = Self::crossing(dependency, chosen, released) {
                    reasons.entry(dependent.clone()).or_default().push(reason);
                }
            }
        }
        reasons
    }
}

impl Versions for VersionService {
    fn derive(&self) -> Result<BumpTable, DeriveError> {
        let released = self.released.read()?;
        let internal_deps = self.workspace.internal_deps()?;
        let direct = self.collect_direct()?;

        // A target with no release is first released; a released one bumps by
        // its highest kind, counted from its released version.
        let mut chosen: BTreeMap<CrateName, Bump> = BTreeMap::new();
        for target in self.config.targets() {
            let name = target.name();
            match (released.get(name), direct.highest_kind.get(name)) {
                (None, _) => {
                    chosen.insert(name.clone(), Bump::First);
                }
                (Some(current), Some(kind)) => {
                    chosen.insert(name.clone(), Bump::from_kind(*kind, current));
                }
                (Some(_), None) => {}
            }
        }

        Self::apply_transitive(&mut chosen, &internal_deps, &released);
        let transitive = Self::transitive_reasons(&chosen, &internal_deps, &released);

        // Assemble in config-target order, only crates that are released.
        // Reasons are direct descriptions first, then transitive explanations.
        let mut bumps = Vec::new();
        for target in self.config.targets() {
            let name = target.name();
            let Some(bump) = chosen.get(name) else {
                continue;
            };
            let mut reasons = direct.reasons.get(name).cloned().unwrap_or_default();
            if let Some(extra) = transitive.get(name) {
                reasons.extend(extra.iter().cloned());
            }
            bumps.push(match released.get(name) {
                Some(current) => CrateBump::new(
                    name.clone(),
                    current.clone(),
                    bump.apply(current),
                    *bump,
                    reasons,
                ),
                None => CrateBump::first_release(name.clone(), reasons),
            });
        }
        Ok(BumpTable::new(bumps))
    }

    fn release_versions(
        &self,
        table: &BumpTable,
    ) -> Result<Vec<(CrateName, Version)>, DeriveError> {
        let released = self.released.read()?;
        self.config
            .targets()
            .iter()
            .map(|target| {
                let name = target.name();
                table
                    .get(name)
                    .map(CrateBump::next)
                    .or_else(|| released.get(name))
                    .map(|version| (name.clone(), version.clone()))
                    .ok_or_else(|| DeriveError::MissingVersion {
                        crate_name: name.as_str().to_owned(),
                    })
            })
            .collect()
    }

    fn record_release(&self, table: &BumpTable) -> Result<(), DeriveError> {
        let mut released = self.released.read()?;
        for bump in table.bumps() {
            released.record(bump.crate_name().clone(), bump.next().released());
        }
        self.released.write(&released)?;
        Ok(())
    }

    fn unfilled_templates(&self) -> Result<Vec<PathBuf>, DeriveError> {
        let mut slugs = self.store.list()?;
        slugs.sort_by(|a, b| a.as_str().cmp(b.as_str()));

        let changesets_dir = self.config.options().changesets_dir().as_path();
        let mut unfilled = Vec::new();
        for slug in &slugs {
            let raw = self.store.read(slug)?;
            // A shipped changeset is historical provenance, never a "you left a
            // template unfilled" warning — even if consume stamped a still-empty
            // template. Both the in-file mark and the id read without validating
            // the body, so a ledgered-but-unmarked template is skipped too.
            if matches!(StoredChangeset::consumed_marker(&raw), Ok(Some(_))) {
                continue;
            }
            if let Ok(Some(id)) = StoredChangeset::id_marker(&raw)
                && self.ledger.contains(&id)
            {
                continue;
            }
            // Only the genuine empty-document state counts. A malformed
            // changeset is deliberately excluded here: it is `derive`'s hard
            // error to raise, not a skippable template.
            if matches!(Changeset::parse_toml(&raw), Err(ChangesetError::Unfilled)) {
                unfilled.push(changesets_dir.join(slug.file_name()));
            }
        }
        Ok(unfilled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use relman_core::mocks::{MapChangesetStore, MapReleasedVersionsStore, MapWorkspace};
    use relman_core::ports::{ChangesetStore, ReleasedVersionsStore};
    use relman_core::types::{
        ConsumedLedger, CycleId, ReleaseOptions, Slug, Target, Uid, WorkspacePath,
    };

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

    /// A config governing exactly `names`, in the given order.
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

    fn store_with(entries: &[(&str, &str)]) -> Arc<MapChangesetStore> {
        let store = MapChangesetStore::new();
        for (slug, toml) in entries {
            store
                .write(&Slug::parse(slug).expect("valid slug"), toml)
                .expect("seed store");
        }
        Arc::new(store)
    }

    fn service(
        names: &[&str],
        store: Arc<dyn ChangesetStore>,
        workspace: MapWorkspace,
    ) -> VersionService {
        service_with_ledger(names, store, workspace, ConsumedLedger::default())
    }

    /// As [`service`], but with a pre-populated consumed-UID ledger.
    fn service_with_ledger(
        names: &[&str],
        store: Arc<dyn ChangesetStore>,
        workspace: MapWorkspace,
        ledger: ConsumedLedger,
    ) -> VersionService {
        VersionService::released_as_manifests(config(names), store, Arc::new(workspace), ledger)
    }

    /// As [`service`], but released at `released` whatever the manifests carry.
    fn service_released_at(
        names: &[&str],
        store: Arc<dyn ChangesetStore>,
        workspace: MapWorkspace,
        released: &[(&str, &str)],
    ) -> (VersionService, Arc<MapReleasedVersionsStore>) {
        let baseline = Arc::new(MapReleasedVersionsStore::with_released(
            released
                .iter()
                .map(|(n, v)| (name(n), version(v)))
                .collect(),
        ));
        let service = VersionService::new(
            config(names),
            store,
            Arc::new(workspace),
            baseline.clone(),
            ConsumedLedger::default(),
        );
        (service, baseline)
    }

    const BREAKING_STATE: &str =
        "[[changes]]\ncrate=\"zaino-state\"\nkind=\"breaking\"\ndescription=\"x\"\n";

    fn uid(raw: &str) -> Uid {
        Uid::parse(raw).expect("valid test uid")
    }

    fn cycle(raw: &str) -> CycleId {
        CycleId::parse(raw).expect("valid test cycle id")
    }

    /// A workspace with the given `(crate, current-version)` pairs and no edges.
    fn workspace(versions: &[(&str, &str)]) -> MapWorkspace {
        MapWorkspace::new(
            versions
                .iter()
                .map(|(n, v)| (name(n), version(v)))
                .collect(),
            Vec::new(),
        )
    }

    #[test]
    fn pre_1_0_breaking_bumps_minor() {
        let store = store_with(&[(
            "a",
            "[[changes]]\ncrate=\"zaino-state\"\nkind=\"breaking\"\ndescription=\"x\"\n",
        )]);
        let svc = service(
            &["zaino-state"],
            store,
            workspace(&[("zaino-state", "0.3.1")]),
        );
        let table = svc.derive().expect("derives");

        let bump = table.get(&name("zaino-state")).expect("bumps");
        assert_eq!(bump.current(), Some(&version("0.3.1")));
        assert_eq!(bump.next(), &version("0.4.0"));
        assert_eq!(bump.bump(), Bump::Minor);
        assert_eq!(bump.reasons(), ["x"]);
    }

    #[test]
    fn pre_1_0_feature_and_fix_and_internal_bump_patch() {
        for kind in ["feature", "fix", "internal"] {
            let toml =
                format!("[[changes]]\ncrate=\"zaino-state\"\nkind=\"{kind}\"\ndescription=\"x\"\n");
            let store = store_with(&[("a", &toml)]);
            let svc = service(
                &["zaino-state"],
                store,
                workspace(&[("zaino-state", "0.3.1")]),
            );
            let table = svc.derive().expect("derives");
            let bump = table.get(&name("zaino-state")).expect("bumps");
            assert_eq!(bump.next(), &version("0.3.2"), "kind {kind}");
            assert_eq!(bump.bump(), Bump::Patch, "kind {kind}");
        }
    }

    #[test]
    fn post_1_0_breaking_and_feature() {
        let breaking = store_with(&[(
            "a",
            "[[changes]]\ncrate=\"zainod\"\nkind=\"breaking\"\ndescription=\"x\"\n",
        )]);
        let svc = service(&["zainod"], breaking, workspace(&[("zainod", "1.2.0")]));
        assert_eq!(
            svc.derive()
                .expect("derives")
                .get(&name("zainod"))
                .expect("bumps")
                .next(),
            &version("2.0.0")
        );

        let feature = store_with(&[(
            "a",
            "[[changes]]\ncrate=\"zainod\"\nkind=\"feature\"\ndescription=\"x\"\n",
        )]);
        let svc = service(&["zainod"], feature, workspace(&[("zainod", "1.2.0")]));
        assert_eq!(
            svc.derive()
                .expect("derives")
                .get(&name("zainod"))
                .expect("bumps")
                .next(),
            &version("1.3.0")
        );
    }

    #[test]
    fn highest_kind_wins_across_entries() {
        // A fix and a breaking on the same crate resolve to the breaking bump.
        let toml = "\
[[changes]]
crate=\"zaino-state\"
kind=\"fix\"
description=\"a fix\"

[[changes]]
crate=\"zaino-state\"
kind=\"breaking\"
description=\"a break\"
";
        let store = store_with(&[("a", toml)]);
        let svc = service(
            &["zaino-state"],
            store,
            workspace(&[("zaino-state", "0.3.1")]),
        );
        let table = svc.derive().expect("derives");
        let bump = table.get(&name("zaino-state")).expect("bumps");
        assert_eq!(bump.bump(), Bump::Minor);
        assert_eq!(bump.next(), &version("0.4.0"));
        // Both descriptions are kept as reasons.
        assert_eq!(bump.reasons(), ["a fix", "a break"]);
    }

    #[test]
    fn empty_changeset_contributes_nothing() {
        let store = store_with(&[("a", "[empty]\nreason=\"comment-only\"\n")]);
        let svc = service(
            &["zaino-state"],
            store,
            workspace(&[("zaino-state", "0.3.1")]),
        );
        let table = svc.derive().expect("derives");
        assert!(table.is_empty(), "empty changeset should not bump anything");
    }

    #[test]
    fn consumed_changeset_contributes_nothing() {
        // A released changeset lingering in `.changesets/` (stamped `consumed_in`)
        // must not bump anything, while a pending sibling still does. This is the
        // self-defending property: aggregation filters the consumed set out.
        let store = store_with(&[
            (
                "consumed",
                "consumed_in = \"cycle-0\"\n[[changes]]\ncrate=\"zaino-state\"\nkind=\"breaking\"\ndescription=\"already released\"\n",
            ),
            (
                "pending",
                "[[changes]]\ncrate=\"zaino-state\"\nkind=\"fix\"\ndescription=\"new fix\"\n",
            ),
        ]);
        let svc = service(
            &["zaino-state"],
            store,
            workspace(&[("zaino-state", "0.3.1")]),
        );
        let table = svc.derive().expect("derives");
        let bump = table.get(&name("zaino-state")).expect("bumps");
        // Only the pending fix counts: a patch, not the consumed breaking's minor.
        assert_eq!(bump.bump(), Bump::Patch);
        assert_eq!(bump.next(), &version("0.3.2"));
        assert_eq!(bump.reasons(), ["new fix"]);
    }

    #[test]
    fn ledgered_changeset_contributes_nothing_even_without_an_in_file_mark() {
        // A changeset that is *not* stamped `consumed_in` but whose id the ledger
        // records as already-shipped must be excluded exactly as a consumed one —
        // this is the backport-independent dedup. A pending sibling still bumps.
        const SHIPPED_UID: &str = "018f4e0a-7b2c-7c3d-8e4f-1a2b3c4d5e6f";
        let store = store_with(&[
            (
                "shipped",
                &format!(
                    "id = \"{SHIPPED_UID}\"\n[[changes]]\ncrate=\"zaino-state\"\nkind=\"breaking\"\ndescription=\"already shipped\"\n"
                ),
            ),
            (
                "pending",
                "[[changes]]\ncrate=\"zaino-state\"\nkind=\"fix\"\ndescription=\"new fix\"\n",
            ),
        ]);
        let mut ledger = ConsumedLedger::default();
        ledger.insert(
            uid(SHIPPED_UID),
            cycle("cycle-0"),
            Some("shipped".to_owned()),
        );

        let svc = service_with_ledger(
            &["zaino-state"],
            store,
            workspace(&[("zaino-state", "0.3.1")]),
            ledger,
        );
        let table = svc.derive().expect("derives");
        let bump = table.get(&name("zaino-state")).expect("bumps");
        // Only the pending fix counts: a patch, not the ledgered breaking's minor.
        assert_eq!(bump.bump(), Bump::Patch);
        assert_eq!(bump.next(), &version("0.3.2"));
        assert_eq!(bump.reasons(), ["new fix"]);
    }

    #[test]
    fn a_fully_consumed_set_bumps_nothing_and_reports_no_unfilled() {
        let store = store_with(&[(
            "consumed",
            "consumed_in = \"cycle-0\"\n[[changes]]\ncrate=\"zaino-state\"\nkind=\"breaking\"\ndescription=\"released\"\n",
        )]);
        let svc = service(
            &["zaino-state"],
            store,
            workspace(&[("zaino-state", "0.3.1")]),
        );
        assert!(svc.derive().expect("derives").is_empty());
        assert!(svc.unfilled_templates().expect("scan").is_empty());
    }

    #[test]
    fn unfilled_template_is_skipped_and_reported() {
        // A comments-only file: the scaffold `changeset new` writes, left
        // unedited. It must not fail the derivation, must contribute no bump,
        // and must be reported by `unfilled_templates` (by its `.changesets`
        // path) so the CLI can warn.
        let store = store_with(&[("velvet-pebble", "# just a comment, not yet filled in\n")]);
        let svc = service(
            &["zaino-state"],
            store,
            workspace(&[("zaino-state", "0.3.1")]),
        );

        let table = svc.derive().expect("derive tolerates an unfilled template");
        assert!(table.is_empty(), "an unfilled template contributes no bump");

        let unfilled = svc.unfilled_templates().expect("scan succeeds");
        assert_eq!(
            unfilled,
            vec![std::path::PathBuf::from(".changesets/velvet-pebble.toml")]
        );
    }

    #[test]
    fn malformed_changeset_still_errors_and_is_not_reported_unfilled() {
        // Both [[changes]] and [empty] present: malformed, not unfilled. It must
        // still hard-error through derive, and must NOT appear in the unfilled
        // scan.
        let store = store_with(&[(
            "broken",
            "[[changes]]\ncrate=\"zaino-state\"\nkind=\"fix\"\ndescription=\"x\"\n[empty]\nreason=\"y\"\n",
        )]);
        let svc = service(
            &["zaino-state"],
            store,
            workspace(&[("zaino-state", "0.3.1")]),
        );

        assert!(matches!(
            svc.derive(),
            Err(DeriveError::ChangesetParse { .. })
        ));
        assert!(
            svc.unfilled_templates().expect("scan succeeds").is_empty(),
            "a malformed changeset is not an unfilled template"
        );
    }

    #[test]
    fn no_changesets_bumps_nothing() {
        let store: Arc<dyn ChangesetStore> = Arc::new(MapChangesetStore::new());
        let svc = service(
            &["zaino-state"],
            store,
            workspace(&[("zaino-state", "0.3.1")]),
        );
        assert!(svc.derive().expect("derives").is_empty());
    }

    #[test]
    fn transitive_patch_flows_to_dependents_but_stops_at_a_compatible_version() {
        // A(0.3.1) breaking -> 0.4.0. B was published requiring A ^0.3.1, which
        // 0.4.0 escapes -> B patches to 0.5.1. C was published requiring B
        // ^0.5.0, which 0.5.1 satisfies -> C is not released. D depends on E,
        // which only patches -> D is not released either.
        let store = store_with(&[
            (
                "a",
                "[[changes]]\ncrate=\"zaino-state\"\nkind=\"breaking\"\ndescription=\"break A\"\n",
            ),
            (
                "e",
                "[[changes]]\ncrate=\"e\"\nkind=\"fix\"\ndescription=\"fix E\"\n",
            ),
        ]);
        let edges = vec![
            (name("b"), name("zaino-state")),
            (name("c"), name("b")),
            (name("d"), name("e")),
        ];
        let workspace = MapWorkspace::new(
            vec![
                (name("zaino-state"), version("0.3.1")),
                (name("b"), version("0.5.0")),
                (name("c"), version("0.2.0")),
                (name("d"), version("0.1.0")),
                (name("e"), version("0.6.0")),
            ],
            edges,
        );
        let svc = service(&["zaino-state", "b", "c", "d", "e"], store, workspace);
        let table = svc.derive().expect("derives");

        // A: direct breaking -> minor.
        let a = table.get(&name("zaino-state")).expect("A bumps");
        assert_eq!(a.next(), &version("0.4.0"));

        // B: transitive patch (0.4.0 escaped ^0.3.1).
        let b = table.get(&name("b")).expect("B bumps");
        assert_eq!(b.bump(), Bump::Patch);
        assert_eq!(b.next(), &version("0.5.1"));
        assert_eq!(b.reasons().len(), 1);
        assert!(b.reasons()[0].contains("`zaino-state` 0.3.1→0.4.0"));
        assert!(b.reasons()[0].contains("`^0.3.1`"));

        // C and D: their dependency's next version is still compatible.
        assert!(table.get(&name("c")).is_none(), "C should not bump");
        assert!(table.get(&name("d")).is_none(), "D should not bump");
        assert_eq!(
            table.get(&name("e")).expect("E bumps").next(),
            &version("0.6.1")
        );
    }

    #[test]
    fn a_dependents_patch_reaches_its_own_dependents_when_it_crosses() {
        // A patch is compatible with the version before it except on the 0.0.x
        // line, where every release is its own compatibility range: there B's
        // transitive patch crosses C's requirement in turn.
        let store = store_with(&[("a", BREAKING_STATE)]);
        let workspace = MapWorkspace::new(
            vec![
                (name("zaino-state"), version("0.3.1")),
                (name("b"), version("0.0.4")),
                (name("c"), version("0.2.0")),
            ],
            vec![(name("b"), name("zaino-state")), (name("c"), name("b"))],
        );
        let svc = service(&["zaino-state", "b", "c"], store, workspace);
        let table = svc.derive().expect("derives");

        assert_eq!(
            table.get(&name("b")).expect("B bumps").next(),
            &version("0.0.5")
        );
        let c = table.get(&name("c")).expect("C bumps");
        assert_eq!(c.next(), &version("0.2.1"));
        assert!(c.reasons()[0].contains("`b` 0.0.4→0.0.5"));
    }

    #[test]
    fn a_crate_never_released_takes_0_1_0_whatever_its_changesets_say() {
        // `fresh` carries a breaking changeset and a manifest already at 0.2.0;
        // `quiet` has no changeset at all. Neither is in the baseline.
        let store = store_with(&[(
            "a",
            "[[changes]]\ncrate=\"fresh\"\nkind=\"breaking\"\ndescription=\"new crate\"\n",
        )]);
        let workspace = MapWorkspace::new(
            vec![
                (name("fresh"), version("0.2.0")),
                (name("quiet"), version("0.3.0")),
            ],
            Vec::new(),
        );
        let (svc, _) = service_released_at(&["fresh", "quiet"], store, workspace, &[]);
        let table = svc.derive().expect("derives");

        for crate_name in ["fresh", "quiet"] {
            let bump = table.get(&name(crate_name)).expect("first released");
            assert_eq!(bump.current(), None, "{crate_name}");
            assert_eq!(bump.next(), &version("0.1.0"), "{crate_name}");
            assert_eq!(bump.bump(), Bump::First, "{crate_name}");
        }
        assert_eq!(
            table.get(&name("fresh")).expect("bumps").reasons(),
            ["new crate"]
        );
    }

    #[test]
    fn a_released_dependent_of_a_first_release_is_released_again() {
        let store: Arc<dyn ChangesetStore> = Arc::new(MapChangesetStore::new());
        let workspace = MapWorkspace::new(
            vec![
                (name("old"), version("0.4.0")),
                (name("fresh"), version("0.1.0")),
            ],
            vec![(name("old"), name("fresh"))],
        );
        let (svc, _) =
            service_released_at(&["old", "fresh"], store, workspace, &[("old", "0.4.0")]);
        let table = svc.derive().expect("derives");

        let old = table.get(&name("old")).expect("old bumps");
        assert_eq!(old.next(), &version("0.4.1"));
        assert_eq!(
            old.reasons(),
            ["dependency `fresh` is first released, at 0.1.0"]
        );
    }

    /// The defect this derivation replaced: a release was cut from a branch
    /// and never merged back, so the manifests sat one release behind what
    /// shipped, and the next release reused shipped version numbers. The
    /// manifests are not an input, so the answer is counted from what shipped.
    #[test]
    fn manifests_a_release_behind_the_baseline_do_not_move_the_answer() {
        let store = store_with(&[("a", BREAKING_STATE)]);
        let behind = workspace(&[("zaino-state", "0.10.1")]);
        let (svc, _) = service_released_at(
            &["zaino-state"],
            store,
            behind,
            &[("zaino-state", "0.11.0")],
        );
        let bump = svc.derive().expect("derives");
        let bump = bump.get(&name("zaino-state")).expect("bumps");
        assert_eq!(bump.current(), Some(&version("0.11.0")));
        assert_eq!(bump.next(), &version("0.12.0"));
    }

    /// A release candidate writes `<next>-rc.N` to the manifests. Deriving
    /// again, with more changesets or none, counts from the same baseline: the
    /// target stays the same or rises, and is never bumped a second time.
    #[test]
    fn a_release_candidate_in_the_manifests_is_not_bumped_again() {
        let fix = "[[changes]]\ncrate=\"zaino-state\"\nkind=\"fix\"\ndescription=\"y\"\n";
        let at_rc = || workspace(&[("zaino-state", "0.4.0-rc.3")]);
        let released = [("zaino-state", "0.3.1")];

        let (svc, _) = service_released_at(
            &["zaino-state"],
            store_with(&[("a", BREAKING_STATE)]),
            at_rc(),
            &released,
        );
        let same = svc.derive().expect("derives");
        assert_eq!(
            same.get(&name("zaino-state")).expect("bumps").next(),
            &version("0.4.0")
        );

        let (svc, _) = service_released_at(
            &["zaino-state"],
            store_with(&[("a", BREAKING_STATE), ("b", fix)]),
            at_rc(),
            &released,
        );
        let with_more = svc.derive().expect("derives");
        assert_eq!(
            with_more.get(&name("zaino-state")).expect("bumps").next(),
            &version("0.4.0"),
            "a fix after the candidate does not move a minor bump"
        );
    }

    #[test]
    fn release_versions_cover_every_target_bumping_or_not() {
        let store = store_with(&[("a", BREAKING_STATE)]);
        let workspace = MapWorkspace::new(
            vec![
                (name("zaino-state"), version("0.3.1")),
                (name("still"), version("0.9.0")),
                (name("fresh"), version("0.2.0")),
            ],
            Vec::new(),
        );
        let (svc, _) = service_released_at(
            &["zaino-state", "still", "fresh"],
            store,
            workspace,
            &[("zaino-state", "0.3.1"), ("still", "0.2.0")],
        );
        let table = svc.derive().expect("derives");
        assert_eq!(
            svc.release_versions(&table).expect("covers every target"),
            vec![
                (name("zaino-state"), version("0.4.0")),
                // not bumping: back to what it was released at, whatever its
                // manifest says
                (name("still"), version("0.2.0")),
                (name("fresh"), version("0.1.0")),
            ]
        );
    }

    #[test]
    fn recording_a_release_moves_the_baseline_and_the_next_cycle_counts_from_it() {
        let store = store_with(&[("a", BREAKING_STATE)]);
        let (svc, baseline) = service_released_at(
            &["zaino-state", "still"],
            store.clone(),
            workspace(&[("zaino-state", "0.3.1"), ("still", "0.2.0")]),
            &[("zaino-state", "0.3.1"), ("still", "0.2.0")],
        );
        let table = svc.derive().expect("derives");
        svc.record_release(&table).expect("records");

        let recorded = baseline.read().expect("reads");
        assert_eq!(recorded.get(&name("zaino-state")), Some(&version("0.4.0")));
        assert_eq!(recorded.get(&name("still")), Some(&version("0.2.0")));

        // the same changeset still pending would now count from 0.4.0
        let again = svc.derive().expect("derives");
        assert_eq!(
            again.get(&name("zaino-state")).expect("bumps").next(),
            &version("0.5.0")
        );
    }

    #[test]
    fn recording_a_release_candidate_table_records_the_release_it_is_for() {
        let store = store_with(&[("a", BREAKING_STATE)]);
        let (svc, baseline) = service_released_at(
            &["zaino-state"],
            store,
            workspace(&[("zaino-state", "0.3.1")]),
            &[("zaino-state", "0.3.1")],
        );
        let candidate = BumpTable::new(
            svc.derive()
                .expect("derives")
                .bumps()
                .iter()
                .cloned()
                .map(|bump| bump.release_candidate(3))
                .collect(),
        );
        svc.record_release(&candidate).expect("records");
        assert_eq!(
            baseline.read().expect("reads").get(&name("zaino-state")),
            Some(&version("0.4.0"))
        );
    }

    #[test]
    fn transitive_does_not_downgrade_a_larger_direct_bump() {
        // B directly breaks (pre-1.0 minor) AND depends on A which also bumps and
        // crosses B's req. B must stay minor, not drop to patch.
        let store = store_with(&[
            (
                "a",
                "[[changes]]\ncrate=\"zaino-state\"\nkind=\"breaking\"\ndescription=\"break A\"\n",
            ),
            (
                "b",
                "[[changes]]\ncrate=\"b\"\nkind=\"breaking\"\ndescription=\"break B\"\n",
            ),
        ]);
        let workspace = MapWorkspace::new(
            vec![
                (name("zaino-state"), version("0.3.1")),
                (name("b"), version("0.2.0")),
            ],
            vec![(name("b"), name("zaino-state"))],
        );
        let svc = service(&["zaino-state", "b"], store, workspace);
        let table = svc.derive().expect("derives");

        let b = table.get(&name("b")).expect("B bumps");
        assert_eq!(
            b.bump(),
            Bump::Minor,
            "direct minor must win over transitive patch"
        );
        assert_eq!(b.next(), &version("0.3.0"));
        // Direct description first, then the transitive crossing.
        assert_eq!(b.reasons()[0], "break B");
        assert!(b.reasons()[1].contains("`zaino-state` 0.3.1→0.4.0"));
    }

    #[test]
    fn entry_naming_a_non_target_crate_is_an_error() {
        let store = store_with(&[(
            "a",
            "[[changes]]\ncrate=\"zaino-testutils\"\nkind=\"fix\"\ndescription=\"x\"\n",
        )]);
        let svc = service(
            &["zaino-state"],
            store,
            workspace(&[("zaino-state", "0.3.1")]),
        );
        let err = svc.derive().expect_err("non-target entry should error");
        assert!(matches!(
            err,
            DeriveError::UnknownTarget { crate_name } if crate_name == "zaino-testutils"
        ));
    }

    #[test]
    fn release_versions_refuse_a_table_from_another_baseline() {
        // `zaino-state` is unreleased, so only a table that first-releases it
        // can say what its manifest should carry.
        let store: Arc<dyn ChangesetStore> = Arc::new(MapChangesetStore::new());
        let (svc, _) = service_released_at(
            &["zaino-state"],
            store,
            workspace(&[("zaino-state", "0.3.1")]),
            &[],
        );
        let err = svc
            .release_versions(&BumpTable::default())
            .expect_err("no version to give");
        assert!(matches!(
            err,
            DeriveError::MissingVersion { crate_name } if crate_name == "zaino-state"
        ));
    }
}
