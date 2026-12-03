//! The npm publisher: publishes a package tarball that the flake builds to an npm registry, with
//! one dist-tag, and moves alias dist-tags such as `latest` through the dist-tag API.
//!
//! Presswerk never packs: the tarball is published as it is. It reads only what the publish
//! request needs from it, its `package.json`, and compares the name and version found there with
//! the declaration and the release. A version that already exists matches when the registry's
//! `dist.integrity` (sha512) equals the tarball's.

use crate::declaration::DeclarationError;
use crate::publication::{
    ArtifactKind, ArtifactStep, ArtifactSteps, AssetStep, PublicationError, PublisherState, Release,
};
use crate::publishers::shared::alias::{self, Position};
use crate::publishers::shared::secrets::{Credential, Secrets};
use crate::publishers::{
    Completeness, Context, Description, EmbeddedVersion, Labels, Publisher, PublisherType,
    ReplacedArtifact, WarningLevel, shared, stored_file,
};
use flate2::read::GzDecoder;
use regex::Regex;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha1::Sha1;
use sha2::{Digest, Sha512};
use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, OnceLock};
use std::time::Duration;
use url::Url;

/// The package version of a release.
pub const PACKAGE: ArtifactKind = ArtifactKind::new("package", "published");
/// A dist-tag that follows the highest final version, such as `latest`.
pub const ALIAS: ArtifactKind = ArtifactKind::new("alias", "set");
/// The dist-tag that the version is uploaded with, such as `rc` or `pr-217`.
pub const TAG: ArtifactKind = ArtifactKind::new("tag", "set");

const LABELS: Labels = Labels {
    publisher: "registry",
    artifacts: "dist-tags",
};

/// The throwaway dist-tag that an upload under `publish --impure` carries, so that the declared
/// tag can then move only forward through the dist-tag API. It is removed right after.
pub const UPLOAD_TAG: &str = "presswerk-upload";

/// The npm documentation that states which dist-tags npm refuses.
pub const DIST_TAG_RULE: &str = "https://docs.npmjs.com/cli/commands/npm-dist-tag#caveats";

/// How long `publish` waits, one delay after another, for a registry to show a version it
/// accepted, since some serve package documents from a cache.
const VERIFY_DELAYS: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];

/// `publishers.npm.<name>`: a package tarball published to an npm registry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NpmDeclaration {
    /// The package name, such as `@scope/package`, which the tarball's `package.json` names too.
    pub name: String,
    /// The store path of the tarball, or of a directory that holds exactly one `.tgz`.
    pub package: String,
    /// The registry's base URL, such as `https://registry.npmjs.org`.
    pub registry: String,
    pub access: Access,
    /// The dist-tag sent with the upload of every version; never moved afterwards. Without it,
    /// final versions are uploaded with `latest` and pre-releases with their first identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    /// Dist-tag templates that move to a higher final version, such as `latest`.
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<Credential>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<Credential>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<Credential>,
}

/// Who may install the package, as the registry records it with the first upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Public,
    Restricted,
}

impl Access {
    fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Restricted => "restricted",
        }
    }
}

/// How a registry is authenticated.
#[derive(Clone, PartialEq, Eq)]
pub enum Authentication {
    Token(String),
    Basic { username: String, password: String },
}

impl fmt::Debug for Authentication {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Token(_) => "Token([redacted])",
            Self::Basic { .. } => "Basic([redacted])",
        })
    }
}

impl Authentication {
    fn header(&self) -> String {
        match self {
            Self::Token(token) => format!("Bearer {token}"),
            Self::Basic { username, password } => {
                format!("Basic {}", shared::base64(format!("{username}:{password}")))
            }
        }
    }
}

/// Whether a dist-tag looks like a version or a range, which npm refuses, such as `1.2`, `v1`,
/// `x`, or `||`. Follows the grammar of npm's `semver.validRange`, without its loose mode: every
/// tag it reads as a range is rejected, and so are a few odd forms it does not, such as `x.1`.
/// Nix checks the same.
#[must_use]
pub fn looks_like_version(tag: &str) -> bool {
    tag.split("||").all(|range| is_range(range.trim()))
}

/// One range between `||`: empty, a hyphen range, or comparators separated by whitespace, where
/// an operator may stand apart from its version.
fn is_range(range: &str) -> bool {
    static PATTERNS: LazyLock<(Regex, Regex, Regex)> = LazyLock::new(|| {
        let part = "(?:[xX*]|0|[1-9][0-9]*)";
        let identifier = "(?:0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)";
        let partial = format!(
            r"{part}(?:\.{part}(?:\.{part}(?:-{identifier}(?:\.{identifier})*)?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?)?)?"
        );
        let regex = |pattern: &str| Regex::new(pattern).expect("the range patterns are valid");
        (
            regex(&format!(r"^[v=\s]*{partial}\s+-\s+[v=\s]*{partial}$")),
            regex(&format!(r"^{OPERATOR}?[v=]*{partial}$")),
            regex(&format!("^{OPERATOR}$")),
        )
    });
    let (hyphen, comparator, operator) = &*PATTERNS;
    if range.is_empty() || hyphen.is_match(range) {
        return true;
    }
    let mut comparators: Vec<String> = Vec::new();
    for token in range.split_whitespace() {
        match comparators.last_mut() {
            Some(last) if operator.is_match(last) => last.push_str(token),
            _ => comparators.push(token.to_owned()),
        }
    }
    comparators
        .iter()
        .all(|candidate| comparator.is_match(candidate))
}

/// A comparison operator of a range.
const OPERATOR: &str = r"(?:<=|>=|<|>|=|~>?|\^)";

fn version_like_error(what: &str, tag: &str) -> String {
    format!(
        "npm {what} {tag:?} looks like a version or range, which npm refuses as a dist-tag ({DIST_TAG_RULE})"
    )
}

