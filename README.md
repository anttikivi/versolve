# Versolve

`versolve` resolves a unique [semantic version](https://semver.org/) for every
revision of a Git repository. It derives versions from the highest-precedence
version tag reachable from `HEAD`, and for commits after that tag it builds a
pre-release version from the commit distance and branch name. When tags increase
monotonically across history, later revisions sort higher under semantic
versioning precedence rules.

## Installation

```sh
cargo install versolve
```

Building Versolve requires Rust 1.87.0 or later and a C compiler.

## CLI usage

Run `versolve` inside a repository to print the resolved version to stdout:

```console
$ versolve --tag-prefix v --default-branch main
1.2.4-0.3+g1a2b3c4
```

| Option                          | Description                                                                    |
| ------------------------------- | ------------------------------------------------------------------------------ |
| `-b`, `--branch <name>`         | Use this branch name instead of the current branch                             |
| `-B`, `--default-branch <name>` | Omit the branch name from versions on this branch                              |
| `-C`, `--repository <path>`     | Resolve the version for this repository                                        |
| `-T`, `--tag-prefix <prefix>`   | Consider only tags with this prefix (e.g. `v`)                                 |
| `-v`, `--verbose`               | Print debug output to stderr, or full version details with `-V`                |
| `--no-verbose`                  | Disable verbose output                                                         |
| `-h`, `--help`                  | Print the help message                                                         |
| `-V`, `--version`               | Print the version of Versolve (combine with `-v` for `rustc -vV` style output) |

Exit status is `0` on success, `1` if the version cannot be resolved or another
error occurs, and `2` for invalid command-line arguments.

## Library usage

Add Versolve to `[dependencies]` to resolve versions directly from Rust code:

```toml
[dependencies]
versolve = "0.5"
```

```rust
let version = versolve::Resolver::new(".")
    .tag_prefix("v")
    .default_branch("main")
    .resolve()?;
println!("{version}");
```

`resolve()` returns a [`semver::Version`](https://docs.rs/semver) (re-exported
by `versolve`). Debug diagnostics are emitted via the
[`log`](https://docs.rs/log) crate.

### Build script integration

To embed the resolved version in your program at compile time, add Versolve to
`[build-dependencies]`, resolve the version with `versolve::cargo::Resolver` in
`build.rs`, and pass it to your package:

```toml
[build-dependencies]
versolve = "0.5"
```

```rust
fn main() {
    let version = versolve::cargo::Resolver::new()
        .tag_prefix("v")
        .default_branch("main")
        .branch_env("MYAPP_BUILD_BRANCH")
        .resolve()
        .expect("failed to resolve the version");
    println!("cargo:rustc-env=MYAPP_VERSION={version}");
}
```

Then read the version in your code:

```rust
const VERSION: &str = env!("MYAPP_VERSION");
```

The resolved version is the version of your application as derived from Git.
Versolve doesn't change `Cargo.toml`, so `CARGO_PKG_VERSION`, dependency
resolution, and the version you publish to a registry still come from
`Cargo.toml`.

`resolve` uses only committed repository state (never `.dirty`). Unlike
`versolve::Resolver::resolve`, it has build script side effects: it prints
`cargo:rerun-if-changed` / `cargo:rerun-if-env-changed` instructions for `HEAD`,
refs, `packed-refs`, reftable lists, Git config, `shallow`, `Cargo.toml`, and
the branch variable, and a `cargo:warning` when it falls back because resolution
failed. It doesn't set any environment variables for your package; that's up to
your build script.

> [!IMPORTANT]
> Printing any `rerun-if-*` instruction turns off Cargo's default of rerunning
> `build.rs` whenever any file in the package changes. If your build script
> reads other files or environment variables, print rerun instructions for them
> too.

#### Fallback and strict mode

`resolve` silently falls back to `CARGO_PKG_VERSION` when the package was
packaged with `cargo package` (crates.io downloads, `cargo vendor`, verification
builds), is outside a Git repository, or sits inside an ignored directory.

If a repository is found but resolution fails (such as a shallow clone or a
detached `HEAD` during CI, `git rebase`, or `git bisect` without `branch_env`
set), `resolve` prints a `cargo:warning` and falls back to `Cargo.toml`. Call
`.strict(true)` to fail the build instead — useful for release builds in CI.
Packages outside a repository still fall back in strict mode.

Versolve uses the repository that contains the package, even if the package
isn't tracked in it. For example, a source archive unpacked inside another
project's repository gets that project's version, also in strict mode, unless
the directory is ignored.

The branch variable named with `branch_env` overrides the current branch name;
an empty value counts as unset. See the
[`versolve::cargo` API docs](https://docs.rs/versolve/latest/versolve/cargo/)
for full details.

#### Rebuild limitations

The build script reruns when the version may change, but a few changes go
unnoticed until a file in the package changes or you run `cargo clean`:

- Creating a repository around a package that was built outside one, un-ignoring
  the directory that contains the package, or fixing a repository that Versolve
  can't open.
- Changes to `packed-refs` if it was created without changing anything under
  `.git/refs`. `git pack-refs --all` and `git gc` do change `refs`, so this
  mostly affects other tools.
- A full clone becoming shallow, which keeps the version resolved from the full
  history.

#### Other build information

Versolve only resolves the version. For the commit hash, commit date, build
time, or other build information, collect it in your build script or use a build
information crate alongside Versolve. Resolve the version with Versolve and emit
it as its own variable, as above, or pass it to the other tool wherever that
tool accepts custom values.

Crates that use the `git2` crate can [conflict with Versolve](#conflicts). These
work alongside this version of Versolve:

- [vergen-gitcl](https://docs.rs/vergen-gitcl) runs the `git` command instead of
  using `git2`, so it can't conflict.
- [vergen-git2](https://docs.rs/vergen-git2) 10.2 or later uses the same `git2`
  version as Versolve.
- [shadow-rs](https://docs.rs/shadow-rs) 2 conflicts with its default features.
  Turn them off, but keep `build`, which provides the build script API:

  ```toml
  [dependencies]
  shadow-rs = { version = "2", default-features = false }
  
  [build-dependencies]
  shadow-rs = { version = "2", default-features = false, features = ["build"] }
  versolve = "0.5"
  ```

  It then collects Git details by running `git`. Short hashes use Git's
  abbreviated length instead of always 8 characters, and untracked files count
  as uncommitted changes. The list of changed files also requires `grep` and
  `awk`.

Because Versolve prints rerun instructions, editing a source file doesn't rerun
the build script, so a build time or uncommitted changes flag from another tool
can be out of date. If you need those values to be current, make the build
script rerun, for example with `BuildPattern::RealTime` in shadow-rs.

A version resolved from Git ends with the abbreviated commit hash, such as
`+g1a2b3c4`, but don't rely on it as the commit identifier: fallback versions
have no hash, an abbreviated hash isn't guaranteed to stay unique, and SemVer
precedence ignores build metadata.

## How versions are resolved

If `HEAD` has a version tag, Versolve uses it directly, even if a higher version
tag is reachable. Otherwise it finds the highest-precedence version tag
reachable from `HEAD`. If a commit has several version tags, the one with the
highest precedence counts. Build metadata does not affect precedence; when
multiple reachable tags tie on precedence, Versolve uses the farthest commit so
merging a branch with an equal-precedence tag cannot lower the version.

A tag counts as a version tag if its name, after stripping `--tag-prefix`, is a
valid semantic version and it points to a commit. All other tags are ignored —
in particular, tags like `v1.2.3` require `--tag-prefix v`.

Distance is the number of commits reachable from `HEAD` but not from the base
tag (the same count `git describe` reports for that tag, except that Versolve
ignores `git replace` refs), or all commits reachable from `HEAD` if there is no
base tag:

- `HEAD` is tagged: `<tag version>`
- Highest reachable tag is a release:
  `<major>.<minor>.<patch + 1>-0.<distance>[.<branch>]`
- Highest reachable tag is a pre-release:
  `<tag version>.0.<distance>[.<branch>]`
- No reachable version tags: `0.1.0-0.<distance>[.<branch>]`

With `--tag-prefix v --default-branch main`:

| Revision                                       | Version                            |
| ---------------------------------------------- | ---------------------------------- |
| Two commits, no tags                           | `0.1.0-0.2+g1a2b3c4`               |
| Tagged `v1.2.3`                                | `1.2.3+g1a2b3c4`                   |
| Three commits after `v1.2.3` on `main`         | `1.2.4-0.3+g1a2b3c4`               |
| Five commits after `v1.2.3` on `feature/login` | `1.2.4-0.5.feature-login+g1a2b3c4` |
| Two commits after `v2.0.0-rc.1` on `main`      | `2.0.0-rc.1.0.2+g1a2b3c4`          |

Development versions sort after their base tag and before any later release:
`1.2.3` < `1.2.4-0.3` < `1.2.4-0.4` < `1.2.4`, and `2.0.0-rc.1` <
`2.0.0-rc.1.0.2` < `2.0.0-rc.2`.

> [!NOTE]
> Monotonic ordering assumes each tag sorts higher than the commits it is based
> on and higher than any branch it may later merge into. Versolve does not
> enforce this. Avoid tags below `0.1.0` (e.g. `0.0.1`), pre-releases starting
> with `0` (e.g. `1.2.4-0.1`), or tags extending a pre-release with `.0` (e.g.
> `2.0.0-rc.1.0`). For instance, merging `1.2.4-0.1` into a `main` branch
> currently at `1.2.4-0.4` produces `1.2.4-0.1.0.5`, which sorts below
> `1.2.4-0.4`. Conventional tags like `1.2.4-rc.1`, `1.2.4`, and `2.0.0-rc.2`
> are safe.

### Branches

Including the branch name keeps commits on different branches distinct. Use
`--default-branch` to omit it on your main branch.

Characters outside ASCII `[0-9A-Za-z-]` (and invalid UTF-8) are replaced with
`-`, so `feature/example` becomes `feature-example`. All-digit branch names are
prefixed with `b`. Because of sanitization, distinct names such as
`feature/example` and `feature-example` map to the same identifier.

If `HEAD` is detached at an untagged commit, supply the branch name with
`--branch` (or `branch_env` in a build script).

### Build metadata

Versolve always sets the build metadata to `g<short_hash>`, replacing any build
metadata present on the tag itself (so a tag named `1.2.3+vendor` resolves to
`1.2.3+g1a2b3c4`). When the working tree has uncommitted changes — including
untracked files that are not ignored — `.dirty` is appended
(`1.2.4-0.3+g1a2b3c4.dirty`). Bare repositories have no working tree, so they
never get `.dirty`.

SemVer precedence ignores build metadata, so a modified working tree on a tagged
commit (`1.2.3+g1a2b3c4.dirty`) has the same precedence as the release itself.

### Repository formats

Versolve reads repositories via [libgit2](https://libgit2.org/). It supports
both SHA-1 and SHA-256 object IDs and both the files and reftable reference
formats.

libgit2 doesn't support split or sparse indexes. If Versolve detects one when
checking for uncommitted changes, it prints the Git command to disable it. In a
sparse checkout, libgit2 reports the files left out of the working tree as
deleted, so the version ends with `.dirty`.

### GitHub Actions

Versolve needs full commit history and tags. It refuses shallow clones (partial
clones with `filter: blob:none` work). Because GitHub Actions checks out pull
requests with a detached `HEAD`, pass the branch name explicitly:

```yaml
- uses: actions/checkout@v7
  with:
    ref: ${{ github.event.pull_request.head.sha || github.sha }}
    fetch-depth: 0
    filter: blob:none
- run: versolve -T v -B main -b "${GITHUB_HEAD_REF:-$GITHUB_REF_NAME}"
```

For build-script integration, set your configured `branch_env` instead:

```yaml
- run: cargo build --release
  env:
    MYAPP_BUILD_BRANCH: ${{ github.head_ref || github.ref_name }}
```

## Stability

From 1.0.0, Versolve follows [Semantic Versioning](https://semver.org/) for its
library, command line, and resolved versions. Pre-releases such as `1.0.0-rc.1`
may still change.

| Release | What can change                                                                                                                   |
| ------- | --------------------------------------------------------------------------------------------------------------------------------- |
| Major   | Anything, including the documented version rules                                                                                  |
| Minor   | New features, fixes that change the version of some commits, a higher minimum Rust version, an incompatible `libgit2-sys` version |
| Patch   | Other fixes                                                                                                                       |

**Resolved versions.** The same history, tags, branch name, and options give the
same version in every 1.x release, apart from build metadata. If a version
doesn't follow the [documented rules](#how-versions-are-resolved), a minor
release may fix it, and the changelog will say so. Otherwise, versions from
different 1.x releases sort correctly against each other.

Build metadata is always `g<short_hash>`, optionally followed by `.dirty`. The
length of the hash depends on the repository and `core.abbrev`, and any release
may correct when `.dirty` is added.

**Command line.** The documented options, exit statuses, and standard output are
stable. `--verbose --version` may gain lines, so look up its fields by name. The
help text and standard error output may change in any release.

**Library.** The public API is stable, including the re-exported `semver` 1. A
minor release may add an `ErrorKind` or return a more specific one instead of
`ErrorKind::Git`. The text of errors, `Debug` output, and log messages may
change in any release, as may the type of the error returned by
`Error::source()`.

**Build scripts.** The
[fallback rules and strict mode](#fallback-and-strict-mode) are stable. Versolve
makes Cargo rerun the build script when the version may change, within the
[documented limitations](#rebuild-limitations). The exact instructions and
warning text may change in any release.

**Rust version.** Only a minor or major release raises the minimum Rust version,
even for a security fix. The minimum is tested with the dependencies in
`Cargo.lock`; newer ones may need a newer Rust.

**Repositories and platforms.** Support for the documented
[repository formats](#repository-formats) isn't removed within a major version.
Versolve is tested on Linux, macOS, and Windows, and may work on other
platforms.

**libgit2.** libgit2 and `git2` are implementation details with their own
[compatibility policy](#compatibility).

Only the latest release gets bug and security fixes.

## libgit2

Versolve reads repositories with libgit2 through the
[`git2`](https://docs.rs/git2) crate. By default, it compiles libgit2 from the
sources bundled with `libgit2-sys`, which requires a C compiler.

### System libgit2

The `vendored-libgit2` Cargo feature, enabled by default, selects the bundled
sources. Disable default features to link against a system libgit2 instead:

```toml
[build-dependencies]
versolve = { version = "0.5", default-features = false }
```

This version of Versolve accepts libgit2 2.0.x, which is found with
`pkg-config`. If no compatible version is found, or another crate in the build
enables the bundled sources, the bundled sources are still used. Set
`LIBGIT2_NO_VENDOR=1` when building to require the system library. It takes
precedence over `vendored-libgit2` and makes the build fail if no compatible
version is found.

### Conflicts

Cargo allows only one version of `libgit2-sys` in a dependency graph. If another
crate needs an incompatible version, Cargo fails with an error that says that
`libgit2-sys` "links to the native library `git2`, but it conflicts with a
previous package". This applies to the whole workspace, even if one crate is a
normal dependency and the other a build dependency, or if they belong to
different workspace members.

This version of Versolve uses `git2` 0.22 and `libgit2-sys` 0.19. To resolve a
conflict:

1. Update the other crate to a version that uses the same `libgit2-sys` version,
   or turn off its `git2` feature if it has one.
2. Use an older version of Versolve that matches the other crate. Cargo selects
   one by itself if your version requirement allows it, so check `Cargo.lock` if
   you get an older version than you expect. Older versions
   [don't get bug or security fixes](#stability).
3. Run the `versolve` command instead of using the library, for example in CI,
   and pass the version to your build in an environment variable.
   `cargo install` builds the command separately from your project, so it can't
   conflict.

### Compatibility

libgit2 and the `git2` crate are implementation details of Versolve:

- A minor release may move to an incompatible `libgit2-sys` version. This can
  cause a [conflict](#conflicts) with other crates in your build and change
  which system libgit2 versions are accepted.
- The exact range of system libgit2 versions comes from `libgit2-sys`. Its patch
  releases can raise the minimum version without a new Versolve release.
- The `vendored-libgit2` feature and its default don't change within a major
  version. If Versolve stops using libgit2, the feature remains but has no
  effect.
- A minor release may replace libgit2 only if the documented repository support
  stays the same and Versolve doesn't gain a runtime requirement, such as an
  installed `git` command.

## Building from source

When built from a Git checkout, Versolve embeds its own version from the
committed repository state (never `.dirty`). If `HEAD` is detached, set
`VERSOLVE_BUILD_BRANCH` to the branch name; otherwise the build falls back to
the version in `Cargo.toml`.

## Migrating from 0.3

Version 0.4 narrows the build script integration to resolving the version.
`versolve::build::Config` is now `versolve::cargo::Resolver`, and `emit` is
replaced by `resolve`, which returns the version instead of setting environment
variables. The other options (`tag_prefix`, `default_branch`, `branch_env`, and
`strict`) work as before.

Before:

```rust
versolve::build::Config::new()
    .tag_prefix("v")
    .emit("MYAPP_VERSION")
    .unwrap();
```

After:

```rust
let version = versolve::cargo::Resolver::new()
    .tag_prefix("v")
    .resolve()
    .unwrap();
println!("cargo:rustc-env=MYAPP_VERSION={version}");
```

| Removed                           | Replacement                                                                                            |
| --------------------------------- | ------------------------------------------------------------------------------------------------------ |
| `MYAPP_VERSION`                   | Print it from your build script as shown above.                                                        |
| `MYAPP_VERSION_COMMIT_HASH`       | Collect the full commit hash separately, for example with a build information crate.                   |
| `MYAPP_VERSION_COMMIT_SHORT_HASH` | Collect it separately. A version resolved from Git ends with an abbreviated hash, but fallbacks don't. |
| `MYAPP_VERSION_COMMIT_DATE`       | Collect it separately, for example with a build information crate.                                     |
| `Config::time_zone`, `TimeZone`   | None; they only applied to `MYAPP_VERSION_COMMIT_DATE`.                                                |

See [Other build information](#other-build-information) for collecting the
commit details.

The `versolve --version` output now shows the full embedded version, including
its build metadata (for example `versolve 0.4.0+g1a2b3c4`), and
`versolve --verbose --version` no longer prints `commit-hash` and `commit-date`.

## License

Versolve is distributed under the terms of both the MIT license and the Apache
License (Version 2.0). See [LICENSE-APACHE](LICENSE-APACHE) and
[LICENSE-MIT](LICENSE-MIT) for details.

## Contributing

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in the work by you, as defined in the Apache-2.0 license, shall be
dual licensed as above, without any additional terms or conditions.
