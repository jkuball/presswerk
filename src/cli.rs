use crate::describe::Format;
use crate::prerelease::PreReleaseIdentifier;
use clap::{ArgAction, CommandFactory, Parser, Subcommand};
use serde::Serialize;
use std::num::NonZeroUsize;

#[derive(Parser)]
#[command(name = "presswerk", version, about)]
pub struct Cli {
    /// Show more detail about what Presswerk does.
    #[arg(short, long, global = true, action = ArgAction::SetTrue)]
    pub verbose: bool,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Show the release that would be prepared without writing anything.
    Plan {
        /// Plan a pre-release with this identifier, such as `1.4.0-rc.1`. The commits still decide which number is bumped. A series moves only forward from alpha to beta to rc.
        #[arg(long, value_name = "ID")]
        pre: Option<PreReleaseIdentifier>,
        /// Trust one exact previous release whose declaration this CLI cannot read: one released by another tool, or with an unsupported schema version. Like the `trustedPredecessor` option; if both are given, they must name the same release.
        #[arg(long, value_name = "TAG=SHA")]
        trust_predecessor: Option<String>,
    },
    /// Create a release commit from the committed HEAD tree, or with `--impure` a local commit for `publish --impure`.
    Prepare {
        /// Make the release a pre-release with this identifier, such as `1.4.0-rc.1`. The commits still decide which number is bumped. A series moves only forward from alpha to beta to rc; without `--pre`, `prepare` promotes a series to its final release.
        #[arg(long, value_name = "ID")]
        pre: Option<PreReleaseIdentifier>,
        /// Trust one exact previous release whose declaration this CLI cannot read: one released by another tool, or with an unsupported schema version. Like the `trustedPredecessor` option; if both are given, they must name the same release.
        #[arg(long, value_name = "TAG=SHA")]
        trust_predecessor: Option<String>,
        /// Write `--version` into the version files of a profile, each in its own spelling, and commit them on HEAD without analysis, changelog, or history, so `publish --impure HEAD` publishes a build of that commit. HEAD is detached at the commit, and no branch moves; never push it.
        #[arg(long, conflicts_with_all = ["pre", "trust_predecessor"], requires = "version")]
        impure: bool,
        /// With `--impure`: the profile whose version files to write, the flake output `presswerk.<NAME>`.
        #[arg(
            short,
            long,
            value_name = "NAME",
            default_value = "default",
            requires = "impure"
        )]
        profile: String,
        /// With `--impure`: the version to write, a SemVer pre-release such as `version describe` gives. A version file spelled in PEP 440 takes only the form `<base>-<label>.<seconds>.g<sha>`.
        #[arg(long, value_name = "VERSION", requires = "impure")]
        version: Option<String>,
    },
    /// Publish an exact release candidate, or with `--impure` a build that is no release.
    Publish {
        /// Stop starting publishers after the first failure.
        #[arg(long)]
        fail_fast: bool,
        /// Revision of the release candidate to publish.
        #[arg(default_value = "HEAD")]
        revision: String,
        /// Maximum number of publisher nodes to check or publish at once.
        #[arg(long, default_value = "8", value_name = "N")]
        jobs: NonZeroUsize,
        /// Publish something the commit alone does not determine, such as a build of a branch: no Git tag, no release history, and a pre-release version that no release can take. The publishers still check their remote state, so a retry changes nothing and different bytes under the same version fail.
        #[arg(long)]
        impure: bool,
        /// With `--impure`: the profile to publish, the flake output `presswerk.<NAME>`.
        #[arg(
            short,
            long,
            value_name = "NAME",
            default_value = "default",
            requires = "impure"
        )]
        profile: String,
        /// With `--impure`: replace a publisher's artifact, such as `npm.lib=./lib.tgz`, or a named comment file, such as `github-comment.scan=findings=./trivy.md`. Repeatable.
        #[arg(
            long = "artifact",
            value_name = "PUBLISHER=[FILE=]PATH",
            requires = "impure"
        )]
        artifacts: Vec<String>,
        /// With `--impure`: fills the placeholder `{var.<KEY>}` in the profile's publishers. Repeatable; a placeholder without a value or a value no placeholder uses fails the run.
        #[arg(long = "var", value_name = "KEY=VALUE", requires = "impure")]
        variables: Vec<String>,
        /// With `--impure`: the version to publish, a SemVer pre-release. Defaults to the version of a commit made by `prepare --impure`, which it must match if given. Required when neither that commit nor an artifact carries a version; otherwise every artifact must carry it.
        #[arg(long, value_name = "VERSION", requires = "impure")]
        version: Option<String>,
    },
    /// Work with the versions of commits.
    Version {
        #[command(subcommand)]
        command: VersionCommand,
    },
}

