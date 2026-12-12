//! The GitHub issue and pull request comment publisher.

use crate::declaration::DeclarationError;
use crate::publication::{ArtifactSteps, PublicationError, PublisherState, Release};
use crate::publishers::{Completeness, Context, Description, Publisher, PublisherType};
use semver::Version;
use serde_json::Value;

pub struct GithubComment;

impl PublisherType for GithubComment {
    const NAME: &'static str = "github-comment";

    fn from_declaration(_: &Value) -> Result<Self, DeclarationError> {
        Err(DeclarationError::Invalid(
            "GitHub comment publishing is not yet implemented".into(),
        ))
    }
}

impl Publisher for GithubComment {
    fn describe(&self, _: &Version, _: &str) -> Result<Description, String> {
        Err("GitHub comment publishing is not yet implemented".into())
    }

    fn completeness(&self, _: &Release, _: &Context) -> Result<Completeness, PublicationError> {
        Ok(Completeness::Complete)
    }

    fn state(&self, _: &Release, _: &Context) -> Result<PublisherState, PublicationError> {
        Err(PublicationError::new(
            "GitHub comment publishing is not yet implemented",
        ))
    }

    fn publish(&self, _: &Release, _: &Context) -> Result<ArtifactSteps, PublicationError> {
        Err(PublicationError::new(
            "GitHub comment publishing is not yet implemented",
        ))
    }
}
