//! A versioned, author-owned comment on a GitHub issue or pull request.

use crate::declaration::{DeclarationError, Tag};
use crate::publication::{
    ArtifactKind, ArtifactStep, ArtifactSteps, AssetStep, PublicationError, PublisherState,
    Release, Upstream,
};
use crate::publishers::shared::{self, github::GithubClient, secrets::Credential};
use crate::publishers::{Completeness, Context, Description, Publisher, PublisherType};
use minijinja::{Environment, UndefinedBehavior, context};
use semver::Version;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::OnceLock;
use url::Url;

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Repost,
    Edit,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum File {
    Path(String),
    Supplied {},
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GithubComment {
    api_url: String,
    repository: Option<String>,
    #[serde(deserialize_with = "issue_number")]
    number: u64,
    token: Credential,
    marker: String,
    mode: Mode,
    body: String,
    files: BTreeMap<String, File>,
    #[serde(skip)]
    ready: OnceLock<Ready>,
}

fn issue_number<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    let value = Value::deserialize(d)?;
    value
        .as_u64()
        .or_else(|| {
            value
                .as_str()
                .filter(|s| s.bytes().all(|c| c.is_ascii_digit()))
                .and_then(|s| s.parse().ok())
        })
        .filter(|n| *n > 0)
        .ok_or_else(|| serde::de::Error::custom("number must render to a positive integer"))
}

struct Ready {
    client: GithubClient,
    viewer: String,
    issue: Url,
    files: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Comment {
    id: u64,
    user: Option<User>,
    body: String,
}
#[derive(Deserialize)]
struct User {
    node_id: String,
}

impl PublisherType for GithubComment {
    const NAME: &'static str = "github-comment";
    const NAMED_FILES: Option<&'static str> = Some("files");

    fn from_declaration(declaration: &Value) -> Result<Self, DeclarationError> {
        let comment: Self = shared::decode(declaration)?;
        shared::github::validate_target(comment.repository.as_deref(), &comment.api_url)?;
        comment.token.validate_secret("GitHub token")?;
        if comment.marker.is_empty() || comment.marker.contains(['{', '}']) {
            return Err(DeclarationError::Invalid(
                "marker must be nonempty and contain no placeholders".into(),
            ));
        }
        for (name, file) in &comment.files {
            if name.is_empty() || matches!(file, File::Path(path) if !Path::new(path).is_absolute())
            {
                return Err(DeclarationError::Invalid(format!(
                    "files.{name} needs a name and an absolute store path or {{}}"
                )));
            }
        }
        Environment::new()
            .template_from_str(&comment.body)
            .map_err(|error| {
                DeclarationError::Invalid(format!("invalid MiniJinja body template: {error}"))
            })?;
        Ok(comment)
    }

    fn resolve_target(
        declaration: &mut Value,
        workdir: &Path,
        tag: &Tag,
        address: &str,
    ) -> Result<(), DeclarationError> {
        let marker = declaration["marker"]
            .as_str()
            .ok_or_else(|| DeclarationError::Invalid("missing comment marker".into()))?;
        let digest = shared::digest::sha256_digest(marker.as_bytes());
        let number = issue_number(&declaration["number"])
            .map_err(|error| DeclarationError::Invalid(format!("{address}.number: {error}")))?;
        shared::github::resolve_target(
            declaration,
            workdir,
            tag,
            address,
            &["issues", "comments", &digest[7..]],
            number.to_string(),
        )
    }
}

impl GithubComment {
    fn repo(&self) -> Result<&str, PublicationError> {
        self.repository.as_deref().ok_or_else(|| {
            PublicationError::new("GitHub repository has not been resolved from tag.remote")
        })
    }

