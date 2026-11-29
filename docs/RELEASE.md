# Releasing uzellij

Releases are built by `.github/workflows/release.yml` when a `v*.*.*` tag is pushed.

1. Set the new version in `[workspace.package]` in the root `Cargo.toml`, and update the
   matching `version = "..."` on the path dependencies between the workspace crates.
2. Run `cargo build` so `Cargo.lock` picks up the new version, then check that everything passes:

   ```bash
   cargo fmt --all --check
   cargo test --workspace
   ```

3. Add a section for the version to `CHANGELOG.md` and commit.
4. Create a signed tag and push it:

   ```bash
   git tag -s vX.Y.Z -m "uzellij vX.Y.Z"
   git push origin vX.Y.Z
   ```

5. The workflow builds these targets:
   - `x86_64-unknown-linux-musl`
   - `aarch64-unknown-linux-musl`
   - `x86_64-apple-darwin`
   - `aarch64-apple-darwin`
   - `x86_64-pc-windows-msvc`

   Each one is uploaded as an archive with a `.sha256sum` file to a **draft** GitHub release.
   Check the draft and publish it by hand.

The workflow can also be started manually (`workflow_dispatch`) to test the builds. A manual
run uploads the archives as workflow artifacts and doesn't create a release.

Nothing is published to crates.io. Windows gets a zip with `uzellij.exe` and no installer.
