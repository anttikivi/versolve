use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::{HashMap, HashSet, hash_map::Entry},
    fs,
    path::{Path, PathBuf},
};

use git2::{
    ErrorClass, ErrorCode, IndexEntryExtendedFlag, ObjectType, Oid, Reference, Repository, Status,
    StatusOptions,
};
use semver::{BuildMetadata, Prerelease, Version};

use super::error::{Error, ErrorKind};

/// Resolves the version of a Git repository.
///
/// Create a resolver with [`Resolver::new`], configure it with the builder
/// methods, and call [`Resolver::resolve`]:
///
/// ```no_run
/// let version = versolve::Resolver::new(".")
///     .tag_prefix("v")
///     .default_branch("main")
///     .resolve()?;
/// println!("{version}");
/// # Ok::<(), versolve::Error>(())
/// ```
#[derive(Clone, Debug)]
pub struct Resolver {
    repository: PathBuf,
    tag_prefix: String,
    default_branch: Option<String>,
    branch: Option<String>,
    check_dirty: bool,
}

impl Resolver {
    /// Creates a resolver for the repository at `repository`.
    ///
    /// Like Git, this searches `repository` and its parent directories, so any
    /// path inside the working tree works.
    pub fn new(repository: impl Into<PathBuf>) -> Self {
        Self {
            repository: repository.into(),
            tag_prefix: String::new(),
            default_branch: None,
            branch: None,
            check_dirty: true,
        }
    }

    /// Considers only tags whose names start with `prefix` (e.g. `v`).
    ///
    /// The prefix is stripped before parsing the rest of the tag name as a
    /// semantic version. By default the prefix is empty, so tags like `v1.2.3`
    /// are ignored unless `.tag_prefix("v")` is set.
    pub fn tag_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.tag_prefix = prefix.into();
        self
    }

    /// Omits the branch name from versions resolved on `name`.
    pub fn default_branch(mut self, name: impl Into<String>) -> Self {
        self.default_branch = Some(name.into());
        self
    }

    /// Uses `name` instead of the current branch.
    ///
    /// Required when `HEAD` is detached at a commit without a version tag.
    /// Passing an empty string causes [`Resolver::resolve`] to fail with
    /// [`ErrorKind::InvalidInput`].
    pub fn branch(mut self, name: impl Into<String>) -> Self {
        self.branch = Some(name.into());
        self
    }

    /// Controls whether `.dirty` is appended to the build metadata when the
    /// working tree has uncommitted changes (including untracked files that are
    /// not ignored). Enabled by default; ignored in bare repositories.
    pub fn check_dirty(mut self, check: bool) -> Self {
        self.check_dirty = check;
        self
    }

    /// Resolves the version of the repository.
    ///
    /// Any build metadata on a version tag is replaced with `g<short_hash>`
    /// (plus `.dirty` when enabled and the working tree has uncommitted
    /// changes).
    ///
    /// # Errors
    ///
    /// Returns an error if the repository cannot be opened or is unsupported,
    /// or if the version cannot be resolved. See [`ErrorKind`] for details.
    pub fn resolve(&self) -> Result<Version, Error> {
        let repo = open_repository(&self.repository)?;
        self.resolve_repository(&repo)
    }

    pub(crate) fn resolve_repository(&self, repo: &Repository) -> Result<Version, Error> {
        if self.branch.as_deref() == Some("") {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "branch name cannot be empty",
            ));
        }

        check_shallow(repo)?;

        let tags = collect_tags(repo, &self.tag_prefix)?;
        let head_ref = head_reference(repo)?;
        let head_commit = head_ref.peel_to_commit().map_err(Error::from_git)?;
        let head_oid = head_commit.id();

        let (base, distance) = find_base_and_distance(repo, head_oid, tags)?;
        let mut version = base_version(base, distance)?;

        if distance > 0 {
            version.pre =
                self.format_prerelease(version.pre.as_str(), distance, &head_ref, head_oid)?;
        }

        let dirty = self.check_dirty && !repo.is_bare() && is_dirty(repo)?;

        let short_id = head_commit
            .as_object()
            .short_id()
            .map_err(Error::from_git)?;
        let short_id = short_id.as_str().map_err(Error::from_git)?.to_owned();
        let build = if dirty {
            format!("g{short_id}.dirty")
        } else {
            format!("g{short_id}")
        };
        version.build = BuildMetadata::new(&build).expect("constructed build metadata is valid");

        Ok(version)
    }

    fn format_prerelease(
        &self,
        base_pre: &str,
        distance: usize,
        head_ref: &Reference<'_>,
        head_oid: Oid,
    ) -> Result<Prerelease, Error> {
        let mut pre = match base_pre {
            "" => format!("0.{distance}"),
            p => format!("{p}.0.{distance}"),
        };
        let branch = match self.branch.as_deref() {
            Some(s) => Cow::Borrowed(s),
            None if head_ref.is_branch() => String::from_utf8_lossy(head_ref.shorthand_bytes()),
            None => {
                return Err(Error::new(
                    ErrorKind::DetachedHead,
                    format!("HEAD is detached at {head_oid}"),
                ));
            }
        };
        if self.default_branch.as_deref() != Some(&*branch) {
            pre.push('.');
            if branch.bytes().all(|b| b.is_ascii_digit()) {
                pre.push('b');
            }
            pre.extend(branch.chars().map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            }));
        }
        Ok(Prerelease::new(&pre).expect("constructed prerelease identifier is valid"))
    }
}

