Use it whenever a release of a channel's repository is to be cut: never write a version, a version branch or a version tag by hand. It follows the versioning the channel is set to (its settings: Phased Versioning by default, or Semantic Versioning), for someone who may change that channel.

With Phased Versioning, the main branch carries the work and version branches (`v1`, `v2`…) carry releases. `generation` cuts the next version branch from the main branch's last commit (`number` for another than the next). `phase` with a `name` (lowercase letters) tags a version branch's last commit `vN-name.0`: the name's first letter follows the last phase's (the first phase begins with a, after z comes a again). `revision` tags it `vN-phase.i+1`. `branch` picks the version branch for `phase` and `revision` (its latest if not given). With Semantic Versioning, `major`, `minor` and `patch` tag the main branch's last commit `vX.Y.Z`.

Before tagging, it sets the version in the root `Cargo.toml` (and `Cargo.lock`) and in the files the repository's `.oyo.toml` lists (`version-files`), in a commit on that branch. Merge what the release holds onto the branch first. `dry_run` true says what it would make, making nothing.

It answers `version`, `semver` (a tag's Semantic Versioning projection, `1.2.5`), `branch`, `commit`, `files` (what its version commit changed), `dry_run`, `channel` and `versioning`.

Example: `release` with `channel` "#site", `action` "revision", `dry_run` true → `{"version": "v2-beta.4", "branch": "v2", …}`; then again without `dry_run`.
