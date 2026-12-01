# Changesets and releases

Every change to a crate is recorded as a changeset. Changelogs are generated
from changesets; no `CHANGELOG.md` is edited by hand. The tool is `relman`,
in this repository at `tools/relman/`.

## Writing a changeset

One TOML file per pull request under `.changesets/`, any name:

```toml
[[changes]]
crate = "zainod"
kind = "feature"
description = """
`getblockhash` is served over JSON-RPC."""

[[changes]]
crate = "zaino-service"
kind = "breaking"
description = """
`ServiceSnapshot::block_hash` takes a signed index."""
migration = """
Pass `-1` for the tip."""
```

| Field | Required | Meaning |
| --- | --- | --- |
| `crate` | yes | a target declared in `relman.toml` (every crate under `packages/`) |
| `kind` | yes | `breaking`, `feature`, `fix` or `internal` |
| `description` | yes | one changelog bullet, written to stand alone |
| `migration` | no | upgrade notes; expected on `breaking` |
| `section` | no | changelog section override (`Added`, `Changed`, `Fixed`, `Removed`, `Security`, `Deprecated`) |
| `issues` | no | issue references, e.g. `["#987"]` |

- One `[[changes]]` entry per user-visible change, even for the same crate.
  Internal-only changes to a crate may share one `internal` entry.
- A pull request that changes a crate's source needs an entry naming that
  crate. One that changes none uses the empty form:

  ```toml
  [empty]
  reason = "CI only."
  ```

- `kind` states the intent, not the version bump: relman derives the bump.

`cargo run --manifest-path tools/relman/Cargo.toml --bin relman -- changeset new`
scaffolds a file.

## The check

`makers lint-changesets` (part of `makers lint`, so of CI and the pre-push
hook) runs `relman changeset check --base <ref>`. It fails when:

- a changeset is malformed, uses an unknown `kind`, or names a crate that is
  not a target;
- the branch changes a target's source, against the base, with no entry
  naming that target.

The base is `origin/dev`; set `RELMAN_BASE` to check against another ref.

## Targets

`relman.toml` lists the targets: every crate of the root workspace. A crate
marked `publish = false` there is versioned and gets a changelog but is left
out of the publish plan. A new crate is added to `relman.toml` in the pull
request that creates it; relman's own tests fail if a target depends on a
workspace crate that is not one.

## How versions are derived

- `.release/released-versions.toml` is the baseline: the last released
  version of every crate. relman derives each next version from it and the
  pending changesets, never from a manifest, so a manifest that already
  carries a release-candidate version changes nothing.
- Before 1.0, a `breaking` entry is a minor bump and everything else a patch.
  A crate absent from the baseline has never been released and takes `0.1.0`.
  A crate with no pending entry keeps its version, unless a dependency's new
  version leaves the range it accepts: then it takes a patch bump.
- `relman versions` prints the table and runs the guards; `relman changeset
  check` runs the guards too. They fail when a manifest version is below the
  baseline, when a published crate depends on an unpublished one, when a
  workspace dependency is not written `workspace = true`, or when `publish`
  in a manifest disagrees with `relman.toml`.
- `bump` rewrites each crate's own version and the pins in the root
  `[workspace.dependencies]`, nothing else. So a crate depends on another
  workspace crate only as `zaino-x = { workspace = true }`. `live-tests/`
  names workspace crates by path alone, with no version.

## Branches and tags

- `dev` takes every pull request. `stable` holds releases only: it moves by
  a release pull request from `dev`.
- A release candidate is tagged `zainod-X.Y.Z-rc.N` and a release
  `zainod-X.Y.Z`, both on `stable`.
- After every tag, `stable` is merged back into `dev`. The 0.10.2 release
  skipped this: its versions, changelog sections and consumed marks never
  reached `dev`, and the next release was derived from stale data.

## Cutting a release candidate

Releases are cut by hand; no workflow does it. `relman` below stands for
`cargo run --manifest-path tools/relman/Cargo.toml --bin relman --`.