impl NpmDeclaration {
    fn validate(&self) -> Result<(), String> {
        let valid_name = match self.name.split_once('/') {
            None => !self.name.is_empty() && !self.name.starts_with('@'),
            Some((scope, name)) => {
                scope.len() > 1 && scope.starts_with('@') && !name.is_empty() && !name.contains('/')
            }
        };
        if !valid_name {
            return Err(format!(
                "npm package name {:?} must be a name or @scope/name",
                self.name
            ));
        }
        if !self.package.starts_with('/') {
            return Err(format!(
                "the npm package must be an absolute store path, not {:?}",
                self.package
            ));
        }
        registry_url(&self.registry)?;
        if let Some(tag) = &self.tag
            && looks_like_version(tag)
        {
            return Err(version_like_error("tag", tag));
        }
        if self.tag.as_deref() == Some(UPLOAD_TAG)
            || self.aliases.iter().any(|alias| alias == UPLOAD_TAG)
        {
            return Err(format!(
                "npm dist-tag {UPLOAD_TAG:?} is reserved for the uploads of `publish --impure`"
            ));
        }
        if let Some(alias) = alias::single_version_template(&self.aliases) {
            return Err(format!(
                "npm alias {alias:?} must not contain {{version}}, which names a single version; the release's own dist-tag is tag"
            ));
        }
        render_aliases(self.final_tag(), &self.aliases, &Version::new(1, 2, 3))?;
        self.authentication_shape()
    }

    fn authentication_shape(&self) -> Result<(), String> {
        let invalid = |error: DeclarationError| error.to_string();
        match (&self.token, &self.username, &self.password) {
            (Some(token), None, None) => token.validate_secret("npm token").map_err(invalid),
            (None, Some(username), Some(password)) => {
                username.validate().map_err(invalid)?;
                password
                    .validate_secret("npm registry password")
                    .map_err(invalid)
            }
            _ => Err("an npm publisher needs either token, or username and password".into()),
        }
    }

    /// The registry's authentication, from the resolved secrets.
    fn authentication(&self, secrets: &Secrets) -> Result<Authentication, PublicationError> {
        match (&self.token, &self.username, &self.password) {
            (Some(token), _, _) => Ok(Authentication::Token(secrets.get(token)?)),
            (None, Some(username), Some(password)) => Ok(Authentication::Basic {
                username: secrets.get(username)?,
                password: secrets.get(password)?,
            }),
            _ => Err(PublicationError::new(
                "an npm publisher needs either token, or username and password",
            )),
        }
    }

    fn credentials(&self) -> Vec<(&'static str, &Credential)> {
        [
            ("token", &self.token),
            ("username", &self.username),
            ("password", &self.password),
        ]
        .into_iter()
        .filter_map(|(option, credential)| {
            credential.as_ref().map(|credential| (option, credential))
        })
        .collect()
    }
}

/// The registry's base URL: HTTP(S), without credentials, query, or fragment.
fn registry_url(registry: &str) -> Result<Url, String> {
    let url = Url::parse(registry)
        .map_err(|error| format!("invalid npm registry URL {registry:?}: {error}"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.cannot_be_a_base()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(format!(
            "npm registry {registry:?} must be an HTTP(S) base URL without credentials, query, or fragment"
        ));
    }
    // Claims name the registry as written, so it must be written the one way the client reads it:
    // a lowercase host, no default port, and no empty path segment.
    let canonical = url.as_str().trim_end_matches('/');
    if canonical != registry.trim_end_matches('/') || url.path().contains("//") {
        return Err(format!(
            "npm registry {registry:?} must be written canonically, such as {canonical:?}, so that claims recognize it"
        ));
    }
    Ok(url)
}

/// Renders the alias templates for a version and checks that each is a dist-tag npm accepts,
/// other than `tag`, and declared once.
pub fn render_aliases(
    tag: &str,
    aliases: &[String],
    version: &Version,
) -> Result<Vec<String>, String> {
    let mut seen = HashSet::from([tag.to_owned()]);
    let rendered = alias::render(aliases, version);
    for (template, alias) in aliases.iter().zip(&rendered) {
        if looks_like_version(alias) {
            return Err(version_like_error(
                "alias",
                &format!("{template}, which renders to {alias} for version {version},"),
            ));
        }
        if alias == tag {
            return Err(format!(
                "npm alias {template:?} is the tag {tag:?}; the tag is set with the upload and never moved, so it cannot also be an alias"
            ));
        }
        if !seen.insert(alias.clone()) {
            return Err(format!(
                "npm alias {alias:?} is declared twice for version {version}"
            ));
        }
    }
    Ok(rendered)
}

/// What a registry knows about a package.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Packument {
    /// Every dist-tag with the version it points to.
    pub dist_tags: BTreeMap<String, String>,
    /// Every version with its `dist.integrity`, if the registry reports one.
    pub versions: BTreeMap<String, Option<String>>,
}

impl Packument {
    /// Decodes a package document, full or abbreviated.
    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Dist {
            integrity: Option<String>,
        }
        #[derive(Deserialize)]
        struct Manifest {
            dist: Option<Dist>,
        }
        #[derive(Deserialize)]
        struct Document {
            #[serde(rename = "dist-tags", default)]
            dist_tags: BTreeMap<String, String>,
            #[serde(default)]
            versions: BTreeMap<String, Manifest>,
        }
        let document: Document =
            serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
        Ok(Self {
            dist_tags: document.dist_tags,
            versions: document
                .versions
                .into_iter()
                .map(|(version, manifest)| (version, manifest.dist.and_then(|dist| dist.integrity)))
                .collect(),
        })
    }
}

/// Why a dist-tag could not be set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DistTagError {
    /// The registry has no dist-tag API, with what it answered.
    Unsupported(String),
    Failed(String),
}

/// The requests the npm publisher makes, so tests can replace the registry.
pub trait NpmRegistry: fmt::Debug + Send + Sync {
    /// The package document of `name`; `None` if the package does not exist.
    fn packument(&self, name: &str) -> Result<Option<Packument>, PublicationError>;
    /// Uploads a new version, as `npm publish` does.
    fn publish(&self, name: &str, document: &Value) -> Result<(), PublicationError>;
    /// The dist-tags of `name` from the dist-tag API, which reflects the registry's current state
    /// rather than a cached package document.
    fn dist_tags(&self, name: &str) -> Result<BTreeMap<String, String>, DistTagError>;
    /// Points the dist-tag `tag` of `name` at `version`.
    fn set_dist_tag(&self, name: &str, tag: &str, version: &str) -> Result<(), DistTagError>;
    /// Removes the dist-tag `tag` of `name`.
    fn remove_dist_tag(&self, name: &str, tag: &str) -> Result<(), DistTagError>;
}

/// An npm registry over HTTP.
#[derive(Clone)]
pub struct RegistryClient {
    agent: ureq::Agent,
    base: Url,
    authentication: Option<Authentication>,
}

impl fmt::Debug for RegistryClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RegistryClient")
            .field("base", &self.base.as_str())
            .field("authentication", &self.authentication)
            .finish_non_exhaustive()
    }
}

/// How long a request may wait to connect, and for each read or write once connected.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const IO_TIMEOUT: Duration = Duration::from_secs(120);

