use crate::declaration::Analyzer;
use git2::{ErrorCode, ObjectType, Oid, Repository};
use std::collections::HashSet;
use std::error::Error;
use std::fmt;
use std::path::{Component, Path, PathBuf};

const TRUSTED_PREDECESSOR_TRAILER: &str = "Presswerk-Trusted-Predecessor:";

/// The trailer key of a commit made by `prepare --impure`, followed by its version.
pub const IMPURE_TRAILER: &str = "Presswerk-Impure";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedPredecessor {
    pub tag: String,
    pub commit: Oid,
}

impl TrustedPredecessor {
    pub fn from_argument(value: &str) -> Result<Self, TrustedPredecessorError> {
        let (tag, commit) = value.split_once('=').ok_or_else(|| {
            TrustedPredecessorError::new("trusted predecessor must use <tag>=<sha> form")
        })?;
        Self::parse(tag, commit)
    }

    pub fn from_commit_message(message: &str) -> Result<Option<Self>, TrustedPredecessorError> {
        let lines = message.lines().collect::<Vec<_>>();
        let trailers = lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| {
                line.strip_prefix(TRUSTED_PREDECESSOR_TRAILER)
                    .map(|value| (index, value))
            })
            .collect::<Vec<_>>();
        let Some((index, value)) = trailers.first().copied() else {
            return Ok(None);
        };
        if trailers.len() > 1 {
            return Err(TrustedPredecessorError::new(
                "release commit contains more than one trusted predecessor trailer",
            ));
        }
        if lines[index + 1..].iter().any(|line| !line.is_empty()) {
            return Err(TrustedPredecessorError::new(
                "trusted predecessor must be the final commit trailer",
            ));
        }
        let mut fields = value.split_whitespace();
        let tag = fields.next().unwrap_or_default();
        let commit = fields.next().unwrap_or_default();
        if fields.next().is_some() {
            return Err(TrustedPredecessorError::new(
                "trusted predecessor trailer must contain exactly <tag> <sha>",
            ));
        }
        Self::parse(tag, commit).map(Some)
    }

    /// The `trustedPredecessor` option of the release declaration.
    pub fn from_declaration(
        declared: &crate::declaration::DeclaredTrustedPredecessor,
    ) -> Result<Self, TrustedPredecessorError> {
        Self::parse(&declared.tag, &declared.commit)
    }

    fn parse(tag: &str, commit: &str) -> Result<Self, TrustedPredecessorError> {
        if tag.is_empty() || tag.chars().any(char::is_whitespace) {
            return Err(TrustedPredecessorError::new(
                "trusted predecessor tag must be non-empty and contain no whitespace",
            ));
        }
        let commit = Oid::from_str(commit).map_err(|error| {
            TrustedPredecessorError::new(format!(
                "trusted predecessor commit must be a full Git object ID: {error}"
            ))
        })?;
        Ok(Self {
            tag: tag.into(),
            commit,
        })
    }

    /// The `--trust-predecessor` argument, quoted for a POSIX shell where the tag needs it.
    #[must_use]
    pub fn flag(&self) -> String {
        format!("--trust-predecessor {}", shell_word(&self.to_string()))
    }

    /// The `trustedPredecessor` option for the release module, with the tag as a Nix string.
    #[must_use]
    pub fn option(&self) -> String {
        format!(
            "trustedPredecessor = {{ tag = {}; commit = \"{}\"; }};",
            nix_string(&self.tag),
            self.commit
        )
    }

    fn trailer(&self) -> String {
        format!("{TRUSTED_PREDECESSOR_TRAILER} {} {}", self.tag, self.commit)
    }
}