    fn ready(&self, ctx: &Context) -> Result<&Ready, PublicationError> {
        if let Some(ready) = self.ready.get() {
            return Ok(ready);
        }
        let files = self
            .files
            .iter()
            .map(|(name, file)| {
                let File::Path(path) = file else {
                    return Err(PublicationError::new(format!(
                        "missing file {name}: declare a file in a flake output, or use --artifact {}={name}=<path> with --impure",
                        ctx.address
                    )));
                };
                let text = std::fs::read_to_string(path).map_err(|error| {
                    PublicationError::new(format!(
                        "cannot read GitHub comment file {name} ({path}): {error}"
                    ))
                })?;
                Ok((name.clone(), text))
            })
            .collect::<Result<_, _>>()?;
        let client = GithubClient::new(&self.api_url, ctx.session.secrets.get(&self.token)?)?;
        let issue = client.endpoint(self.repo()?, &["issues", &self.number.to_string()])?;
        #[derive(Deserialize)]
        struct Issue {
            locked: bool,
        }
        let target: Issue = get(&client, &issue)?;
        if target.locked {
            return Err(PublicationError::new(format!(
                "GitHub issue {}#{} is locked",
                self.repo()?,
                self.number
            )));
        }
        // Unlike REST /user, the GraphQL viewer also identifies an installation token's bot.
        let mut graphql = client.api_url.clone();
        let base = graphql.path().trim_end_matches('/');
        graphql.set_path(&format!(
            "{}/graphql",
            base.strip_suffix("/v3").unwrap_or(base)
        ));
        let viewer = (|| -> anyhow::Result<String> {
            let data: Value = client
                .request("POST", &graphql)
                .send_json(json!({"query": "query { viewer { id } }"}))?
                .into_json()?;
            data.pointer("/data/viewer/id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| anyhow::anyhow!("missing viewer ID"))
        })()
        .map_err(|error| {
            PublicationError::new(format!(
                "GitHub GraphQL viewer not resolvable with this token: {error}"
            ))
        })?;
        Ok(self.ready.get_or_init(|| Ready {
            client,
            viewer,
            issue,
            files,
        }))
    }

    fn prefix(&self) -> String {
        format!(
            "<!-- presswerk:github-comment {} ",
            shared::base64(&self.marker)
        )
    }

    fn body(
        &self,
        release: &Release,
        ctx: &Context,
        ready: &Ready,
        publishers: &Upstream,
    ) -> Result<Option<String>, PublicationError> {
        let mut env = Environment::new();
        env.set_undefined_behavior(UndefinedBehavior::Strict);
        let body = env.render_str(&self.body, context!(
            version => release.version.to_string(), commit => &release.commit,
            tag => (!ctx.session.impure).then_some(&release.tag), notes => (!ctx.session.impure).then_some(&release.notes),
            var => &ctx.session.variables, files => &ready.files, publishers => minijinja::value::Serde(publishers), report => report(publishers),
        )).map_err(|error| PublicationError::new(format!("failed to render GitHub comment body: {error}")))?;
        if body.trim().is_empty() {
            return Ok(None);
        }
        let body = format!("{body}\n\n{}{} -->", self.prefix(), release.version);
        let length = body.chars().count();
        if length > 65_536 {
            return Err(PublicationError::new(format!(
                "GitHub comment has {length} characters including its marker; shorten it to at most 65536"
            )));
        }
        Ok(Some(body))
    }

    fn matches(&self, ready: &Ready) -> Result<Vec<(Comment, Option<Version>)>, PublicationError> {
        let mut url = ready.issue.clone();
        url.path_segments_mut().unwrap().push("comments");
        let prefix = self.prefix();
        let mut matches = Vec::new();
        for page in 1.. {
            url.set_query(Some(&format!("per_page=100&page={page}")));
            let comments: Vec<Comment> = get(&ready.client, &url)?;
            let last = comments.len() < 100;
            for comment in comments {
                if comment
                    .user
                    .as_ref()
                    .is_some_and(|user| user.node_id == ready.viewer)
                    && let Some(recorded) = comment
                        .body
                        .lines()
                        .last()
                        .and_then(|s| s.strip_prefix(&prefix))
                        .and_then(|s| s.strip_suffix(" -->"))
                {
                    let version = Version::parse(recorded).ok();
                    matches.push((comment, version));
                }
            }
            if last {
                break;
            }
        }
        // The Issues API lists comments oldest first. An edit keeps that position.
        Ok(matches)
    }

    fn step(&self, step: AssetStep) -> ArtifactStep {
        ArtifactStep {
            kind: ArtifactKind::new("comment", "published"),
            name: self.marker.clone(),
            step,
        }
    }

    fn current(
        body: Option<&str>,
        matches: &[(Comment, Option<Version>)],
        version: &Version,
    ) -> bool {
        matches
            .iter()
            .filter_map(|(_, v)| v.as_ref())
            .any(|v| v.cmp_precedence(version).is_gt())
            || match matches {
                [] => body.is_none(),
                [(comment, _)] => Some(comment.body.as_str()) == body,
                _ => false,
            }
    }
}

impl Publisher for GithubComment {
    fn needs_results(&self) -> bool {
        true
    }
    fn credentials(&self) -> Vec<(&'static str, &Credential)> {
        vec![("token", &self.token)]
    }
    fn artifacts(&self) -> Vec<(String, String)> {
        self.files
            .iter()
            .filter_map(|(name, file)| match file {
                File::Path(path) => Some((format!("file {name}"), path.clone())),
                File::Supplied {} => None,
            })
            .collect()
    }
    fn describe(&self, _: &Version, _: &str) -> Result<Description, String> {
        Ok(Description {
            target: format!(
                "{}#{}",
                self.repo().map_err(|e| e.to_string())?,
                self.number
            ),
            items: vec![("comment".into(), self.marker.clone())],
        })
    }
    fn completeness(&self, _: &Release, _: &Context) -> Result<Completeness, PublicationError> {
        Ok(Completeness::Complete)
    }
    fn state(&self, release: &Release, ctx: &Context) -> Result<PublisherState, PublicationError> {
        let ready = self.ready(ctx)?;
        let Some(upstream) = ctx.upstream else {
            return Ok(PublisherState::Missing);
        };
        let body = self.body(release, ctx, ready, upstream)?;
        let matches = self.matches(ready)?;
        Ok(
            if Self::current(body.as_deref(), &matches, &release.version) {
                PublisherState::Published
            } else {
                PublisherState::Missing
            },
        )
    }
    fn publish(&self, release: &Release, ctx: &Context) -> Result<ArtifactSteps, PublicationError> {
        let ready = self.ready(ctx)?;
        let upstream = ctx
            .upstream
            .ok_or_else(|| PublicationError::new("missing upstream results for GitHub comment"))?;
        let body = self.body(release, ctx, ready, upstream)?;
        let matches = self.matches(ready)?;
        let comment_url = |id: u64| {
            ready
                .client
                .endpoint(self.repo()?, &["issues", "comments", &id.to_string()])
        };
        let action = if Self::current(body.as_deref(), &matches, &release.version) {
            (!matches.is_empty()).then_some(AssetStep::AlreadyUploaded)
        } else {
            let mut old = matches.iter();
            let action = if let Some(body) = body {
                if self.mode == Mode::Edit
                    && let Some((keep, _)) = old.next()
                {
                    if keep.body == body {
                        Some(AssetStep::AlreadyUploaded)
                    } else {
                        write(&ready.client, "PATCH", &comment_url(keep.id)?, Some(body))?;
                        Some(AssetStep::Uploaded)
                    }
                } else {
                    let mut url = ready.issue.clone();
                    url.path_segments_mut().unwrap().push("comments");
                    write(&ready.client, "POST", &url, Some(body))?;
                    Some(AssetStep::Uploaded)
                }
            } else {
                None
            };
            for (comment, _) in old {
                write(&ready.client, "DELETE", &comment_url(comment.id)?, None)?;
            }
            action
        };
        Ok(action
            .into_iter()
            .map(|action| {
                let step = self.step(action);
                ctx.progress(&step);
                step
            })
            .collect())
    }