impl RegistryClient {
    /// A client for the registry at `registry`, anonymous without `authentication`.
    pub fn new(
        registry: &str,
        authentication: Option<Authentication>,
    ) -> Result<Self, PublicationError> {
        Ok(Self {
            agent: Self::agent(CONNECT_TIMEOUT, IO_TIMEOUT),
            base: registry_url(registry).map_err(PublicationError::new)?,
            authentication,
        })
    }

    /// Replaces the deadlines of every request, such as for a test against a stalled registry.
    #[must_use]
    pub fn with_timeouts(mut self, connect: Duration, io: Duration) -> Self {
        self.agent = Self::agent(connect, io);
        self
    }

    /// An agent whose requests cannot stall: a registry that stops answering for longer than a
    /// read or write may wait fails the request. ureq has no overall deadline that keeps these.
    fn agent(connect: Duration, io: Duration) -> ureq::Agent {
        ureq::AgentBuilder::new()
            .timeout_connect(connect)
            .timeout_read(io)
            .timeout_write(io)
            .build()
    }

    /// What a failed request answered, for an error message. A registry may echo what it was
    /// sent, so the `Authorization` header as sent is redacted, not only the secrets themselves.
    fn failure(&self, error: ureq::Error) -> (Option<u16>, String) {
        let (status, message) = match error {
            ureq::Error::Status(status, response) => {
                // Redacted before it is shortened, so no echoed credential is cut in half.
                let body = self.redact(&response.into_string().unwrap_or_default());
                let detail = serde_json::from_str::<Value>(&body)
                    .ok()
                    .and_then(|body| {
                        body.get("error")
                            .or_else(|| body.get("message"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    })
                    .unwrap_or_else(|| body.chars().take(200).collect());
                let detail = detail.trim();
                let message = if detail.is_empty() {
                    format!("HTTP {status}")
                } else {
                    format!("HTTP {status}: {detail}")
                };
                (Some(status), message)
            }
            ureq::Error::Transport(error) => (None, error.to_string()),
        };
        (status, self.redact(&message))
    }

    fn redact(&self, text: &str) -> String {
        let mut text = text.to_owned();
        if let Some(authentication) = &self.authentication {
            let header = authentication.header();
            let mut sent = vec![header.clone()];
            sent.extend(header.split_once(' ').map(|(_, value)| value.to_owned()));
            if let Authentication::Basic { username, password } = authentication {
                sent.extend([password.clone(), format!("{username}:{password}")]);
            }
            if let Authentication::Token(token) = authentication {
                sent.push(token.clone());
            }
            sent.sort_by_key(|value| std::cmp::Reverse(value.len()));
            for value in sent.iter().filter(|value| !value.is_empty()) {
                text = text.replace(value.as_str(), "[redacted]");
            }
        }
        shared::secrets::redact(&text)
    }

    /// The URL of `segments` below the registry; a scoped name is one segment, `@scope%2Fname`.
    fn url(&self, segments: &[&str]) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut()
            .expect("the registry URL is a base")
            .pop_if_empty()
            .extend(segments);
        url
    }

    fn request(&self, method: &str, url: &Url) -> ureq::Request {
        let request = self
            .agent
            .request(method, url.as_str())
            .set("User-Agent", "presswerk");
        match &self.authentication {
            Some(authentication) => request.set("Authorization", &authentication.header()),
            None => request,
        }
    }
}

impl NpmRegistry for RegistryClient {
    fn packument(&self, name: &str) -> Result<Option<Packument>, PublicationError> {
        let url = self.url(&[name]);
        let response = self
            .request("GET", &url)
            // The abbreviated document holds every integrity and dist-tag; registries without it
            // answer with the full one.
            .set(
                "Accept",
                "application/vnd.npm.install-v1+json; q=1.0, application/json; q=0.8, */*",
            )
            .set("Cache-Control", "no-cache")
            .call();
        match response {
            Ok(response) => {
                let mut bytes = Vec::new();
                response
                    .into_reader()
                    .read_to_end(&mut bytes)
                    .map_err(|error| {
                        PublicationError::new(format!("could not read {name} from {url}: {error}"))
                    })?;
                Packument::from_json(&bytes).map(Some).map_err(|error| {
                    PublicationError::new(format!("could not decode {name} from {url}: {error}"))
                })
            }
            Err(ureq::Error::Status(404, _)) => Ok(None),
            Err(error) => Err(PublicationError::new(format!(
                "could not read {name} from {url}: {}",
                self.failure(error).1
            ))),
        }
    }

    fn publish(&self, name: &str, document: &Value) -> Result<(), PublicationError> {
        let url = self.url(&[name]);
        self.request("PUT", &url)
            .set("npm-command", "publish")
            .send_json(document)
            .map(drop)
            .map_err(|error| {
                PublicationError::new(format!(
                    "{url} refused to publish {name}: {}",
                    self.failure(error).1
                ))
            })
    }

    fn dist_tags(&self, name: &str) -> Result<BTreeMap<String, String>, DistTagError> {
        let url = self.url(&["-", "package", name, "dist-tags"]);
        match self
            .request("GET", &url)
            .set("npm-command", "dist-tag")
            .set("Cache-Control", "no-cache")
            .call()
        {
            Ok(response) => response.into_json().map_err(|error| {
                DistTagError::Failed(format!(
                    "could not decode the dist-tags of {name}: {}",
                    self.redact(&error.to_string())
                ))
            }),
            Err(error) => match self.failure(error) {
                (Some(404 | 405 | 501), message) => Err(DistTagError::Unsupported(message)),
                (_, message) => Err(DistTagError::Failed(format!(
                    "could not read the dist-tags of {name}: {message}"
                ))),
            },
        }
    }

    fn set_dist_tag(&self, name: &str, tag: &str, version: &str) -> Result<(), DistTagError> {
        let url = self.url(&["-", "package", name, "dist-tags", tag]);
        match self
            .request("PUT", &url)
            .set("npm-command", "dist-tag")
            .send_json(json!(version))
        {
            Ok(_) => Ok(()),
            Err(error) => match self.failure(error) {
                (Some(404 | 405 | 501), message) => Err(DistTagError::Unsupported(message)),
                (_, message) => Err(DistTagError::Failed(format!(
                    "could not set dist-tag {tag} of {name}: {message}"
                ))),
            },
        }
    }

