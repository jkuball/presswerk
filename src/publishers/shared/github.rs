use crate::declaration::{DeclarationError, Tag};
use crate::publication::PublicationError;
use crate::publishers::{Claim, shared};
use serde_json::{Value, json};
use std::fmt;
use std::path::Path;
use std::process::Command;
use url::Url;

pub(crate) fn validate_target(repository: Option<&str>, api: &str) -> Result<(), DeclarationError> {
    if let Some(repository) = repository {
        let mut parts = repository.split('/');
        if parts.next().is_none_or(str::is_empty)
            || parts.next().is_none_or(str::is_empty)
            || parts.next().is_some()
        {
            return Err(DeclarationError::Invalid(format!(
                "GitHub repository {repository:?} must use owner/name form"
            )));
        }
    }
    let api_url = Url::parse(api).map_err(|error| {
        DeclarationError::Invalid(format!("invalid GitHub API URL {:?}: {error}", api))
    })?;
    if !matches!(api_url.scheme(), "http" | "https")
        || api_url.cannot_be_a_base()
        || api_url.query().is_some()
        || api_url.fragment().is_some()
    {
        return Err(DeclarationError::Invalid(format!(
            "GitHub API URL {:?} must be an HTTP(S) base URL",
            api
        )));
    }
    Ok(())
}

#[derive(Clone)]
pub struct GithubClient {
    agent: ureq::Agent,
    pub(crate) api_url: Url,
    token: String,
}

impl fmt::Debug for GithubClient {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("GithubClient")
            .field("api_url", &self.api_url)
            .field("token", &"[redacted]")
            .finish_non_exhaustive()
    }
}

impl GithubClient {
    pub fn new(api_url: &str, token: impl Into<String>) -> Result<Self, PublicationError> {
        let api_url = Url::parse(api_url).map_err(|error| {
            PublicationError::new(format!("invalid GitHub API URL {api_url:?}: {error}"))
        })?;
        Ok(Self {
            agent: ureq::AgentBuilder::new().build(),
            api_url,
            token: token.into(),
        })
    }

    pub(crate) fn endpoint(
        &self,
        repository: &str,
        suffix: &[&str],
    ) -> Result<Url, PublicationError> {
        Self::api_endpoint(&self.api_url, repository, suffix)
    }

    fn api_endpoint(
        api_url: &Url,
        repository: &str,
        suffix: &[&str],
    ) -> Result<Url, PublicationError> {
        let (owner, name) = repository.split_once('/').ok_or_else(|| {
            PublicationError::new(format!(
                "GitHub repository {repository:?} must use owner/name form"
            ))
        })?;
        if owner.is_empty() || name.is_empty() || name.contains('/') {
            return Err(PublicationError::new(format!(
                "GitHub repository {repository:?} must use owner/name form"
            )));
        }

        let mut url = api_url.clone();
        let mut segments = url.path_segments_mut().map_err(|()| {
            PublicationError::new(format!(
                "GitHub API URL {api_url:?} cannot contain path segments"
            ))
        })?;
        segments.pop_if_empty();
        segments.push("repos").push(owner).push(name);
        for segment in suffix {
            segments.push(segment);
        }
        drop(segments);
        Ok(url)
    }

    pub(crate) fn request(&self, method: &str, url: &Url) -> ureq::Request {
        self.agent
            .request(method, url.as_str())
            .set("Accept", "application/vnd.github+json")
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("X-GitHub-Api-Version", "2022-11-28")
            .set("User-Agent", "presswerk")
    }
}

pub(crate) fn resolve_target(
    declaration: &mut Value,
    workdir: &Path,
    tag: &Tag,
    address: &str,
    suffix: &[&str],
    key: String,
) -> Result<(), DeclarationError> {
    let api = declaration["apiUrl"]
        .as_str()
        .ok_or_else(|| DeclarationError::Invalid(format!("{address}.apiUrl must be a URL")))?;
    let inferred = declaration["repository"].is_null();
    let repository = if inferred {
        remote_url(workdir, &tag.remote).and_then(|url| repository_from_url(&url, api)).map_err(|reason| {
            DeclarationError::Invalid(format!("cannot infer the GitHub repository from tag.remote: {reason}; set {address}.repository explicitly"))
        })?
    } else {
        declaration["repository"]
            .as_str()
            .ok_or_else(|| {
                DeclarationError::Invalid(format!("{address}.repository must use owner/name form"))
            })?
            .to_owned()
    };
    let base = api.trim_end_matches('/');
    let parsed = Url::parse(api)
        .map_err(|error| DeclarationError::Invalid(format!("{address}.apiUrl: {error}")))?;
    let lower = repository.to_ascii_lowercase();
    let mut endpoint = GithubClient::api_endpoint(&parsed, &lower, suffix)
        .map_err(|error| DeclarationError::Invalid(error.to_string()))?;
    // Credentials do not distinguish two objects on the same server.
    let _ = endpoint.set_username("");
    let _ = endpoint.set_password(None);
    let claim = Claim {
        destination: endpoint.into(),
        key,
    };
    let mut claims: Vec<Claim> = declaration
        .get("claims")
        .map(shared::decode)
        .transpose()?
        .unwrap_or_default();
    let declared = format!(
        "{base}/repos/{}{}",
        if inferred { "<tag.remote>" } else { &lower },
        suffix
            .iter()
            .map(|part| format!("/{part}"))
            .collect::<String>()
    );
    for original in &mut claims {
        if original.destination == declared {
            original.destination.clone_from(&claim.destination);
        }
    }
    if !claims.contains(&claim) {
        claims.push(claim);
    }
    declaration["claims"] = json!(claims);
    declaration["repository"] = Value::String(repository);
    Ok(())
}

