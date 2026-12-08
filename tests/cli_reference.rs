use presswerk::cli::{CommandReference, reference};

fn subcommand<'a>(reference: &'a CommandReference, name: &str) -> &'a CommandReference {
    reference
        .subcommands
        .iter()
        .find(|command| command.name == name)
        .unwrap_or_else(|| panic!("missing subcommand {name}"))
}

#[test]
fn reference_lists_every_command_with_its_usage() {
    let reference = reference();

    assert_eq!(reference.name, "presswerk");
    assert_eq!(reference.usage, "presswerk [OPTIONS] [COMMAND]");
    let verbose = &reference.options[0];
    assert_eq!(verbose.long.as_deref(), Some("verbose"));
    assert_eq!(verbose.short, Some('v'));
    assert!(verbose.value_names.is_empty());
    let names: Vec<_> = reference
        .subcommands
        .iter()
        .map(|command| command.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "presswerk plan",
            "presswerk prepare",
            "presswerk publish",
            "presswerk version"
        ]
    );
    let version = subcommand(&reference, "presswerk version");
    let describe = subcommand(version, "presswerk version describe");
    assert_eq!(
        describe.usage,
        "presswerk version describe [OPTIONS] [REVISION]"
    );
    assert_eq!(describe.arguments[0].defaults, ["HEAD"]);
    let format = describe
        .options
        .iter()
        .find(|option| option.long.as_deref() == Some("format"))
        .unwrap();
    assert_eq!(format.defaults, ["semver"]);
    assert_eq!(
        subcommand(&reference, "presswerk publish").usage,
        "presswerk publish [OPTIONS] [REVISION]"
    );
}

#[test]
fn reference_describes_arguments_and_options() {
    let reference = reference();

    let publish = subcommand(&reference, "presswerk publish");
    let revision = &publish.arguments[0];
    assert_eq!(revision.id, "revision");
    assert_eq!(revision.value_names, ["REVISION"]);
    assert_eq!(revision.defaults, ["HEAD"]);
    assert!(!revision.required);

    let fail_fast = &publish.options[0];
    assert_eq!(fail_fast.long.as_deref(), Some("fail-fast"));
    assert!(fail_fast.value_names.is_empty());
    assert!(!fail_fast.required);

    let jobs = &publish.options[1];
    assert_eq!(jobs.long.as_deref(), Some("jobs"));
    assert_eq!(jobs.value_names, ["N"]);
    assert_eq!(jobs.defaults, ["8"]);
    assert!(jobs.help.as_deref().unwrap().contains("publisher nodes"));

    let prepare = subcommand(&reference, "presswerk prepare");
    assert!(prepare.arguments.is_empty());
    let pre = &prepare.options[0];
    assert_eq!(pre.long.as_deref(), Some("pre"));
    assert_eq!(pre.value_names, ["ID"]);
    assert_eq!(pre.possible_values, ["alpha", "beta", "rc"]);
    assert!(jobs.possible_values.is_empty());
    let trust = &prepare.options[1];
    assert_eq!(trust.long.as_deref(), Some("trust-predecessor"));
    assert_eq!(trust.value_names, ["TAG=SHA"]);
    assert!(
        trust
            .help
            .as_deref()
            .unwrap()
            .starts_with("Trust one exact")
    );
}

#[test]
fn reference_omits_help_but_keeps_version() {
    let reference = reference();

    let longs: Vec<_> = reference
        .options
        .iter()
        .filter_map(|option| option.long.as_deref())
        .collect();
    assert_eq!(longs, ["verbose", "version"]);
    let plan: Vec<_> = subcommand(&reference, "presswerk plan")
        .options
        .iter()
        .filter_map(|option| option.long.as_deref())
        .collect();
    assert_eq!(
        plan,
        ["pre", "trust-predecessor"],
        "plan has no help option, and the global --verbose only at the top"
    );
}

#[test]
fn reference_lists_a_global_option_only_at_the_top() {
    fn assert_no_verbose(command: &CommandReference) {
        for subcommand in &command.subcommands {
            assert!(
                subcommand
                    .options
                    .iter()
                    .all(|option| option.long.as_deref() != Some("verbose")),
                "{} lists the global --verbose",
                subcommand.name
            );
            assert_no_verbose(subcommand);
        }
    }

    let reference = reference();
    assert!(
        reference
            .options
            .iter()
            .any(|option| option.long.as_deref() == Some("verbose"))
    );
    assert_no_verbose(&reference);
}