    fn remove_dist_tag(&self, name: &str, tag: &str) -> Result<(), DistTagError> {
        let url = self.url(&["-", "package", name, "dist-tags", tag]);
        match self
            .request("DELETE", &url)
            .set("npm-command", "dist-tag")
            .call()
        {
            Ok(_) => Ok(()),
            Err(error) => match self.failure(error) {
                (Some(404 | 405 | 501), message) => Err(DistTagError::Unsupported(message)),
                (_, message) => Err(DistTagError::Failed(format!(
                    "could not remove dist-tag {tag} of {name}: {message}"
                ))),
            },
        }
    }
}

/// The tarball of a release, with what its `package.json` says and its digests.
#[derive(Debug, Clone)]
pub struct LocalPackage {
    bytes: Vec<u8>,
    manifest: Map<String, Value>,
    /// The `sha512-…` integrity, as registries report it.
    integrity: String,
    /// The SHA-1 digest in hex, which registries still expect as `dist.shasum`.
    shasum: String,
}

impl LocalPackage {
    /// Reads the tarball at `path`, or the one `.tgz` in the directory at `path`.
    pub fn read(path: &Path) -> Result<Self, PublicationError> {
        let tarball = tarball_path(path).map_err(PublicationError::new)?;
        let bytes = std::fs::read(&tarball).map_err(|error| {
            PublicationError::new(format!(
                "could not read npm package {}: {error}",
                tarball.display()
            ))
        })?;
        Self::from_bytes(bytes).map_err(|error| {
            PublicationError::new(format!("npm package {}: {error}", tarball.display()))
        })
    }

    /// Reads a gzipped package tarball, whose `package.json` lies in its top directory, such as
    /// `package/package.json`.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        let mut archive = tar::Archive::new(GzDecoder::new(bytes.as_slice()));
        let mut manifest = None;
        for entry in archive.entries().map_err(|error| error.to_string())? {
            let mut entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path().map_err(|error| error.to_string())?;
            let components: Vec<_> = path.components().collect();
            if components.len() != 2 || components[1].as_os_str() != "package.json" {
                continue;
            }
            let mut contents = Vec::new();
            entry
                .read_to_end(&mut contents)
                .map_err(|error| error.to_string())?;
            manifest = Some(
                serde_json::from_slice::<Map<String, Value>>(&contents)
                    .map_err(|error| format!("package.json is no JSON object: {error}"))?,
            );
            break;
        }
        let manifest = manifest.ok_or("the tarball holds no package.json in its top directory")?;
        for field in ["name", "version"] {
            if !manifest.get(field).is_some_and(Value::is_string) {
                return Err(format!("package.json has no {field}"));
            }
        }
        Ok(Self {
            integrity: format!("sha512-{}", shared::base64(Sha512::digest(&bytes))),
            shasum: Sha1::digest(&bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect(),
            bytes,
            manifest,
        })
    }

    #[must_use]
    pub fn name(&self) -> &str {
        self.manifest["name"].as_str().unwrap_or_default()
    }

    #[must_use]
    pub fn version(&self) -> &str {
        self.manifest["version"].as_str().unwrap_or_default()
    }

    #[must_use]
    pub fn integrity(&self) -> &str {
        &self.integrity
    }

    /// The document `npm publish` sends for this tarball: the version's manifest, the dist-tag
    /// `tag`, and the tarball as an attachment.
    #[must_use]
    pub fn publish_document(&self, registry: &str, tag: &str, access: Access) -> Value {
        let name = self.name();
        let version = self.version();
        let filename = format!("{name}-{version}.tgz");
        let mut manifest = self.manifest.clone();
        manifest.insert("_id".into(), json!(format!("{name}@{version}")));
        let mut dist = manifest
            .remove("dist")
            .and_then(|dist| match dist {
                Value::Object(dist) => Some(dist),
                _ => None,
            })
            .unwrap_or_default();
        dist.insert("integrity".into(), json!(self.integrity));
        dist.insert("shasum".into(), json!(self.shasum));
        dist.insert(
            "tarball".into(),
            json!(format!(
                "{}/{name}/-/{filename}",
                registry.trim_end_matches('/')
            )),
        );
        manifest.insert("dist".into(), Value::Object(dist));
        let mut document = json!({
            "_id": name,
            "name": name,
            "dist-tags": { tag: version },
            "versions": { version: manifest },
            "access": access.as_str(),
            "_attachments": {
                filename: {
                    "content_type": "application/octet-stream",
                    "data": shared::base64(&self.bytes),
                    "length": self.bytes.len(),
                }
            }
        });
        if let Some(description) = self.manifest.get("description") {
            document["description"] = description.clone();
        }
        document
    }
}

/// The tarball at `path`: the path itself, or the one `.tgz` in the directory at `path`.
fn tarball_path(path: &Path) -> Result<PathBuf, String> {
    if !path.is_dir() {
        return Ok(path.to_owned());
    }
    let entries = std::fs::read_dir(path)
        .map_err(|error| format!("could not list {}: {error}", path.display()))?;
    let mut tarballs = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("could not list {}: {error}", path.display()))?;
        if entry
            .path()
            .extension()
            .is_some_and(|extension| extension == "tgz")
        {
            tarballs.push(entry.path());
        }
    }
    match tarballs.as_slice() {
        [tarball] => Ok(tarball.clone()),
        _ => Err(format!(
            "{} must be a package tarball or a directory with exactly one .tgz, but holds {}",
            path.display(),
            tarballs.len()
        )),
    }
}

/// Whether a registry's `dist.integrity` names the same tarball as `local`, a `sha512-…`
/// integrity. Without a sha512 hash, it cannot tell.
fn integrity_matches(remote: &str, local: &str) -> Option<bool> {
    let hashes: Vec<_> = remote
        .split_whitespace()
        .filter(|hash| hash.starts_with("sha512-"))
        // Options after `?` are no part of the hash.
        .map(|hash| hash.split('?').next().unwrap_or(hash))
        .collect();
    (!hashes.is_empty()).then(|| hashes.contains(&local))
}

/// The `npm` publisher type.
#[derive(Debug)]
pub struct Npm {
    declaration: NpmDeclaration,
    /// Built on first use, once the credentials are known.
    runner: OnceLock<NpmPublisher>,
}

impl Npm {
    #[must_use]
    pub fn declaration(&self) -> &NpmDeclaration {
        &self.declaration
    }

    fn runner(&self, ctx: &Context) -> Result<&NpmPublisher, PublicationError> {
        if let Some(runner) = self.runner.get() {
            return Ok(runner);
        }
        let declaration = &self.declaration;
        let client = RegistryClient::new(
            &declaration.registry,
            Some(declaration.authentication(&ctx.session.secrets)?),
        )?;
        let runner = NpmPublisher::new(Box::new(client), declaration.clone())
            .with_impure(ctx.session.impure);
        Ok(self.runner.get_or_init(|| runner))
    }
}