fn remote_url(workdir: &Path, remote: &str) -> Result<String, String> {
    // A literal URL identifies the repository even when Git rewrites its transport locally.
    if remote.contains("://") || (remote.starts_with("git@") && remote.contains(':')) {
        return Ok(remote.to_owned());
    }
    // Fetch URL and push URL may point at different transports. Only the configured fetch URL
    // identifies the repository, before Git applies insteadOf.
    let output = Command::new("git")
        .args([
            "config",
            "--null",
            "--get-all",
            &format!("remote.{remote}.url"),
        ])
        .current_dir(workdir)
        .output()
        .map_err(|error| format!("could not read the configured Git remote: {error}"))?;
    if !output.status.success() {
        return Err("Git could not read the remote's configured fetch URL".into());
    }
    let first = output
        .stdout
        .split(|byte| *byte == 0)
        .next()
        .unwrap_or_default();
    std::str::from_utf8(first)
        .map(str::to_owned)
        .map_err(|_| "Git returned a non-UTF-8 remote URL".into())
}

fn repository_from_url(remote: &str, api: &str) -> Result<String, String> {
    let unsupported = || "expected an HTTPS or SSH Git URL with an owner/name path".to_owned();
    if remote.contains('\\') || remote.chars().any(char::is_control) {
        return Err(unsupported());
    }
    let url = if let Some(scp) = remote.strip_prefix("git@") {
        let (host, path) = scp.split_once(':').ok_or_else(unsupported)?;
        if host.is_empty() || host.contains(['/', '@']) {
            return Err(unsupported());
        }
        Url::parse(&format!("ssh://git@{host}/{path}"))
    } else {
        Url::parse(remote)
    }
    .map_err(|_| unsupported())?;
    if !matches!(url.scheme(), "https" | "ssh") || url.query().is_some() || url.fragment().is_some()
    {
        return Err(unsupported());
    }
    let host = url.host_str().ok_or_else(unsupported)?;
    let api = Url::parse(api).map_err(|_| "invalid apiUrl")?;
    let api_host = api.host_str().ok_or("apiUrl has no host")?;
    let expected = if api_host == "api.github.com" {
        "github.com"
    } else {
        api_host
    };
    if !host.eq_ignore_ascii_case(expected) {
        return Err(format!(
            "host {host} does not match apiUrl host {api_host} (expected {expected})"
        ));
    }
    let path = url.path().strip_prefix('/').ok_or_else(unsupported)?;
    let path = path.strip_suffix('/').unwrap_or(path);
    let (owner, repo) = path.split_once('/').ok_or_else(unsupported)?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    if [owner, repo].iter().any(|part| {
        matches!(*part, "" | "." | "..")
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    }) {
        return Err(unsupported());
    }
    Ok(format!("{owner}/{repo}"))
}

#[cfg(test)]
mod tests {
    use super::repository_from_url;

    #[test]
    fn infers_repositories_from_github_and_enterprise_remotes() {
        for (remote, api) in [
            (
                "https://github.com/Owner/Project.git",
                "https://api.github.com",
            ),
            ("git@github.com:Owner/Project", "https://api.github.com"),
            (
                "ssh://git@github.com/Owner/Project.git",
                "https://api.github.com",
            ),
            (
                "ssh://git@git.example:2222/Owner/Project",
                "https://git.example/api/v3",
            ),
        ] {
            assert_eq!(repository_from_url(remote, api).unwrap(), "Owner/Project");
        }
    }

    #[test]
    fn inference_requires_a_matching_host_and_exactly_one_repository() {
        for remote in [
            "https://github.example/owner/repo.git",
            "ssh://git@github.com.other.test/owner/repo",
            "git@api.github.com:owner/repo.git",
            "/local/owner/repo",
            "https://github.com/repo",
            "https://github.com/owner/repo/extra",
            "https://github.com/owner/.git",
            "https://github.com/owner%2frepo/project",
            "file://github.com/owner/repo",
        ] {
            assert!(
                repository_from_url(remote, "https://api.github.com").is_err(),
                "{remote}"
            );
        }
    }
}