/// `word` as one POSIX shell word: unchanged if it holds only characters no shell treats specially,
/// otherwise in single quotes.
fn shell_word(word: &str) -> String {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.,/:@%+=".contains(c))
    {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// `text` as a double-quoted Nix string, escaping what Nix would interpret.
fn nix_string(text: &str) -> String {
    let escaped = text
        .replace('\\', r"\\")
        .replace('"', r#"\""#)
        .replace("${", r"\${");
    format!("\"{escaped}\"")
}

impl fmt::Display for TrustedPredecessor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}={}", self.tag, self.commit)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedPredecessorError {
    message: String,
}

impl TrustedPredecessorError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for TrustedPredecessorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl Error for TrustedPredecessorError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseFile {
    pub path: PathBuf,
    pub contents: Vec<u8>,
}

impl ReleaseFile {
    pub fn new(path: impl Into<PathBuf>, contents: impl Into<Vec<u8>>) -> Self {
        Self {
            path: path.into(),
            contents: contents.into(),
        }
    }
}

/// The subject of the release commit that `publish` turns into `tag`, in the declared analyzer's
/// convention.
#[must_use]
pub fn release_subject(analyzer: &Analyzer, tag: &str) -> String {
    match analyzer {
        Analyzer::Gitmoji { .. } => format!("🔖 Release {tag}"),
        Analyzer::Conventional { .. } => format!("chore(release): {tag}"),
    }
}

/// The subject of the local commit of `prepare --impure` for `version`, in the declared
/// analyzer's convention. It names no tag, since an impure version is never released.
#[must_use]
pub fn impure_subject(analyzer: &Analyzer, version: &str) -> String {
    match analyzer {
        Analyzer::Gitmoji { .. } => format!("🚧 Impure {version}"),
        Analyzer::Conventional { .. } => format!("chore(impure): {version}"),
    }
}

/// The version in the `Presswerk-Impure` trailer of a commit message, if it has one.
pub fn impure_version(message: &str) -> Result<Option<String>, ReleaseCommitError> {
    let trailers = git2::message_trailers_strs(message)
        .map_err(|source| ReleaseCommitError::git("could not read the commit trailers", source))?;
    let mut versions = trailers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(IMPURE_TRAILER))
        .map(|(_, value)| value.trim().to_owned());
    let version = versions.next();
    if versions.next().is_some() {
        return Err(ReleaseCommitError::InvalidMessage(format!(
            "the commit has more than one {IMPURE_TRAILER} trailer"
        )));
    }
    Ok(version)
}

/// The version in the `Presswerk-Impure` trailer of `commit`. The message is decoded lossily, so
/// the ASCII trailer counts in a message that is not UTF-8, too.
pub fn impure_version_of(commit: &git2::Commit<'_>) -> Result<Option<String>, ReleaseCommitError> {
    impure_version(&String::from_utf8_lossy(commit.message_bytes()))
}

/// Creates the commit of `prepare --impure` on `expected_parent` and detaches `HEAD` at it. No
/// branch moves, so the commit stays local unless someone pushes it on purpose.
pub fn create_impure_commit(
    repository_path: impl AsRef<Path>,
    expected_parent: Oid,
    subject: &str,
    version: &str,
    files: &[ReleaseFile],
) -> Result<Oid, ReleaseCommitError> {
    let repository_path = repository_path.as_ref();
    let commit = write_impure_commit(repository_path, expected_parent, subject, version, files)?;
    detach_head(repository_path, expected_parent, commit)?;
    Ok(commit)
}

/// Writes the commit of `prepare --impure` on `expected_parent` without changing any ref, so it
/// can be checked before [`detach_head`] makes it `HEAD`.
pub fn write_impure_commit(
    repository_path: impl AsRef<Path>,
    expected_parent: Oid,
    subject: &str,
    version: &str,
    files: &[ReleaseFile],
) -> Result<Oid, ReleaseCommitError> {
    let repository = Repository::open(repository_path)
        .map_err(|source| ReleaseCommitError::git("could not open Git repository", source))?;
    let parent = repository.find_commit(expected_parent).map_err(|source| {
        ReleaseCommitError::git(
            format!("could not find parent commit {expected_parent}"),
            source,
        )
    })?;
    let tree = changed_tree(&repository, &parent, files)?;
    let signature = commit_signature(&repository)?;
    let message = format!("{subject}\n\n{IMPURE_TRAILER}: {version}");
    repository
        .commit(None, &signature, &signature, &message, &tree, &[&parent])
        .map_err(|source| ReleaseCommitError::git("could not create the impure commit", source))
}