impl PublisherType for Npm {
    const NAME: &'static str = "npm";

    fn from_declaration(declaration: &Value) -> Result<Self, DeclarationError> {
        let declaration: NpmDeclaration = shared::decode(declaration)?;
        declaration.validate().map_err(DeclarationError::Invalid)?;
        Ok(Self {
            declaration,
            runner: OnceLock::new(),
        })
    }

    /// Replaces the package tarball; its version is the one in `package/package.json`.
    fn replace_artifacts(
        declaration: &mut Value,
        files: &[PathBuf],
        stored: &Path,
    ) -> Result<Vec<ReplacedArtifact>, String> {
        let [file] = files else {
            return Err(format!(
                "an npm publisher takes exactly one package tarball, given {}",
                files.len()
            ));
        };
        if file.extension().is_none_or(|extension| extension != "tgz") {
            return Err(format!(
                "{} is no npm package tarball (.tgz)",
                file.display()
            ));
        }
        let package = LocalPackage::read(file).map_err(|error| error.to_string())?;
        declaration["package"] = Value::String(stored_file(stored, file)?);
        Ok(vec![ReplacedArtifact {
            path: file.clone(),
            version: EmbeddedVersion::SemVer(package.version().to_owned()),
        }])
    }
}

impl Publisher for Npm {
    fn credentials(&self) -> Vec<(&'static str, &Credential)> {
        self.declaration.credentials()
    }

    fn describe(&self, version: &Version, _tag: &str) -> Result<Description, String> {
        describe(&self.declaration, version)
    }

    fn artifacts(&self) -> Vec<(String, String)> {
        vec![("package".into(), self.declaration.package.clone())]
    }

    /// Reads with the credentials if they are set, and anonymously otherwise, as for a public
    /// package.
    fn completeness(
        &self,
        release: &Release,
        ctx: &Context,
    ) -> Result<Completeness, PublicationError> {
        let declaration = &self.declaration;
        let secrets = &ctx.session.secrets;
        let authentication = if declaration
            .credentials()
            .iter()
            .all(|(_, credential)| secrets.is_set(credential))
        {
            Some(declaration.authentication(secrets)?)
        } else {
            None
        };
        let client = RegistryClient::new(&declaration.registry, authentication)?;
        Ok(completeness_with(&client, declaration, release))
    }

    fn state(&self, release: &Release, ctx: &Context) -> Result<PublisherState, PublicationError> {
        self.runner(ctx)?.state(release, ctx)
    }

    fn publish(&self, release: &Release, ctx: &Context) -> Result<ArtifactSteps, PublicationError> {
        self.runner(ctx)?.publish(release, ctx)
    }

    fn complete_steps(
        &self,
        release: &Release,
        ctx: &Context,
    ) -> Result<ArtifactSteps, PublicationError> {
        self.runner(ctx)?.complete_steps(release, ctx)
    }

    fn labels(&self) -> Labels {
        LABELS
    }

    fn check_impure(&self) -> Result<(), String> {
        match alias::partial_version_template(&self.declaration.aliases) {
            Some(alias) => Err(format!(
                "npm alias {alias:?} follows part of the version, which `publish --impure` must not move; override the aliases of this profile, such as with lib.mkForce"
            )),
            None => Ok(()),
        }
    }
}

impl NpmDeclaration {
    /// The dist-tag that final versions are uploaded with: `tag`, or `latest` without it.
    #[must_use]
    pub fn final_tag(&self) -> &str {
        self.tag.as_deref().unwrap_or("latest")
    }
}

/// The dist-tag that `version` is uploaded with. A declared `tag` is used for every version, but
/// a pre-release never takes `latest`. Without `tag`, a final version takes `latest` and a
/// pre-release its first pre-release identifier, such as `rc` for `1.4.0-rc.1`; an identifier
/// that npm would refuse, or that is `latest` or one of the aliases, fails.
pub fn upload_tag(declaration: &NpmDeclaration, version: &Version) -> Result<String, String> {
    if version.pre.is_empty() {
        return Ok(declaration.final_tag().to_owned());
    }
    if let Some(tag) = &declaration.tag {
        if tag == "latest" {
            return Err(format!(
                "npm cannot upload pre-release {version} with its tag \"latest\"; latest only follows final versions, so leave tag unset or declare another one"
            ));
        }
        return Ok(tag.clone());
    }
    let identifier = version.pre.as_str().split('.').next().unwrap_or_default();
    if identifier == "latest" {
        return Err(format!(
            "npm cannot upload pre-release {version} with the dist-tag \"latest\", its first pre-release identifier; latest only follows final versions"
        ));
    }
    if looks_like_version(identifier) {
        return Err(format!(
            "npm cannot upload pre-release {version}: {}",
            version_like_error("dist-tag", identifier)
        ));
    }
    let aliases = render_aliases(declaration.final_tag(), &declaration.aliases, version)?;
    if aliases.iter().any(|alias| alias == identifier) {
        return Err(format!(
            "npm cannot upload pre-release {version} with the dist-tag {identifier:?}, its first pre-release identifier, because it is also an alias"
        ));
    }
    Ok(identifier.to_owned())
}

/// What a release of `version` writes: the version, the dist-tag it is uploaded with, and the
/// aliases.
fn describe(declaration: &NpmDeclaration, version: &Version) -> Result<Description, String> {
    let aliases = render_aliases(declaration.final_tag(), &declaration.aliases, version)?;
    let tag = upload_tag(declaration, version)?;
    Ok(Description {
        target: format!(
            "{}/{}",
            declaration.registry.trim_end_matches('/'),
            declaration.name
        ),
        items: [
            (
                "version".to_owned(),
                format!("{}@{version}", declaration.name),
            ),
            ("tag".to_owned(), tag),
        ]
        .into_iter()
        .chain(aliases.into_iter().map(|alias| ("alias".to_owned(), alias)))
        .collect(),
    })
}

/// Whether the release's version exists in the registry. Its integrity is not compared, since
/// the previous release's tarball is not fetched, and neither the tag nor the aliases count. A
/// registry that cannot be read makes the release `Unknown`.
pub fn completeness_with(
    registry: &dyn NpmRegistry,
    declaration: &NpmDeclaration,
    release: &Release,
) -> Completeness {
    let name = &declaration.name;
    let version = release.version.to_string();
    let reason = match registry.packument(name) {
        Err(error) => return Completeness::Unknown(error.to_string()),
        Ok(Some(packument)) if packument.versions.contains_key(&version) => {
            return Completeness::Complete;
        }
        Ok(Some(_)) => "the version is missing",
        Ok(None) => "the package does not exist",
    };
    Completeness::Incomplete {
        target: format!("npm package {name}@{version} in {}", declaration.registry),
        reason: reason.into(),
    }
}