1. On a branch from `dev`:

   ```sh
   relman versions                  # the version each crate will take, and why
   relman bump --rc N               # write `<next>-rc.N` into the manifests
   (cd live-tests && cargo update --workspace)
   ```

   `bump --rc` consumes no changeset and writes no changelog, so it is
   repeated with a higher `N` for each further candidate.
2. Add an `[empty]` changeset for the commit.
3. Run `makers pre-release` ([below](#the-pre-release-checks)).
4. Merge the branch into `dev`, then follow
   [The release pull request](#the-release-pull-request) with the tag
   `zainod-X.Y.Z-rc.N`. A candidate is not published to crates.io.

## Cutting the final release

1. On a branch from `dev`, in this order:

   ```sh
   relman bump                      # write the final versions into the manifests
   (cd live-tests && cargo update --workspace)
   relman changelog                 # write each crate's and the workspace's section
   relman publish-plan              # keep the output: the publish order
   relman pr-body --cycle <cycle>   # keep the output: the pull request's body
   relman changeset consume --cycle <cycle> --yes
   ```

   `<cycle>` names the release, as `zainod-0-11-0`. `changelog`,
   `publish-plan` and `pr-body` read the pending changesets and `consume`
   leaves none pending, so afterwards they print nothing.
2. `consume` marks each pending changeset with `consumed_in = "<cycle>"` and
   rewrites `.release/released-versions.toml` to the versions just released.
   The mark in the file is the record of what shipped when; consumed
   changesets stay on disk and are skipped from then on.
   `.release/consumed-ledger.toml` additionally lists the changesets that
   carry an `id`.
3. Add an `[empty]` changeset for the release commit: with every other
   changeset consumed, nothing else covers the branch for the check.
4. Run `makers pre-release`.
5. Merge the branch into `dev`, then follow
   [The release pull request](#the-release-pull-request) with the tag
   `zainod-X.Y.Z`.
6. [Publish](#publishing).

`versions`, `bump --dry-run`, `changelog --dry-run` and `consume` without
`--yes` change nothing.

## The pre-release checks

`makers pre-release` runs every check there is, on the maintainer's machine:

| Task | Check |
| --- | --- |
| `pre-push` | `makers lint` and the tool workspaces' format, clippy and tests |
| `feature-powerset` | every combination of each crate's features compiles without warnings |
| `test-all-features` | the unit suite with every feature on |
| `doc` | rustdoc builds without warnings |
| `check-published-versions` | no crate carries a version crates.io holds with different content |
| `live-lint` | format and clippy of `live-tests/` |
| `live-suite` | the live suite, two tests at a time |
| `nix` | `nix flake check` and `nix build .#zainod` |

It needs `cargo-make`, `cargo-nextest`, `cargo-deny`, `cargo-hack`,
`shellcheck`, `nix`, a network connection, and a `zebrad` the live suite
accepts ([testing](./testing.md)). Each task also runs alone, as
`makers <task>`.

## The release pull request

1. Open a pull request from `dev` into `stable`. The `Release checks`
   workflow runs on it: `makers lint`, the unit suite with every feature on,
   rustdoc, `check-published-versions`, the per-feature compile check and the
   container image build. It does not run the live suite, the feature
   powerset or the Nix build: `makers pre-release` did.
2. Merge it with a merge commit, never a squash or a rebase: the commits on
   `stable` must be the commits on `dev`.
3. Tag the merge commit on `stable` and push the tag. For a final release,
   create the GitHub release from the tag, with the `zainod` section of the
   changelog as its notes.
4. Merge `stable` back into `dev`.

## Publishing

For a final release, from the tagged commit:

1. `makers check-published-versions`.
2. `cargo publish -p <crate>` for each line of the saved `publish-plan`
   output, top to bottom: dependencies come first. A crate marked
   `publish = false` in `relman.toml` is not in it.
3. Start the `Container image` workflow on the tag with `push` on. It builds
   the default and the no-TLS image and pushes them to Docker Hub, tagged
   with the version.