    fn complete_steps(
        &self,
        release: &Release,
        ctx: &Context,
    ) -> Result<ArtifactSteps, PublicationError> {
        let ready = self.ready(ctx)?;
        let upstream = ctx
            .upstream
            .ok_or_else(|| PublicationError::new("missing upstream results for GitHub comment"))?;
        // An empty body is complete both after deletion and when it kept a newer comment.
        let exists =
            self.body(release, ctx, ready, upstream)?.is_some() || !self.matches(ready)?.is_empty();
        Ok(exists
            .then(|| self.step(AssetStep::AlreadyUploaded))
            .into_iter()
            .collect())
    }
}

fn get<T: serde::de::DeserializeOwned>(
    client: &GithubClient,
    url: &Url,
) -> Result<T, PublicationError> {
    client
        .request("GET", url)
        .call()
        .map_err(|error| PublicationError::new(format!("read GitHub issue or comments: {error}")))?
        .into_json()
        .map_err(|error| {
            PublicationError::new(format!("invalid GitHub issue or comment response: {error}"))
        })
}

fn write(
    client: &GithubClient,
    method: &str,
    url: &Url,
    body: Option<String>,
) -> Result<(), PublicationError> {
    let request = client.request(method, url);
    let response = match body {
        Some(body) => request.send_json(json!({"body":body})),
        None => request.call(),
    };
    response
        .map(|_| ())
        .map_err(|error| PublicationError::new(format!("{method} GitHub comment failed: {error}")))
}

fn report(publishers: &Upstream) -> String {
    let mut list = String::new();
    for (name, result) in publishers {
        if !list.is_empty() {
            list.push('\n');
        }
        list.push_str("- **");
        for ch in name.chars() {
            match ch {
                '\n' | '\r' => list.push(' '),
                '\\' | '*' | '_' | '~' | '`' | '[' | ']' | '<' | '&' => {
                    list.push('\\');
                    list.push(ch);
                }
                _ => list.push(ch),
            }
        }
        write!(list, "** {}", result.status_text).unwrap();
        for artifact in &result.artifacts {
            write!(
                list,
                "\n  - {} {} {}",
                artifact.kind,
                artifact.status_text,
                code_span(&artifact.name)
            )
            .unwrap();
        }
    }
    list
}

fn code_span(name: &str) -> String {
    let name = name.replace(['\n', '\r'], " ");
    let longest = name.split(|ch| ch != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    // CommonMark removes one padding space from each end, unless the span is all spaces.
    if longest > 0
        || (name.starts_with(' ') && name.ends_with(' ') && !name.trim_matches(' ').is_empty())
    {
        format!("{fence} {name} {fence}")
    } else {
        format!("{fence}{name}{fence}")
    }
}