/// What the registry holds for the release's version.
#[derive(Debug, Clone, PartialEq, Eq)]
enum VersionState {
    Missing,
    Matching,
    Conflicting(String),
}

/// The registry's state for a release, read before anything is written.
#[derive(Debug)]
struct Inspection {
    version: VersionState,
    /// The version that the upload tag points to.
    tag: Option<String>,
    /// Whether `tag` was read through the dist-tag API rather than from the package document.
    tag_is_live: bool,
    /// Whether `publish --impure` still moves the tag forward to the release, or removes a
    /// throwaway tag that a run left behind.
    tag_moves: bool,
    aliases: Vec<(String, Position)>,
}

/// What [`NpmPublisher::upload`] found or did.
#[derive(Debug)]
enum Upload {
    /// The version was there before.
    Existing,
    /// This run's upload was accepted, with the tag it carried.
    Written,
    /// This run's upload failed, but a concurrent run published the same tarball, as the
    /// inspection after it shows.
    Landed(Inspection),
}

/// Publishes one npm package version and moves its aliases.
#[derive(Debug)]
pub struct NpmPublisher {
    registry: Box<dyn NpmRegistry>,
    declaration: NpmDeclaration,
    verify_delays: Vec<Duration>,
    /// Read on first use.
    local: OnceLock<LocalPackage>,
    /// Whether the run is `publish --impure`, whose pre-release moves the aliases forward.
    impure: bool,
}

impl NpmPublisher {
    #[must_use]
    pub fn new(registry: Box<dyn NpmRegistry>, declaration: NpmDeclaration) -> Self {
        Self {
            registry,
            declaration,
            verify_delays: VERIFY_DELAYS.to_vec(),
            local: OnceLock::new(),
            impure: false,
        }
    }

    /// Let a pre-release move the aliases forward, as `publish --impure` does.
    #[must_use]
    pub fn with_impure(mut self, impure: bool) -> Self {
        self.impure = impure;
        self
    }

    /// How long to wait, one delay after another, for the registry to show a published version.
    #[must_use]
    pub fn with_verify_delays(mut self, delays: Vec<Duration>) -> Self {
        self.verify_delays = delays;
        self
    }

    /// The tarball, checked against the declaration's name and the release's version, which the
    /// publish needs anyway.
    fn local(&self, release: &Release) -> Result<&LocalPackage, PublicationError> {
        let local = match self.local.get() {
            Some(local) => local,
            None => {
                let local = LocalPackage::read(Path::new(&self.declaration.package))?;
                self.local.get_or_init(|| local)
            }
        };
        if local.name() != self.declaration.name {
            return Err(PublicationError::new(format!(
                "the npm package {} is named {:?} in its package.json, not {:?}",
                self.declaration.package,
                local.name(),
                self.declaration.name
            )));
        }
        if Version::parse(local.version()).ok().as_ref() != Some(&release.version) {
            return Err(PublicationError::new(format!(
                "the npm package {} has version {:?} in its package.json, not the release version {}",
                self.declaration.package,
                local.version(),
                release.version
            )));
        }
        Ok(local)
    }

    fn reference(&self, version: &Version) -> String {
        format!("{}@{version}", self.declaration.name)
    }

    fn inspect(
        &self,
        release: &Release,
        local: &LocalPackage,
    ) -> Result<Inspection, PublicationError> {
        // Every check and every publication inspects first, so a run that cannot work fails
        // before any publisher writes.
        if self.impure
            && upload_tag(&self.declaration, &release.version).is_ok_and(|tag| tag == UPLOAD_TAG)
        {
            return Err(PublicationError::new(format!(
                "npm cannot upload {} under publish --impure with the dist-tag {UPLOAD_TAG:?}, which it reserves for its uploads",
                self.reference(&release.version)
            )));
        }
        let packument = self
            .registry
            .packument(&self.declaration.name)?
            .unwrap_or_default();
        let version = match packument.versions.get(&release.version.to_string()) {
            None => VersionState::Missing,
            Some(remote) => match remote
                .as_deref()
                .and_then(|remote| integrity_matches(remote, local.integrity()))
            {
                Some(true) => VersionState::Matching,
                Some(false) => VersionState::Conflicting(format!(
                    "{} exists in {} with another tarball: its integrity is {}, the release's {}",
                    self.reference(&release.version),
                    self.declaration.registry,
                    remote.as_deref().unwrap_or_default(),
                    local.integrity()
                )),
                None => {
                    return Err(PublicationError::new(format!(
                        "{} exists in {}, but the registry reports no sha512 integrity to compare it with",
                        self.reference(&release.version),
                        self.declaration.registry
                    )));
                }
            },
        };
        // Whether an alias still moves decides whether `publish` runs at all, so it is read
        // through the dist-tag API, since a cached package document may lag behind either way.
        // A registry without that API, or one that cannot be read now, leaves the document's view.
        // Under `--impure`, the tag and a leftover throwaway tag decide it too, and a registry that
        // has the API but cannot answer now fails the check rather than hide a repair.
        let live = if version == VersionState::Matching
            && (self.impure || !self.declaration.aliases.is_empty())
        {
            match self.registry.dist_tags(&self.declaration.name) {
                Ok(dist_tags) => Some(dist_tags),
                Err(DistTagError::Failed(reason)) if self.impure => {
                    return Err(PublicationError::new(reason));
                }
                Err(_) => None,
            }
        } else {
            None
        };
        let tag_is_live = live.is_some();
        let dist_tags = live.unwrap_or(packument.dist_tags);
        let aliases = self.alias_positions(&dist_tags, &release.version)?;
        let upload_tag = upload_tag(&self.declaration, &release.version).ok();
        let tag = upload_tag
            .as_ref()
            .and_then(|tag| dist_tags.get(tag).cloned());
        // Under `--impure`, the tag follows the newest upload like an alias, but only as far as
        // the dist-tag API shows it, since nothing else can move it. A throwaway tag that a run
        // left behind, even after it moved the tag, keeps the release pending until one removes it.
        let tag_moves = self.impure
            && tag_is_live
            && (dist_tags.contains_key(UPLOAD_TAG)
                || upload_tag.is_some_and(|tag| {
                    alias_position(&dist_tags, &tag, &release.version, true).moves()
                }));
        Ok(Inspection {
            version,
            tag,
            tag_is_live,
            tag_moves,
            aliases,
        })
    }