/// Detaches `HEAD` at `commit` if it is still at `expected_parent`. No branch moves.
pub fn detach_head(
    repository_path: impl AsRef<Path>,
    expected_parent: Oid,
    commit: Oid,
) -> Result<(), ReleaseCommitError> {
    let repository = Repository::open(repository_path)
        .map_err(|source| ReleaseCommitError::git("could not open Git repository", source))?;
    let head = repository
        .head()
        .ok()
        .and_then(|head| head.peel_to_commit().ok())
        .map(|head| head.id());
    if head != Some(expected_parent) {
        return Err(ReleaseCommitError::HeadMoved {
            expected: expected_parent,
            actual: head,
            commit,
        });
    }
    repository.set_head_detached(commit).map_err(|source| {
        ReleaseCommitError::git(format!("could not detach HEAD at {commit}"), source)
    })
}

/// The identity from the Git configuration, as `git commit` would use it, without a fallback.
fn commit_signature(
    repository: &Repository,
) -> Result<git2::Signature<'static>, ReleaseCommitError> {
    repository.signature().map_err(|source| {
        if source.code() == ErrorCode::NotFound {
            ReleaseCommitError::MissingIdentity
        } else {
            ReleaseCommitError::git("could not read Git author configuration", source)
        }
    })
}

/// The tree of `parent` with `files` replaced.
fn changed_tree<'r>(
    repository: &'r Repository,
    parent: &git2::Commit<'_>,
    files: &[ReleaseFile],
) -> Result<git2::Tree<'r>, ReleaseCommitError> {
    let mut tree_id = parent.tree_id();
    let mut paths = HashSet::new();

    for file in files {
        let components = path_components(&file.path)?;
        if !paths.insert(file.path.clone()) {
            return Err(ReleaseCommitError::InvalidPath {
                path: file.path.clone(),
                reason: "path is changed more than once",
            });
        }
        let blob = repository.blob(&file.contents).map_err(|source| {
            ReleaseCommitError::git(
                format!("could not write blob for {}", file.path.display()),
                source,
            )
        })?;
        tree_id = update_tree(repository, Some(tree_id), &components, blob, &file.path)?;
    }

    repository.find_tree(tree_id).map_err(|source| {
        ReleaseCommitError::git(format!("could not read release tree {tree_id}"), source)
    })
}

pub fn create_release_commit(
    repository_path: impl AsRef<Path>,
    branch: &str,
    expected_parent: Oid,
    subject: &str,
    files: &[ReleaseFile],
    trusted_predecessor: Option<&TrustedPredecessor>,
) -> Result<Oid, ReleaseCommitError> {
    let repository = Repository::open(repository_path)
        .map_err(|source| ReleaseCommitError::git("could not open Git repository", source))?;
    let parent = repository.find_commit(expected_parent).map_err(|source| {
        ReleaseCommitError::git(
            format!("could not find parent commit {expected_parent}"),
            source,
        )
    })?;
    let tree = changed_tree(&repository, &parent, files)?;
    let signature = commit_signature(&repository)?;
    let message = trusted_predecessor.map_or_else(
        || subject.to_owned(),
        |trusted| format!("{subject}\n\n{}", trusted.trailer()),
    );
    let commit = repository
        .commit(None, &signature, &signature, &message, &tree, &[&parent])
        .map_err(|source| ReleaseCommitError::git("could not create release commit", source))?;

    match repository.reference_matching(branch, commit, true, expected_parent, subject) {
        Ok(_) => Ok(commit),
        Err(source) if matches!(source.code(), ErrorCode::Modified | ErrorCode::NotFound) => {
            let actual = repository
                .find_reference(branch)
                .ok()
                .and_then(|reference| reference.target());
            Err(ReleaseCommitError::BranchMoved {
                branch: branch.into(),
                expected: expected_parent,
                actual,
                commit,
            })
        }
        Err(source) => Err(ReleaseCommitError::git(
            format!("could not move {branch} to release commit {commit}"),
            source,
        )),
    }
}

fn path_components(path: &Path) -> Result<Vec<&str>, ReleaseCommitError> {
    let invalid = |reason| ReleaseCommitError::InvalidPath {
        path: path.to_owned(),
        reason,
    };
    if path.as_os_str().is_empty() || path.to_string_lossy().contains('\\') {
        return Err(invalid("path must be repository-relative"));
    }

    let mut components = Vec::new();
    for component in path.components() {
        let Component::Normal(component) = component else {
            return Err(invalid("path must be repository-relative"));
        };
        let component = component
            .to_str()
            .ok_or_else(|| invalid("path must be valid UTF-8"))?;
        if component == ".git" {
            return Err(invalid("path must not enter .git"));
        }
        components.push(component);
    }
    if components.is_empty() {
        return Err(invalid("path must name a file"));
    }
    Ok(components)
}