pub(crate) fn open_repository(path: &Path) -> Result<Repository, Error> {
    let repo = match Repository::discover(path) {
        Ok(repo) => repo,
        Err(e) if is_unsupported_format(&e) => {
            log::debug!("libgit2 error: {e}");
            let message = e.message().to_owned();
            return Err(Error::with_source(
                ErrorKind::UnsupportedRepository,
                message,
                e,
            ));
        }
        Err(e) if e.code() == ErrorCode::NotFound => {
            log::debug!("libgit2 error: {e}");
            let message = e.message().to_owned();
            return Err(Error::with_source(
                ErrorKind::RepositoryNotFound,
                message,
                e,
            ));
        }
        Err(e) => return Err(Error::from_git(e)),
    };

    log::debug!("opened repository at {:?}", repo.path());

    Ok(repo)
}

/// Reports whether `e` means that the repository's format or one of its
/// extensions is unsupported. libgit2 has no error code for these, so this
/// relies on the messages, which the tests check.
fn is_unsupported_format(e: &git2::Error) -> bool {
    const PREFIXES: [&str; 4] = [
        "unknown object format",
        "unknown refstorage format",
        "unsupported extension name",
        "unsupported repository version",
    ];
    e.class() == ErrorClass::Repository && PREFIXES.iter().any(|p| e.message().starts_with(p))
}

fn check_shallow(repo: &Repository) -> Result<(), Error> {
    // libgit2's `is_shallow` misses linked worktrees whose `shallow` file lives
    // in the shared common directory.
    let shallow_in_commondir =
        || fs::metadata(repo.commondir().join("shallow")).is_ok_and(|m| m.len() > 0);
    if repo.is_shallow() || shallow_in_commondir() {
        return Err(Error::new(
            ErrorKind::ShallowClone,
            "repository is a shallow clone and its history may be incomplete; fetch the full \
            history with \"git fetch --unshallow --tags\"",
        ));
    }
    Ok(())
}

fn head_reference(repo: &Repository) -> Result<Reference<'_>, Error> {
    match repo.head() {
        Err(e) if e.code() == ErrorCode::UnbornBranch => {
            let head = repo.find_reference("HEAD").map_err(Error::from_git)?;
            let branch = head
                .symbolic_target()
                .ok()
                .flatten()
                .and_then(|t| t.strip_prefix("refs/heads/"));
            Err(Error::new(
                ErrorKind::NoCommits,
                match branch {
                    Some(b) => format!("the current branch \"{b}\" has no commits"),
                    None => "the current branch has no commits".into(),
                },
            ))
        }
        head => Ok(head.map_err(Error::from_git)?),
    }
}

/// Finds the highest-precedence reachable version tag and the commit distance
/// from it. If `HEAD` itself is tagged, returns that tag with distance 0. Among
/// reachable tags with equal precedence, uses the farthest commit so merging a
/// branch with an equal-precedence tag cannot lower the version.
fn find_base_and_distance(
    repo: &Repository,
    head_oid: Oid,
    mut tags: HashMap<Oid, Version>,
) -> Result<(Option<Version>, usize), Error> {
    if let Some(version) = tags.remove(&head_oid) {
        return Ok((Some(version), 0));
    }

    let mut base: Option<Version> = None;
    let mut base_oids = Vec::new();
    if !tags.is_empty() {
        let mut walk = repo.revwalk().map_err(Error::from_git)?;
        walk.push(head_oid).map_err(Error::from_git)?;

        for oid in walk {
            if tags.is_empty() {
                break;
            }
            let oid = oid.map_err(Error::from_git)?;
            let Some(v) = tags.remove(&oid) else {
                continue;
            };
            match base.as_ref().map(|b| v.cmp_precedence(b)) {
                None | Some(Ordering::Greater) => {
                    tags.retain(|_, t| t.cmp_precedence(&v) != Ordering::Less);
                    base = Some(v);
                    base_oids = vec![oid];
                }
                Some(Ordering::Equal) => base_oids.push(oid),
                Some(Ordering::Less) => {}
            }
        }
    }

    let distance_from = |base_oid: Option<Oid>| -> Result<usize, git2::Error> {
        let mut walk = repo.revwalk()?;
        walk.push(head_oid)?;
        if let Some(oid) = base_oid {
            walk.hide(oid)?;
        }
        walk.try_fold(0, |n, id| id.map(|_| n + 1))
    };
    let distance = match base_oids.as_slice() {
        [] => distance_from(None).map_err(Error::from_git)?,
        oids => oids
            .iter()
            .try_fold(0, |d, &oid| distance_from(Some(oid)).map(|n| d.max(n)))
            .map_err(Error::from_git)?,
    };

    Ok((base, distance))
}