    fn alias_positions(
        &self,
        dist_tags: &BTreeMap<String, String>,
        version: &Version,
    ) -> Result<Vec<(String, Position)>, PublicationError> {
        let aliases = render_aliases(
            self.declaration.final_tag(),
            &self.declaration.aliases,
            version,
        )
        .map_err(PublicationError::new)?;
        Ok(aliases
            .into_iter()
            .map(|alias| {
                let position = alias_position(dist_tags, &alias, version, self.impure);
                (alias, position)
            })
            .collect())
    }

    fn checked_state(&self, release: &Release) -> Result<PublisherState, PublicationError> {
        let local = self.local(release)?;
        let inspection = self.inspect(release, local)?;
        Ok(match inspection.version {
            VersionState::Conflicting(reason) => PublisherState::Conflicting(reason),
            VersionState::Missing => PublisherState::Missing,
            VersionState::Matching
                if !inspection.tag_moves
                    && inspection
                        .aliases
                        .iter()
                        .all(|(_, position)| !position.moves()) =>
            {
                PublisherState::Published
            }
            VersionState::Matching => PublisherState::AliasesPending,
        })
    }

    fn alias_step(&self, alias: &str, position: &Position) -> ArtifactStep {
        ArtifactStep {
            kind: ALIAS,
            name: format!("{}@{alias}", self.declaration.name),
            step: match position {
                Position::Kept(reason) => AssetStep::Kept(reason.clone()),
                _ => AssetStep::AlreadyUploaded,
            },
        }
    }

    /// The upload tag of the release, named like an alias. It is `set` only when this run's own
    /// upload carried it. Otherwise it reports where the tag points now, since Presswerk sets it
    /// only with the upload and never moves it afterwards: as the dist-tag API reports it, since
    /// the package document may lag behind, or as the newest `inspection` shows it without the API.
    fn tag_step(
        &self,
        release: &Release,
        inspection: &Inspection,
        written: bool,
    ) -> Result<ArtifactStep, PublicationError> {
        let tag = upload_tag(&self.declaration, &release.version).map_err(PublicationError::new)?;
        let step = if written {
            AssetStep::Uploaded
        } else {
            let current = if inspection.tag_is_live {
                inspection.tag.clone()
            } else {
                match self.registry.dist_tags(&self.declaration.name) {
                    Ok(dist_tags) => dist_tags.get(&tag).cloned(),
                    Err(_) => inspection.tag.clone(),
                }
            };
            match current {
                Some(current) if current == release.version.to_string() => {
                    AssetStep::AlreadyUploaded
                }
                Some(current) => AssetStep::Kept(format!("points to {current}")),
                None => AssetStep::Kept("not set".into()),
            }
        };
        Ok(ArtifactStep {
            kind: TAG,
            name: format!("{}@{tag}", self.declaration.name),
            step,
        })
    }

    /// Uploads the version if it is missing. A failed upload is inspected again, since a
    /// concurrent run may have published the same tarball, possibly with another tag.
    fn upload(
        &self,
        release: &Release,
        local: &LocalPackage,
        inspection: &Inspection,
        tag: &str,
    ) -> Result<Upload, PublicationError> {
        match &inspection.version {
            VersionState::Matching => return Ok(Upload::Existing),
            VersionState::Conflicting(reason) => return Err(PublicationError::new(reason)),
            VersionState::Missing => {}
        }
        let declaration = &self.declaration;
        let document = local.publish_document(&declaration.registry, tag, declaration.access);
        if let Err(error) = self.registry.publish(&declaration.name, &document) {
            return match self.inspect(release, local) {
                Ok(again) => match again.version {
                    VersionState::Matching => Ok(Upload::Landed(again)),
                    VersionState::Conflicting(reason) => Err(PublicationError::new(reason)),
                    VersionState::Missing => Err(error),
                },
                Err(_) => Err(error),
            };
        }
        Ok(Upload::Written)
    }

    /// Whether the registry has the dist-tag API that `publish --impure` moves its tag forward
    /// through. Without it, the tag travels with the upload as it does for a release, and the last
    /// upload wins, which the log notes. A registry that cannot answer now stops the run before
    /// anything is written.
    fn dist_tag_api(&self, tag: &str, ctx: &Context) -> Result<bool, PublicationError> {
        let name = &self.declaration.name;
        match self.registry.dist_tags(name) {
            Ok(_) => Ok(true),
            Err(DistTagError::Unsupported(answer)) => {
                ctx.warn(
                    WarningLevel::Note,
                    format!(
                        "{} offers no dist-tags for {name} ({answer}), as for a package's first upload or a registry without the dist-tag API, so {name}@{tag} is set with the upload and the last upload wins, not the newest",
                        self.declaration.registry
                    ),
                );
                Ok(false)
            }
            Err(DistTagError::Failed(reason)) => Err(PublicationError::new(format!(
                "{reason}; publish --impure reads the dist-tags before it uploads"
            ))),
        }
    }

    /// Moves the upload tag `tag` forward to the release under `publish --impure`, read right
    /// before it is written, as the aliases are. A write that fails because a concurrent run set
    /// the tag to this version is no failure; any other failure is a warning that a rerun repairs.
    fn move_tag(&self, release: &Release, tag: &str) -> ArtifactStep {
        let name = &self.declaration.name;
        let version = release.version.to_string();
        let step = match self.registry.dist_tags(name) {
            Err(DistTagError::Unsupported(reason) | DistTagError::Failed(reason)) => {
                AssetStep::Warning(reason)
            }
            Ok(dist_tags) => match alias_position(&dist_tags, tag, &release.version, true) {
                position if position.moves() => {
                    match self.registry.set_dist_tag(name, tag, &version) {
                        Ok(()) => AssetStep::Uploaded,
                        Err(DistTagError::Unsupported(reason) | DistTagError::Failed(reason)) => {
                            match self.registry.dist_tags(name) {
                                Ok(again) if again.get(tag) == Some(&version) => {
                                    AssetStep::AlreadyUploaded
                                }
                                _ => AssetStep::Warning(reason),
                            }
                        }
                    }
                }
                Position::Kept(reason) => AssetStep::Kept(reason),
                _ => AssetStep::AlreadyUploaded,
            },
        };
        ArtifactStep {
            kind: TAG,
            name: format!("{name}@{tag}"),
            step,
        }
    }

