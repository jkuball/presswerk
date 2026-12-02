# What publishers with aliases share, such as OCI tags or npm dist-tags that follow a line of
# versions. The leading underscore keeps import-tree from loading this file as a flake module; the
# type modules import it.
{ lib }:
{
  # The rule every alias follows, for option descriptions.
  rule = "An alias may use `{major}`, `{minor}`, and `{patch}`, but not `{version}`. It moves only to a higher final version than the one it points to, so `{major}` stays within its major version.";

  # How aliases behave under `publish --impure`, for option descriptions.
  impureRule = "Under `presswerk publish --impure`, a pre-release moves the aliases too, still only forward, and an alias that uses `{major}`, `{minor}`, or `{patch}` fails the run; an alias may use the `{var.<key>}` placeholders of `--var`.";

  # An impure-only declaration must not declare aliases that follow part of the version, which
  # `publish --impure` refuses.
  impureAssertion = { address, aliases, impure }: {
    assertion = !impure || !lib.any (alias: lib.any (part: lib.hasInfix part alias) [ "{major}" "{minor}" "{patch}" ]) aliases;
    message = "publishers.${address}.aliases must not use {major}, {minor}, or {patch} in a declaration with impure = true: publish --impure never moves an alias that follows part of the version";
  };

  # Rejects alias templates that name a single version; `hint` says where those belong instead.
  assertion = { address, aliases, hint }: {
    assertion = !lib.any (lib.hasInfix "{version}") aliases;
    message = "publishers.${address}.aliases must not contain {version}, which names a single version; ${hint}";
  };
}