fn base_version(base: Option<Version>, distance: usize) -> Result<Version, Error> {
    match base {
        Some(mut v) => {
            if distance > 0 && v.pre.is_empty() {
                v.patch = v.patch.checked_add(1).ok_or_else(|| {
                    Error::new(
                        ErrorKind::VersionOverflow,
                        format!(
                            "cannot increment the patch version of {v}; it is already the maximum \
                            value"
                        ),
                    )
                })?;
            }
            Ok(v)
        }
        None => Ok(Version::new(0, 1, 0)),
    }
}

fn is_dirty(repo: &Repository) -> Result<bool, Error> {
    let mut opts = StatusOptions::new();
    opts.include_untracked(true).update_index(false);
    let statuses = repo.statuses(Some(&mut opts)).map_err(|e| {
        if e.class() != ErrorClass::Index {
            return Error::from_git(e);
        }
        // The message ends with the signature of the unsupported extension.
        let message = if e.message().contains("'link'") {
            "repository uses a split index, which is not supported; turn it off with \
            \"git update-index --no-split-index\""
        } else if e.message().contains("'sdir'") {
            "repository uses a sparse index, which is not supported; turn it off with \
            \"git sparse-checkout reapply --no-sparse-index\""
        } else {
            return Error::from_git(e);
        };
        log::debug!("libgit2 error: {e}");
        Error::with_source(ErrorKind::UnsupportedRepository, message, e)
    })?;
    if statuses.iter().any(|s| s.status() != Status::WT_DELETED) {
        return Ok(true);
    }
    if statuses.is_empty() {
        return Ok(false);
    }

    // libgit2 reports files that a sparse checkout leaves out of the working
    // tree as deleted. Git marks them with the skip-worktree flag.
    let index = repo.index().map_err(Error::from_git)?;
    let skipped: HashSet<Vec<u8>> = index
        .iter()
        .filter(|e| IndexEntryExtendedFlag::from_bits_truncate(e.flags_extended).is_skip_worktree())
        .map(|e| e.path)
        .collect();
    Ok(statuses.iter().any(|s| !skipped.contains(s.path_bytes())))
}

fn collect_tags(repo: &Repository, prefix: &str) -> Result<HashMap<Oid, Version>, Error> {
    let mut tags: HashMap<Oid, Version> = HashMap::new();

    for reference in repo
        .references_glob("refs/tags/*")
        .map_err(Error::from_git)?
    {
        let reference = reference.map_err(Error::from_git)?;
        let Ok(tag) = reference.shorthand() else {
            log::debug!(
                "skipping tag {:?}, name not valid UTF-8",
                String::from_utf8_lossy(reference.shorthand_bytes())
            );
            continue;
        };
        let Some(name) = tag.strip_prefix(prefix) else {
            log::debug!("skipping tag {tag:?}, name does not start with the prefix {prefix:?}");
            continue;
        };
        let version = match Version::parse(name) {
            Ok(v) => v,
            Err(e) => {
                log::debug!("skipping tag {tag:?}, {name:?} is not a valid version number: {e}");
                continue;
            }
        };
        let target = reference.peel(ObjectType::Any).map_err(|e| {
            log::debug!("libgit2 error: {e}");
            let message = if e.code() == ErrorCode::NotFound {
                format!(
                    "tag \"{tag}\" points to an object that is missing from the repository; fetch \
                    the object or delete the tag with \"git tag -d {tag}\""
                )
            } else {
                format!("failed to read tag \"{tag}\": {}", e.message())
            };
            Error::with_source(ErrorKind::InvalidTag, message, e)
        })?;
        let Some(commit) = target.as_commit() else {
            log::debug!(
                "skipping tag {tag:?}, it points to {} instead of commit",
                target.kind().map_or("unknown object", |k| k.str())
            );
            continue;
        };
        log::debug!(
            "found version {version} from tag {tag:?} on commit {}",
            commit.id()
        );
        match tags.entry(commit.id()) {
            Entry::Occupied(mut entry) => {
                if version.cmp_precedence(entry.get()) == Ordering::Greater {
                    log::debug!(
                        "version {version} replaces {} on commit {}",
                        entry.get(),
                        commit.id()
                    );
                    entry.insert(version);
                } else {
                    log::debug!(
                        "ignoring version {version}, commit {} already has {}",
                        commit.id(),
                        entry.get()
                    );
                }
            }
            Entry::Vacant(entry) => {
                entry.insert(version);
            }
        }
    }

    Ok(tags)
}

#[cfg(test)]
mod tests {
    use std::{cmp::Ordering, error::Error as _, fs};

    use tempfile::TempDir;

    use super::{
        super::test_support::{TestRepo, isolate_libgit2_config},
        *,
    };

    #[track_caller]
    fn assert_version(actual: &Version, expected: &str) {
        let expected = Version::parse(expected).unwrap();
        assert_eq!(
            actual.cmp_precedence(&expected),
            Ordering::Equal,
            "expected {expected}, found {actual}"
        );
    }

    #[track_caller]
    fn assert_dirty(actual: &Version) {
        assert!(
            actual.build.ends_with(".dirty"),
            "expected dirty build metadata, found {actual}"
        );
    }

    #[track_caller]
    fn assert_clean(actual: &Version) {
        assert!(
            !actual.build.ends_with(".dirty"),
            "expected clean build metadata, found {actual}"
        );
    }