    /// Removes the throwaway upload tag, also one that a crashed run left behind. A concurrent run
    /// that still needs its own finds its version through the dist-tag API either way. A failure
    /// is only noted, since the next run under `--impure` removes it.
    fn remove_upload_tag(&self, ctx: &Context) {
        let name = &self.declaration.name;
        let result = match self.registry.dist_tags(name) {
            Ok(dist_tags) if !dist_tags.contains_key(UPLOAD_TAG) => return,
            Ok(_) => self.registry.remove_dist_tag(name, UPLOAD_TAG),
            Err(error) => Err(error),
        };
        if let Err(DistTagError::Unsupported(reason) | DistTagError::Failed(reason)) = result {
            ctx.warn(
                WarningLevel::Note,
                format!(
                    "could not remove the dist-tag {UPLOAD_TAG} of {name} ({reason}); the next publish --impure removes it"
                ),
            );
        }
    }

    /// Moves every alias that points to a lower version or to nothing. Each is read through the
    /// dist-tag API right before it is written, as `npm dist-tag add` does, since a cached package
    /// document could move an alias back. Aliases are best effort: a failure is a warning that a
    /// rerun repairs, and an alias that cannot be read is not written.
    fn move_aliases(&self, release: &Release) -> Vec<ArtifactStep> {
        let version = &release.version;
        let name = &self.declaration.name;
        let aliases = render_aliases(
            self.declaration.final_tag(),
            &self.declaration.aliases,
            version,
        )
        .unwrap_or_default();
        aliases
            .into_iter()
            .map(|alias| {
                let unsupported = |answer: String| {
                    AssetStep::Warning(format!(
                        "{} has no dist-tag API ({answer}); set {alias} another way, or publish with tag = \"{alias}\" and no aliases",
                        self.declaration.registry
                    ))
                };
                let position = match self.registry.dist_tags(name) {
                    Ok(dist_tags) => alias_position(&dist_tags, &alias, version, self.impure),
                    Err(error) => {
                        return ArtifactStep {
                            step: match error {
                                DistTagError::Unsupported(answer) => unsupported(answer),
                                DistTagError::Failed(reason) => AssetStep::Warning(reason),
                            },
                            ..self.alias_step(&alias, &Position::Same)
                        };
                    }
                };
                let mut step = self.alias_step(&alias, &position);
                if position.moves() {
                    step.step = match self.registry.set_dist_tag(name, &alias, &version.to_string())
                    {
                        Ok(()) => AssetStep::Uploaded,
                        Err(DistTagError::Unsupported(answer)) => unsupported(answer),
                        Err(DistTagError::Failed(reason)) => AssetStep::Warning(reason),
                    };
                }
                step
            })
            .collect()
    }
}

/// Where the dist-tag `alias` stands for the release of `version`, by the version it points to.
fn alias_position(
    dist_tags: &BTreeMap<String, String>,
    alias: &str,
    version: &Version,
    impure: bool,
) -> Position {
    match dist_tags.get(alias) {
        None => alias::position(None, version, impure),
        Some(current) => match Version::parse(current) {
            Ok(current) => alias::position(Some(&current), version, impure),
            Err(_) => Position::Kept(format!("points to {current:?}, no version")),
        },
    }
}

impl Publisher for NpmPublisher {
    fn describe(&self, version: &Version, _tag: &str) -> Result<Description, String> {
        describe(&self.declaration, version)
    }

    fn completeness(
        &self,
        release: &Release,
        _ctx: &Context,
    ) -> Result<Completeness, PublicationError> {
        Ok(completeness_with(
            self.registry.as_ref(),
            &self.declaration,
            release,
        ))
    }

    fn state(&self, release: &Release, _ctx: &Context) -> Result<PublisherState, PublicationError> {
        self.checked_state(release)
    }

    fn publish(&self, release: &Release, ctx: &Context) -> Result<ArtifactSteps, PublicationError> {
        let local = self.local(release)?;
        let inspection = self.inspect(release, local)?;
        let tag = upload_tag(&self.declaration, &release.version).map_err(PublicationError::new)?;
        let forward = self.impure && self.dist_tag_api(&tag, ctx)?;
        let upload = self.upload(
            release,
            local,
            &inspection,
            if forward { UPLOAD_TAG } else { &tag },
        )?;
        let package = ArtifactStep {
            kind: PACKAGE,
            name: self.reference(&release.version),
            step: match upload {
                Upload::Existing => AssetStep::AlreadyUploaded,
                Upload::Written | Upload::Landed(_) => AssetStep::Uploaded,
            },
        };
        ctx.progress(&package);
        let mut steps = vec![package];
        if !forward {
            let tag = match &upload {
                Upload::Written => self.tag_step(release, &inspection, true)?,
                Upload::Existing => self.tag_step(release, &inspection, false)?,
                // Only the inspection after the concurrent upload shows its tag.
                Upload::Landed(again) => self.tag_step(release, again, false)?,
            };
            ctx.progress(&tag);
            steps.push(tag);
        }

        // Verify before the aliases move, so none points to a version the registry lost.
        let mut delays = self.verify_delays.iter();
        loop {
            let state = self.checked_state(release)?;
            match (&state, delays.next()) {
                (PublisherState::Published | PublisherState::AliasesPending, _) => break,
                (PublisherState::Missing, Some(delay)) => std::thread::sleep(*delay),
                _ => {
                    return Err(PublicationError::new(format!(
                        "{} was not published: {state:?}",
                        self.reference(&release.version)
                    )));
                }
            }
        }

        if forward {
            let step = self.move_tag(release, &tag);
            ctx.progress(&step);
            steps.push(step);
            self.remove_upload_tag(ctx);
        }

        for step in self.move_aliases(release) {
            ctx.progress(&step);
            steps.push(step);
        }
        Ok(steps)
    }

    fn complete_steps(
        &self,
        release: &Release,
        _ctx: &Context,
    ) -> Result<ArtifactSteps, PublicationError> {
        let local = self.local(release)?;
        let inspection = self.inspect(release, local)?;
        Ok([
            ArtifactStep {
                kind: PACKAGE,
                name: self.reference(&release.version),
                step: AssetStep::AlreadyUploaded,
            },
            self.tag_step(release, &inspection, false)?,
        ]
        .into_iter()
        .chain(
            inspection
                .aliases
                .iter()
                .map(|(alias, position)| self.alias_step(alias, position)),
        )
        .collect())
    }

    fn labels(&self) -> Labels {
        LABELS
    }
}

#[cfg(test)]
mod tests;