fn update_tree(
    repository: &Repository,
    base: Option<Oid>,
    components: &[&str],
    blob: Oid,
    path: &Path,
) -> Result<Oid, ReleaseCommitError> {
    let base_tree = base
        .map(|id| repository.find_tree(id))
        .transpose()
        .map_err(|source| ReleaseCommitError::git("could not read base tree", source))?;
    let mut builder = repository
        .treebuilder(base_tree.as_ref())
        .map_err(|source| ReleaseCommitError::git("could not edit release tree", source))?;
    let name = components[0];

    if components.len() == 1 {
        let mode = match base_tree.as_ref().and_then(|tree| tree.get_name(name)) {
            Some(entry) if entry.kind() == Some(ObjectType::Blob) => entry.filemode(),
            Some(_) => {
                return Err(ReleaseCommitError::InvalidPath {
                    path: path.to_owned(),
                    reason: "path names a directory",
                });
            }
            None => 0o100644,
        };
        builder.insert(name, blob, mode).map_err(|source| {
            ReleaseCommitError::git(format!("could not update {}", path.display()), source)
        })?;
    } else {
        let subtree = match base_tree.as_ref().and_then(|tree| tree.get_name(name)) {
            Some(entry) if entry.kind() == Some(ObjectType::Tree) => Some(entry.id()),
            Some(_) => {
                return Err(ReleaseCommitError::InvalidPath {
                    path: path.to_owned(),
                    reason: "a parent component is not a directory",
                });
            }
            None => None,
        };
        let subtree = update_tree(repository, subtree, &components[1..], blob, path)?;
        builder.insert(name, subtree, 0o040000).map_err(|source| {
            ReleaseCommitError::git(format!("could not update {}", path.display()), source)
        })?;
    }

    builder
        .write()
        .map_err(|source| ReleaseCommitError::git("could not write release tree", source))
}

#[derive(Debug)]
pub enum ReleaseCommitError {
    BranchMoved {
        branch: String,
        expected: Oid,
        actual: Option<Oid>,
        commit: Oid,
    },
    /// `HEAD` no longer names the commit that `prepare --impure` built on.
    HeadMoved {
        expected: Oid,
        actual: Option<Oid>,
        commit: Oid,
    },
    InvalidPath {
        path: PathBuf,
        reason: &'static str,
    },
    InvalidMessage(String),
    /// Git has no `user.name` or `user.email` to commit with.
    MissingIdentity,
    Git {
        operation: String,
        source: git2::Error,
    },
}

impl ReleaseCommitError {
    fn git(operation: impl Into<String>, source: git2::Error) -> Self {
        Self::Git {
            operation: operation.into(),
            source,
        }
    }
}

impl fmt::Display for ReleaseCommitError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BranchMoved {
                branch,
                expected,
                actual,
                commit,
            } => write!(
                formatter,
                "refused to move {branch} to release commit {commit}: expected {expected}, found {}",
                actual.map_or_else(|| "no commit".into(), |actual| actual.to_string())
            ),
            Self::HeadMoved {
                expected,
                actual,
                commit,
            } => write!(
                formatter,
                "refused to detach HEAD at impure commit {commit}: expected HEAD at {expected}, found {}",
                actual.map_or_else(|| "no commit".into(), |actual| actual.to_string())
            ),
            Self::InvalidMessage(message) => formatter.write_str(message),
            Self::MissingIdentity => formatter.write_str(
                "no Git identity to commit with; set user.name and user.email, such as with `git config user.name \"Release Bot\"` and `git config user.email bot@example.com`",
            ),
            Self::InvalidPath { path, reason } => {
                write!(
                    formatter,
                    "invalid release path {}: {reason}",
                    path.display()
                )
            }
            Self::Git { operation, source } => write!(formatter, "{operation}: {source}"),
        }
    }
}

impl Error for ReleaseCommitError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Git { source, .. } => Some(source),
            Self::BranchMoved { .. }
            | Self::HeadMoved { .. }
            | Self::InvalidPath { .. }
            | Self::InvalidMessage(_)
            | Self::MissingIdentity => None,
        }
    }
}
