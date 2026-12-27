//! Resolve a unique [semantic version](https://semver.org/) for every revision
//! of a Git repository.
//!
//! Versolve derives versions from the highest-precedence version tag reachable
//! from `HEAD`. For commits after that tag, it constructs a pre-release version
//! from the commit distance and branch name. When tags increase monotonically
//! across history, later revisions sort higher under SemVer precedence rules.
//!
//! # Resolving a version
//!
//! Use [`Resolver`] to resolve a repository directly:
//!
//! ```no_run
//! let version = versolve::Resolver::new(".")
//!     .tag_prefix("v")
//!     .default_branch("main")
//!     .resolve()?;
//! println!("{version}");
//! # Ok::<(), versolve::Error>(())
//! ```
//!
//! The returned version is a [`semver::Version`], re-exported by this crate.
//!
//! ## Versioning rules
//!
//! - **`HEAD` has a version tag:** use that tag's version, even if a higher
//!   version tag is reachable.
//! - **Highest reachable tag is a release:** `<major>.<minor>.<patch + 1>-0.<distance>[.<branch>]`.
//! - **Highest reachable tag is a pre-release:** `<tag>.0.<distance>[.<branch>]`.
//! - **No reachable version tags:** `0.1.0-0.<distance>[.<branch>]`.
//!
//! A tag counts as a version tag if its name, after stripping the
//! [`tag_prefix`](Resolver::tag_prefix), is a valid semantic version and it
//! points to a commit. If a commit has several version tags, the one with the
//! highest precedence counts. The distance is the number of commits reachable
//! from `HEAD` but not from the base tag, or all commits reachable from `HEAD`
//! if there is no base tag.
//!
//! Any build metadata on a tag (such as `1.2.3+vendor`) is replaced with
//! `+g<short_hash>` (plus `.dirty` when dirty checking is enabled and the
//! working tree has uncommitted changes). Among reachable tags with equal
//! precedence, Versolve picks the farthest commit so merging an equal-precedence
//! tag cannot lower the version.
//!
//! Branch names are omitted on the configured
//! [`default_branch`](Resolver::default_branch). Otherwise, characters outside
//! ASCII `[0-9A-Za-z-]` (and invalid UTF-8) are replaced with `-`, and
//! all-digit branch names are prefixed with `b`.
//!
//! # Build scripts
//!
//! To embed the resolved version in a binary or library, add Versolve to
//! `[build-dependencies]`, call [`cargo::Resolver::resolve`] from `build.rs`,
//! and pass the version to the package yourself:
//!
//! ```no_run
//! fn main() {
//!     let version = versolve::cargo::Resolver::new()
//!         .tag_prefix("v")
//!         .default_branch("main")
//!         .branch_env("MYAPP_BUILD_BRANCH")
//!         .resolve()
//!         .expect("failed to resolve the version");
//!     println!("cargo:rustc-env=MYAPP_VERSION={version}");
//! }
//! ```
//!
//! The package can then read the version with `env!("MYAPP_VERSION")`. Unlike
//! [`Resolver::resolve`], [`cargo::Resolver::resolve`] prints Cargo
//! instructions so that the build script reruns when the version may change,
//! and falls back to the version in `Cargo.toml` outside a Git repository or,
//! unless in strict mode, when resolution fails. See the [`cargo`] module for
//! details.
//!
//! The resolved version doesn't replace the version in `Cargo.toml`, which
//! Cargo still uses for `CARGO_PKG_VERSION`, dependency resolution, and
//! publishing.
//!
//! Versolve only resolves the version. Collect other build information, such
//! as the full commit hash or the commit date, in the build script or with a
//! build information crate.
//!
//! # Stability
//!
//! From 1.0.0, Versolve follows Semantic Versioning for its library, command
//! line, and resolved versions:
//!
//! - The documented versioning rules change only in a major release.
//! - A fix that changes the version of some commits, or a higher minimum Rust
//!   version, needs at least a minor release.
//! - The length of the abbreviated hash, the text of errors, `Debug` output,
//!   and log messages aren't covered.
//!
//! See [Stability] in the README for the full policy.
//!
//! [Stability]: https://github.com/anttikivi/versolve#stability
//!
//! # Requirements and features
//!
//! Versolve requires Rust 1.87.0 or later. With default features it also
//! requires a C compiler to build the bundled libgit2 sources.
//!
//! - `vendored-libgit2` *(enabled by default)*: build libgit2 from the sources
//!   bundled with `libgit2-sys`. Disable default features to link against
//!   system libgit2 2.0.x when available. The `LIBGIT2_NO_VENDOR=1` environment
//!   variable requires the system library and takes precedence over this feature.
//!
//! libgit2 is an implementation detail, but only one version of `libgit2-sys`
//! can be in a dependency graph, so Versolve can conflict with other crates
//! that use `git2`. A minor release may move to an incompatible version; patch
//! releases don't. See [libgit2] in the README for how to resolve conflicts and
//! for the full compatibility policy.
//!
//! [libgit2]: https://github.com/anttikivi/versolve#libgit2
//!
//! # Logging
//!
//! Versolve logs debug details (such as skipped tags and raw libgit2 errors)
//! through the [`log`](https://docs.rs/log) crate.

#![warn(missing_docs)]
// The build script examples show `fn main` to make clear where the code goes.
#![allow(clippy::needless_doctest_main)]

pub mod cargo;
mod error;
mod resolve;
#[cfg(test)]
mod test_support;

pub use error::{Error, ErrorKind};
pub use resolve::Resolver;
pub use semver;