#[derive(Subcommand)]
pub enum VersionCommand {
    /// Describe a commit as a version that sorts above the last release.
    Describe {
        /// The SemVer pre-release label, a single identifier; `dev` if not given. Not valid with `--format pep440`, and never an identifier of `prepare --pre`, such as `rc`.
        #[arg(long, value_name = "LABEL")]
        label: Option<String>,
        /// How to spell the version: `semver` as `<base>-<label>.<seconds>.g<sha>`, `pep440` as `<base>.dev<N>`.
        #[arg(long, value_enum, default_value_t = Format::Semver, value_name = "FORMAT")]
        format: Format,
        /// Take the committed version plus one patch as the base instead of analyzing the commits since the last release, which needs the history and tags.
        #[arg(long)]
        no_analyze: bool,
        /// Revision of the commit to describe.
        #[arg(default_value = "HEAD")]
        revision: String,
    },
}

/// A command of the CLI reference, generated from the clap definitions.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandReference {
    pub name: String,
    pub about: Option<String>,
    pub usage: String,
    pub arguments: Vec<ArgumentReference>,
    pub options: Vec<ArgumentReference>,
    pub subcommands: Vec<CommandReference>,
}

/// A positional argument or option of a command in the CLI reference.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArgumentReference {
    pub id: String,
    pub long: Option<String>,
    pub short: Option<char>,
    pub value_names: Vec<String>,
    pub required: bool,
    pub defaults: Vec<String>,
    /// The only values an option accepts, such as the identifiers of `--pre`.
    pub possible_values: Vec<String>,
    pub help: Option<String>,
}

/// Describe every command of the CLI for the generated documentation.
pub fn reference() -> CommandReference {
    let mut command = Cli::command();
    command.build();
    command_reference(&mut command, true)
}

/// Describes `command`; a global option, such as `--verbose`, only at the top, where it is
/// declared, and not again for each subcommand that clap copies it into.
fn command_reference(command: &mut clap::Command, top: bool) -> CommandReference {
    let usage = command.render_usage().to_string();
    let usage = usage.strip_prefix("Usage: ").unwrap_or(&usage).to_owned();
    let (arguments, options) = command
        .get_arguments()
        .filter(|argument| {
            !matches!(
                argument.get_action(),
                ArgAction::Help | ArgAction::HelpShort | ArgAction::HelpLong
            ) && (top || !argument.is_global_set())
        })
        .map(argument_reference)
        .partition(|argument| argument.long.is_none() && argument.short.is_none());
    CommandReference {
        name: command
            .get_bin_name()
            .unwrap_or(command.get_name())
            .to_owned(),
        about: command.get_about().map(ToString::to_string),
        usage,
        arguments,
        options,
        subcommands: command
            .get_subcommands_mut()
            .filter(|subcommand| !subcommand.is_hide_set() && subcommand.get_name() != "help")
            .map(|subcommand| command_reference(subcommand, false))
            .collect(),
    }
}

fn argument_reference(argument: &clap::Arg) -> ArgumentReference {
    let takes_value = argument
        .get_num_args()
        .is_some_and(|range| range.takes_values());
    ArgumentReference {
        id: argument.get_id().to_string(),
        long: argument.get_long().map(ToOwned::to_owned),
        short: argument.get_short(),
        value_names: if takes_value {
            argument
                .get_value_names()
                .map(|names| names.iter().map(ToString::to_string).collect())
                .unwrap_or_else(|| vec![argument.get_id().to_string().to_uppercase()])
        } else {
            Vec::new()
        },
        required: argument.is_required_set(),
        defaults: argument
            .get_default_values()
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect(),
        possible_values: if takes_value {
            argument
                .get_possible_values()
                .iter()
                .filter(|value| !value.is_hide_set())
                .map(|value| value.get_name().to_owned())
                .collect()
        } else {
            Vec::new()
        },
        help: argument.get_help().map(ToString::to_string),
    }
}