    #[test]
    fn no_tags() {
        let repo = TestRepo::new();

        repo.commit("message");
        assert_version(&repo.resolve(), "0.1.0-0.1.main");

        repo.commit_many(12);
        assert_version(&repo.resolve(), "0.1.0-0.13.main");
    }

    #[test]
    fn no_tags_many_commits() {
        let repo = TestRepo::new();

        repo.commit_fast_forward(2345);
        assert_version(&repo.resolve(), "0.1.0-0.2345.main");

        repo.commit_fast_forward(3000);
        assert_version(&repo.resolve(), "0.1.0-0.5345.main");
    }

    #[test]
    fn exact_tag() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.2.3");
        assert_version(&repo.resolve(), "1.2.3");

        repo.commit_many(10);
        repo.tag("1.2.4");
        assert_version(&repo.resolve(), "1.2.4");

        repo.commit_many(15);
        repo.tag("1.3.0-rc.3");
        assert_version(&repo.resolve(), "1.3.0-rc.3");
    }

    #[test]
    fn exact_tag_below_reachable_tag() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("0.0.1");
        repo.commit("commit");
        repo.tag("0.0.0");
        assert_version(&repo.resolve(), "0.0.0");

        repo.git(&["checkout", "--detach", "0.0.0"]);
        assert_version(&repo.resolve(), "0.0.0");
    }

    #[test]
    fn build_metadata_does_not_affect_base() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.0.0+a");
        repo.commit("commit");
        repo.tag("1.0.0+z");
        assert_version(&repo.resolve(), "1.0.0");

        repo.commit("commit");
        assert_version(&repo.resolve(), "1.0.1-0.2.main");
    }

    #[test]
    fn multiple_tags_on_same_commit() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.0.0-rc.1");
        repo.tag("1.0.0");
        assert_version(&repo.resolve(), "1.0.0");

        repo.commit("commit");
        assert_version(&repo.resolve(), "1.0.1-0.1.main");
    }

    #[test]
    fn correct_increment() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.2.3");
        assert_version(&repo.resolve(), "1.2.3");

        repo.commit("commit");
        assert_version(&repo.resolve(), "1.2.4-0.1.main");

        repo.commit_many(10);
        assert_version(&repo.resolve(), "1.2.4-0.11.main");

        repo.commit_many(10);
        repo.tag("1.2.4-rc.1");
        assert_version(&repo.resolve(), "1.2.4-rc.1");

        repo.commit("commit");
        assert_version(&repo.resolve(), "1.2.4-rc.1.0.1.main");

        repo.commit_many(4);
        assert_version(&repo.resolve(), "1.2.4-rc.1.0.5.main");
    }

    #[test]
    fn maximum_patch_version() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.0.18446744073709551615");
        assert_version(&repo.resolve(), "1.0.18446744073709551615");

        repo.commit("commit");
        let err = repo.resolver().resolve().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::VersionOverflow);
        assert_eq!(
            err.to_string(),
            "cannot increment the patch version of 1.0.18446744073709551615; it is already the \
            maximum value"
        );
    }

    #[test]
    fn build_metadata() {
        let repo = TestRepo::new();

        repo.commit("commit");
        let version = repo.resolve();
        assert_eq!(version.build.as_str(), format!("g{}", repo.short_head_id()));
    }

    #[test]
    fn dirty() {
        let repo = TestRepo::new();

        repo.commit_many(3);
        repo.make_dirty();
        let version = repo.resolve();
        assert_version(&version, "0.1.0-0.3.main");
        assert_dirty(&version);

        repo.commit_all("commit the file");
        repo.tag("1.1.1");
        let version = repo.resolve();
        assert_version(&version, "1.1.1");
        assert_clean(&version);

        repo.write_file("text.txt", "another file\n");
        let version = repo.resolve();
        assert_version(&version, "1.1.1");
        assert_dirty(&version);

        repo.commit_all("commit the second file");
        repo.write_file("third.txt", "third file\n");
        let version = repo.resolve();
        assert_version(&version, "1.1.2-0.1.main");
        assert_dirty(&version);
    }

    #[test]
    fn dirty_untracked_directories() {
        let repo = TestRepo::new();

        repo.write_file(".gitignore", "*.log\n");
        repo.commit_all("commit");
        fs::create_dir_all(repo.path().join("empty/nested")).unwrap();
        fs::create_dir_all(repo.path().join("logs/nested")).unwrap();
        repo.write_file("logs/nested/build.log", "ignored\n");
        assert_clean(&repo.resolve());

        repo.write_file("logs/nested/file.txt", "untracked\n");
        assert_dirty(&repo.resolve());
    }

    #[test]
    fn dirty_check_leaves_the_index_untouched() {
        let repo = TestRepo::new();
        repo.write_file("file.txt", "contents");
        repo.commit_all("commit");
        let index = repo.path().join(".git/index");
        let before = fs::read(&index).unwrap();

        // Make the cached timestamp stale without changing the contents.
        fs::OpenOptions::new()
            .write(true)
            .open(repo.path().join("file.txt"))
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
            .unwrap();
        assert_clean(&repo.resolve());
        assert_eq!(fs::read(index).unwrap(), before);
    }

    #[test]
    fn dirty_check_disabled() {
        let repo = TestRepo::new();
        let resolver = repo.resolver().check_dirty(false);

        repo.commit("commit");
        repo.make_dirty();
        let version = repo.resolve_with(&resolver);
        assert_eq!(version.build.as_str(), format!("g{}", repo.short_head_id()));
    }

    #[test]
    fn tag_prefix() {
        let repo = TestRepo::new();
        let resolver = repo.resolver().tag_prefix("v");

        repo.commit("commit");
        repo.tag("v1.0.0");
        assert_version(&repo.resolve_with(&resolver), "1.0.0");

        repo.commit_many(10);
        assert_version(&repo.resolve_with(&resolver), "1.0.1-0.10.main");

        repo.tag("1.0.1");
        assert_version(&repo.resolve_with(&resolver), "1.0.1-0.10.main");

        repo.commit("commit");
        repo.tag("v1.0.1");
        assert_version(&repo.resolve_with(&resolver), "1.0.1");
    }

    #[test]
    fn default_branch() {
        let repo = TestRepo::new();
        let resolver = repo.resolver().default_branch("main");

        repo.commit("commit");
        assert_version(&repo.resolve_with(&resolver), "0.1.0-0.1");
    }

    #[test]
    fn manual_branch() {
        let repo = TestRepo::new();
        let resolver = repo.resolver().branch("branch");

        repo.commit("commit");
        assert_version(&repo.resolve_with(&resolver), "0.1.0-0.1.branch");
    }

    #[test]
    fn invalid_branch_characters() {
        let repo = TestRepo::new();

        repo.commit("commit");
        for (branch, expected) in [
            ("feature/x", "0.1.0-0.1.feature-x"),
            ("my_branch", "0.1.0-0.1.my-branch"),
            ("release.1", "0.1.0-0.1.release-1"),
            ("123", "0.1.0-0.1.b123"),
            ("007", "0.1.0-0.1.b007"),
        ] {
            let resolver = repo.resolver().branch(branch);
            assert_version(&repo.resolve_with(&resolver), expected);
        }

        repo.git(&["checkout", "-b", "feature/y"]);
        assert_version(&repo.resolve(), "0.1.0-0.1.feature-y");
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_branch_name() {
        let repo = TestRepo::new();

        repo.commit("commit");
        let head = Repository::open(repo.path())
            .unwrap()
            .head()
            .unwrap()
            .target()
            .unwrap();
        let git_dir = repo.path().join(".git");
        let mut packed = b"# pack-refs with: peeled fully-peeled sorted \n".to_vec();
        packed.extend_from_slice(format!("{head} refs/heads/caf").as_bytes());
        packed.extend_from_slice(b"\xe9\n");
        fs::write(git_dir.join("packed-refs"), packed).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/caf\xe9\n").unwrap();

        assert_version(&repo.resolve(), "0.1.0-0.1.caf-");
    }

    #[test]
    fn default_and_manual_branch() {
        let repo = TestRepo::new();
        let resolver = repo.resolver().branch("master").default_branch("master");

        repo.commit("commit");
        assert_version(&repo.resolve_with(&resolver), "0.1.0-0.1");
    }

    #[test]
    fn shallow_clone_is_rejected() {
        let repo = TestRepo::new();

        repo.commit_many(3);
        repo.tag("1.0.0");
        repo.commit("commit");

        let clone = TempDir::new().unwrap();
        let clone_path = clone.path().to_str().unwrap();
        let repo_path = repo.path().to_str().unwrap();
        repo.git(&["clone", "--no-local", "--depth=1", repo_path, clone_path]);

        let worktree = TempDir::new().unwrap();
        let worktree_path = worktree.path().join("worktree");
        repo.git(&[
            "-C",
            clone_path,
            "worktree",
            "add",
            "--detach",
            worktree_path.to_str().unwrap(),
        ]);

        for path in [clone.path(), &worktree_path] {
            let err = Resolver::new(path).resolve().unwrap_err();
            assert_eq!(err.kind(), ErrorKind::ShallowClone, "{path:?}");
            assert!(
                err.to_string().contains("git fetch --unshallow --tags"),
                "unexpected error for {path:?}: {err}"
            );
        }
    }

    #[test]
    fn subdirectory() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.0.0");
        fs::create_dir(repo.path().join("sub")).unwrap();
        let resolver = Resolver::new(repo.path().join("sub"));
        assert_version(&repo.resolve_with(&resolver), "1.0.0");
    }

    #[test]
    fn bare_repository() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.0.0");
        repo.commit("commit");

        let bare = TempDir::new().unwrap();
        let bare_path = bare.path().to_str().unwrap();
        repo.git(&["clone", "--bare", ".", bare_path]);

        let resolver = Resolver::new(bare.path());
        let version = repo.resolve_with(&resolver);
        assert_version(&version, "1.0.1-0.1.main");
        assert_clean(&version);
    }

    #[test]
    fn repository_not_found() {
        isolate_libgit2_config();
        let dir = TempDir::new().unwrap();

        for path in [dir.path().to_path_buf(), dir.path().join("missing")] {
            let err = Resolver::new(&path).resolve().unwrap_err();
            assert_eq!(err.kind(), ErrorKind::RepositoryNotFound, "{path:?}: {err}");
            assert!(err.source().is_some(), "{path:?}");
        }
    }

    #[test]
    fn no_commits() {
        let repo = TestRepo::new();

        let err = repo.resolver().resolve().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::NoCommits);
        assert_eq!(
            err.to_string(),
            "the current branch \"main\" has no commits"
        );
    }

    #[test]
    fn orphan_branch() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.0.0");
        repo.git(&["checkout", "--orphan", "orphan"]);

        let err = repo.resolver().resolve().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::NoCommits);
        assert_eq!(
            err.to_string(),
            "the current branch \"orphan\" has no commits"
        );
    }

    #[test]
    fn detached_head() {
        let repo = TestRepo::new();

        repo.commit_many(2);
        repo.git(&["checkout", "--detach", "HEAD~1"]);
        let err = repo.resolver().resolve().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::DetachedHead);
        assert_eq!(
            err.to_string(),
            format!("HEAD is detached at {}", repo.head_id())
        );

        let resolver = repo.resolver().branch("main");
        assert_version(&repo.resolve_with(&resolver), "0.1.0-0.1.main");
    }

    #[test]
    fn detached_head_at_tag() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.0.0");
        repo.commit("commit");
        repo.git(&["checkout", "--detach", "1.0.0"]);
        assert_version(&repo.resolve(), "1.0.0");
    }

    #[test]
    fn empty_branch_is_rejected() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.0.0");
        let err = repo.resolver().branch("").resolve().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        assert_eq!(err.to_string(), "branch name cannot be empty");
    }

    #[test]
    fn hotfix_branch_ignores_newer_tags() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.5.0");
        repo.commit("commit");
        repo.tag("1.6.0");
        repo.commit("commit");
        repo.tag("2.0.0");
        repo.commit("commit");

        repo.git(&["checkout", "-b", "hotfix", "1.5.0"]);
        repo.commit_many(2);
        assert_version(&repo.resolve(), "1.5.1-0.2.hotfix");

        repo.tag("1.5.1");
        repo.commit("commit");
        assert_version(&repo.resolve(), "1.5.2-0.1.hotfix");

        repo.git(&["checkout", "main"]);
        assert_version(&repo.resolve(), "2.0.1-0.1.main");
    }

    #[test]
    fn merge_lower_tag_into_main() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.5.0");

        repo.git(&["checkout", "-b", "hotfix"]);
        repo.commit("fix");
        repo.tag("1.5.1");

        repo.git(&["checkout", "main"]);
        repo.commit("commit");
        repo.tag("2.0.0");
        repo.commit("commit");
        assert_version(&repo.resolve(), "2.0.1-0.1.main");

        repo.git(&["merge", "--no-ff", "-m", "merge hotfix", "hotfix"]);
        assert_version(&repo.resolve(), "2.0.1-0.3.main");
    }

    #[test]
    fn merge_higher_tag_into_hotfix_branch() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.5.0");

        repo.git(&["checkout", "-b", "hotfix"]);
        repo.commit("fix");
        repo.tag("1.5.1");
        repo.commit("fix");

        repo.git(&["checkout", "main"]);
        repo.commit("commit");
        repo.tag("2.0.0");

        repo.git(&["checkout", "hotfix"]);
        repo.git(&["merge", "--no-ff", "-m", "merge main", "main"]);
        assert_version(&repo.resolve(), "2.0.1-0.3.hotfix");
    }

    #[test]
    fn higher_tag_found_after_lower_tag() {
        let repo = TestRepo::new();

        let root = repo.commit_at(&[], 1735689600);
        let higher = repo.commit_at(&[root], 1735689610);
        let lower = repo.commit_at(&[root], 1735689620);
        let merge = repo.commit_at(&[lower, higher], 1735689630);
        repo.git(&["tag", "2.0.0", &higher.to_string()]);
        repo.git(&["tag", "1.5.0", &lower.to_string()]);
        repo.git(&["update-ref", "refs/heads/main", &merge.to_string()]);
        assert_version(&repo.resolve(), "2.0.1-0.2.main");
    }

    #[test]
    fn equal_tag_on_descendant_found_after_ancestor() {
        let repo = TestRepo::new();

        let ancestor = repo.commit_at(&[], 1735689620);
        let descendant = repo.commit_at(&[ancestor], 1735689610);
        let merge = repo.commit_at(&[ancestor, descendant], 1735689630);
        repo.git(&["tag", "1.0.0+a", &ancestor.to_string()]);
        repo.git(&["tag", "1.0.0+b", &descendant.to_string()]);
        repo.git(&["update-ref", "refs/heads/main", &merge.to_string()]);
        assert_version(&repo.resolve(), "1.0.1-0.2.main");
    }

    #[test]
    fn farthest_equal_tag_on_parallel_branch() {
        for (near_time, far_time) in [(1735689610, 1735689650), (1735689650, 1735689610)] {
            for near_first in [true, false] {
                let repo = TestRepo::new();

                let root = repo.commit_at(&[], 1735689600);
                let mut near = root;
                for i in 0..3 {
                    near = repo.commit_at(&[near], near_time + i);
                }
                let far = repo.commit_at(&[root], far_time);
                let parents = if near_first { [near, far] } else { [far, near] };
                let merge = repo.commit_at(&parents, 1735689700);
                repo.git(&["tag", "1.0.0+near", &near.to_string()]);
                repo.git(&["tag", "1.0.0+far", &far.to_string()]);
                repo.git(&["update-ref", "refs/heads/main", &merge.to_string()]);
                assert_version(&repo.resolve(), "1.0.1-0.4.main");
            }
        }
    }

    #[test]
    fn merging_equal_tag_does_not_lower_version() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.git(&["checkout", "-b", "a"]);
        repo.commit("commit");
        repo.tag("1.0.0+a");

        repo.git(&["checkout", "main"]);
        repo.commit_many(8);
        repo.git(&["checkout", "-b", "b"]);
        repo.commit("commit");
        repo.tag("1.0.0+b");

        repo.git(&["checkout", "main"]);
        repo.git(&["merge", "--no-ff", "-m", "merge a", "a"]);
        let first = repo.resolve();
        assert_version(&first, "1.0.1-0.9.main");

        repo.git(&["merge", "--no-ff", "-m", "merge b", "b"]);
        let second = repo.resolve();
        assert_version(&second, "1.0.1-0.11.main");
        assert_eq!(second.cmp_precedence(&first), Ordering::Greater);
    }

    #[test]
    fn distance_counts_merged_commits() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.git(&["checkout", "-b", "side"]);
        repo.commit_many(2);

        repo.git(&["checkout", "main"]);
        repo.commit("commit");
        repo.tag("1.0.0");
        repo.commit("commit");

        repo.git(&["merge", "--no-ff", "-m", "merge side", "side"]);
        assert_version(&repo.resolve(), "1.0.1-0.4.main");
    }

    #[test]
    fn sha256_repository() {
        let repo = TestRepo::init(&["--object-format=sha256"]);

        repo.commit("commit");
        repo.tag("1.0.0");
        repo.git(&["tag", "2.0.0", "HEAD^{tree}"]);
        assert_version(&repo.resolve(), "1.0.0");

        repo.commit_many(2);
        repo.git(&["checkout", "-b", "feature"]);
        repo.commit("commit");
        repo.make_dirty();
        let version = repo.resolve();
        assert_version(&version, "1.0.1-0.3.feature");
        assert_eq!(
            version.build.as_str(),
            format!("g{}.dirty", repo.short_head_id())
        );
    }

    #[test]
    fn reftable_repository() {
        let repo = TestRepo::init(&["--ref-format=reftable"]);

        repo.commit("commit");
        repo.tag("1.0.0");
        assert_version(&repo.resolve(), "1.0.0");

        repo.commit("commit");
        assert_version(&repo.resolve(), "1.0.1-0.1.main");
    }

    #[test]
    fn split_index_is_rejected() {
        let repo = TestRepo::new();

        repo.write_file("file.txt", "contents\n");
        repo.commit_all("commit");
        repo.git(&["update-index", "--split-index"]);
        let err = repo.resolver().resolve().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnsupportedRepository);
        assert!(
            err.to_string()
                .contains("git update-index --no-split-index"),
            "unexpected error: {err}"
        );

        repo.git(&["update-index", "--no-split-index"]);
        assert_version(&repo.resolve(), "0.1.0-0.1.main");
    }

    #[test]
    fn sparse_index_is_rejected() {
        let repo = TestRepo::new();

        fs::create_dir(repo.path().join("dir")).unwrap();
        repo.write_file("dir/file.txt", "contents\n");
        repo.commit_all("commit");
        repo.git(&[
            "sparse-checkout",
            "set",
            "--cone",
            "--sparse-index",
            "other",
        ]);
        let err = repo.resolver().resolve().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::UnsupportedRepository);
        assert!(
            err.to_string()
                .contains("git sparse-checkout reapply --no-sparse-index"),
            "unexpected error: {err}"
        );

        repo.git(&["sparse-checkout", "reapply", "--no-sparse-index"]);
        let version = repo.resolve();
        assert_version(&version, "0.1.0-0.1.main");
        assert_clean(&version);
    }

    #[test]
    fn sparse_checkout() {
        let repo = TestRepo::new();

        repo.write_file("file.txt", "contents\n");
        for dir in ["included", "omitted"] {
            fs::create_dir(repo.path().join(dir)).unwrap();
            repo.write_file(&format!("{dir}/a.txt"), "contents\n");
            repo.write_file(&format!("{dir}/b.txt"), "contents\n");
        }
        repo.commit_all("commit");
        repo.git(&[
            "sparse-checkout",
            "set",
            "--cone",
            "--no-sparse-index",
            "included",
        ]);
        assert!(!repo.path().join("omitted").exists());
        assert_clean(&repo.resolve());

        // Changes to the files that are checked out still count.
        fs::remove_file(repo.path().join("included/a.txt")).unwrap();
        assert_dirty(&repo.resolve());
        repo.git(&["checkout", "--", "included/a.txt"]);
        assert_clean(&repo.resolve());
        repo.write_file("included/a.txt", "changed\n");
        assert_dirty(&repo.resolve());
        repo.git(&["checkout", "--", "included/a.txt"]);
        repo.write_file("untracked.txt", "untracked\n");
        assert_dirty(&repo.resolve());
        fs::remove_file(repo.path().join("untracked.txt")).unwrap();
        assert_clean(&repo.resolve());

        // So do staged changes to the omitted files.
        repo.git(&["rm", "--cached", "--sparse", "omitted/a.txt"]);
        assert_dirty(&repo.resolve());
    }

    #[test]
    fn explicit_files_ref_storage() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.git(&["config", "core.repositoryFormatVersion", "1"]);
        repo.git(&["config", "extensions.refStorage", "files"]);
        assert_version(&repo.resolve(), "0.1.0-0.1.main");
    }

    #[test]
    fn unsupported_formats_are_rejected() {
        for (version, extension) in [
            ("1", Some(("refStorage", "unknown"))),
            ("1", Some(("objectFormat", "unknown"))),
            ("1", Some(("unknown", "true"))),
            ("2", None),
        ] {
            let repo = TestRepo::new();

            // Git itself refuses to run once the format is unsupported, so
            // write the configuration directly.
            let config = repo.path().join(".git/config");
            let mut contents = format!("[core]\n\trepositoryFormatVersion = {version}\n");
            if let Some((key, value)) = extension {
                contents.push_str(&format!("[extensions]\n\t{key} = {value}\n"));
            }
            fs::write(config, contents).unwrap();
            let err = repo.resolver().resolve().unwrap_err();
            assert_eq!(
                err.kind(),
                ErrorKind::UnsupportedRepository,
                "{version}, {extension:?}: {err}"
            );
        }
    }

    #[test]
    fn lightweight_tags() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.git(&["tag", "1.0.0"]);
        assert_version(&repo.resolve(), "1.0.0");

        repo.commit("commit");
        assert_version(&repo.resolve(), "1.0.1-0.1.main");
    }

    #[test]
    fn non_version_tags_are_ignored() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("release-2020");
        repo.tag("latest");
        assert_version(&repo.resolve(), "0.1.0-0.1.main");

        repo.commit("commit");
        repo.tag("1.0.0");
        repo.tag("stable");
        assert_version(&repo.resolve(), "1.0.0");
    }

    #[test]
    fn invalid_versions_are_ignored() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.0.0");
        repo.commit("commit");
        for name in ["2.0", "02.0.0", "2.0.0-rc.01", "2.0.0-", "2.0.0+", "v2.0.0"] {
            repo.tag(name);
        }
        assert_version(&repo.resolve(), "1.0.1-0.1.main");
    }

    #[test]
    fn prefixed_tags_require_tag_prefix() {
        let repo = TestRepo::new();
        let resolver = repo.resolver().tag_prefix("v");

        repo.commit("commit");
        repo.tag("v1.0.0");
        assert_version(&repo.resolve(), "0.1.0-0.1.main");
        assert_version(&repo.resolve_with(&resolver), "1.0.0");
    }

    #[test]
    fn prefixed_non_version_tags_are_ignored() {
        let repo = TestRepo::new();
        let resolver = repo.resolver().tag_prefix("v");

        repo.commit("commit");
        repo.tag("v1.0.0");
        repo.commit("commit");
        repo.tag("very-old");
        repo.tag("vnext");
        repo.tag("v2");
        assert_version(&repo.resolve_with(&resolver), "1.0.1-0.1.main");
    }

    #[test]
    fn non_commit_tags_are_ignored() {
        let repo = TestRepo::new();

        repo.write_file("file.txt", "contents\n");
        repo.commit_all("commit");
        repo.tag("1.0.0");
        repo.commit("commit");
        repo.git(&["tag", "2.0.0", "HEAD^{tree}"]);
        repo.git(&["tag", "-a", "3.0.0", "-m", "3.0.0", "HEAD^{tree}"]);
        repo.git(&["tag", "-a", "4.0.0", "-m", "4.0.0", "HEAD:file.txt"]);
        assert_version(&repo.resolve(), "1.0.1-0.1.main");
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_tag_names_are_ignored() {
        let repo = TestRepo::new();

        repo.commit("commit");
        repo.tag("1.0.0");
        repo.commit("commit");
        let oid = Repository::open(repo.path())
            .unwrap()
            .refname_to_id("HEAD")
            .unwrap();
        let mut line = format!("{oid} refs/tags/").into_bytes();
        line.extend_from_slice(b"2.0.0\xff");
        line.push(b'\n');
        fs::write(repo.path().join(".git/packed-refs"), line).unwrap();
        assert_version(&repo.resolve(), "1.0.1-0.1.main");
    }

    #[test]
    fn missing_tag_target_is_an_error() {
        let repo = TestRepo::new();
        let missing = "1111111111111111111111111111111111111111\n";

        repo.commit("commit");
        repo.tag("1.0.0");
        fs::write(repo.path().join(".git/refs/tags/latest"), missing).unwrap();
        assert_version(&repo.resolve(), "1.0.0");

        fs::write(repo.path().join(".git/refs/tags/2.0.0"), missing).unwrap();
        let err = repo.resolver().resolve().unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidTag);
        assert_eq!(
            err.to_string(),
            "tag \"2.0.0\" points to an object that is missing from the repository; fetch the \
            object or delete the tag with \"git tag -d 2.0.0\""
        );
    }
}
