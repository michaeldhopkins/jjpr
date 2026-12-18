use clap::{Parser, Subcommand};

use crate::config::ReconcileStrategy;
use crate::forge::types::{MergeMethod, ReviewerScope};

#[derive(Parser)]
#[command(name = "jjpr")]
#[command(about = "Manage stacked pull requests in Jujutsu repositories")]
#[command(version, disable_version_flag = true)]
#[command(long_about = "\
Manage stacked pull requests in Jujutsu repositories.

Each jj bookmark becomes one pull request. A \"stack\" is a chain of bookmarks \
that jjpr discovers by walking parent commits from your bookmarks toward trunk. \
Commits without bookmarks are folded into the nearest bookmarked ancestor's PR.

Run with no arguments to see your stacks and their PR/MR status (read-only):

    $ jjpr
      auth (1 change, #42 open, needs push)
      profile (2 changes, #41 draft, synced)

Use `jjpr submit` to push bookmarks, create/update PRs, and add stack \
navigation comments. Use `jjpr merge` to land them from the bottom up.")]
pub struct Cli {
    /// Print version
    #[arg(short = 'v', short_alias = 'V', long = "version", action = clap::ArgAction::Version)]
    pub version: (),

    #[command(subcommand)]
    pub command: Option<Commands>,

    /// Preview changes without executing
    #[arg(long, global = true)]
    pub dry_run: bool,

    /// Skip fetching remotes before operating
    #[arg(long, global = true)]
    pub no_fetch: bool,

    #[command(flatten)]
    pub diagnostics: Diagnostics,
}

/// Flags that change what jjpr reports about itself, not what it does. A struct of their own
/// keeps `Cli` within clippy's limit on bools.
#[derive(clap::Args)]
pub struct Diagnostics {
    /// Print each jj call and forge request to stderr, with how long it took
    #[arg(long, global = true)]
    pub verbose: bool,
}

#[derive(Subcommand)]
pub enum Commands {
    /// Push bookmarks and create/update pull requests for a stack
    #[command(long_about = "\
Push bookmarks and create/update pull requests for a stack.

Each bookmark in the stack gets its own PR. Commits between two bookmarks \
are grouped into the upper bookmark's PR. If you have 6 commits but only \
one bookmark, you get one PR containing all 6 commits.

When no bookmark is specified, jjpr infers the target from your working \
copy: it finds which stack overlaps with `trunk()..@` and submits up to \
the topmost bookmark. Your working copy must be at or below a bookmarked \
commit (an empty commit above the stack won't match any bookmark).

Each PR receives a stack navigation comment showing its position:

    This PR is part of a stack:
    1. `profile` <-- this PR
    2. `auth`

Submit is idempotent. Run it after rebasing, editing commits, or \
restacking to push updates, fix PR base branches, and sync descriptions.

Foreign base detection: if your stack builds on a coworker's remote \
branch, jjpr targets your bottom PR at their branch instead of main. \
Use --base to override this when the coworker hasn't pushed yet.

Examples:
    jjpr submit              # submit the stack under your working copy
    jjpr submit auth         # submit the stack ending at bookmark 'auth'
    jjpr submit --draft      # create new PRs as drafts
    jjpr submit --reviewer alice,bob  # request reviewers on all PRs
    jjpr submit --dry-run    # preview what would happen

Reviewer requests are idempotent. Re-running with --reviewer only \
affects PRs where the reviewer isn't already requested.")]
    Submit {
        /// Bookmark to submit (inferred from working copy if omitted)
        bookmark: Option<String>,

        /// Reviewers to request (comma-separated). Scope controlled by
        /// --reviewer-scope; default is the bottom-most live PR.
        #[arg(long, value_delimiter = ',')]
        reviewer: Vec<String>,

        /// Which PRs in the stack receive reviewer requests:
        /// `bottom` (default) only the bottommost live PR;
        /// `leaf` only the topmost; `all` every PR.
        #[arg(long, value_enum, default_value_t = ReviewerScope::Bottom)]
        reviewer_scope: ReviewerScope,

        /// Git remote name
        #[arg(long)]
        remote: Option<String>,

        /// Create new PRs as drafts
        #[arg(long)]
        draft: bool,

        /// Mark existing draft PRs as ready for review
        #[arg(long, conflicts_with = "draft")]
        ready: bool,

        /// Base branch for the bottom of the stack
        ///
        /// Auto-detected from remote bookmarks if omitted. When your stack
        /// builds on a coworker's branch, jjpr targets that branch automatically.
        /// Use this flag to override (e.g., when the branch isn't pushed yet).
        #[arg(long)]
        base: Option<String>,
    },
    /// Show stack status with CI, review, and mergeability details
    #[command(visible_alias = "st")]
    #[command(long_about = "\
Show your stacks with detailed CI, review, and mergeability status.

By default, scopes to the stack containing your working copy (matches \
`submit`/`merge`/`watch`). Pass a bookmark to scope to a specific stack, \
or `--all` to see every local stack.

Bare `jjpr` is shorthand for `jjpr status` with no arguments.

Example output:
    $ jjpr status
      auth (1 change, #42 open, synced)
        ✓ mergeable  ✓ CI passing  ✓ 1/1 approvals
        next: ready to merge (jjpr merge, or jjpr watch will merge it)
      profile (2 changes, #43 open, needs push)
        ✗ CI pending  ✗ 0/1 approvals
        next: one more review required")]
    Status {
        /// Bookmark to scope to (inferred from working copy if omitted)
        bookmark: Option<String>,

        /// Show every local stack instead of just the current one
        #[arg(long, conflicts_with = "bookmark")]
        all: bool,
    },
    /// Merge a stack of PRs from the bottom up
    #[command(long_about = "\
Merge a stack of PRs from the bottom up.

Merges the bottommost mergeable PR, fetches the updated default branch, \
syncs the remaining stack (rebase by default, or merge commits with \
--reconcile-strategy merge), pushes, retargets the next PR's base, \
and repeats until blocked or done.

Before merging each PR, jjpr checks:
  - PR is not a draft
  - CI checks pass (skip with --no-ci-check)
  - Required approvals met (override with --required-approvals)
  - No changes requested
  - No merge conflicts

Idempotent. Re-run after CI passes or reviews are approved to continue.

Examples:
    jjpr merge                        # merge from the bottom up
    jjpr merge --merge-method rebase  # use rebase instead of squash
    jjpr merge --no-ci-check          # merge even if CI is pending
    jjpr merge --dry-run              # preview what would happen")]
    Merge {
        /// Bookmark to merge (inferred from working copy if omitted)
        bookmark: Option<String>,

        /// Merge method (overrides config file)
        #[arg(long, value_enum)]
        merge_method: Option<MergeMethod>,

        /// Required approvals before merging (overrides config file)
        #[arg(long)]
        required_approvals: Option<u32>,

        /// Skip CI check requirement
        #[arg(long)]
        no_ci_check: bool,

        /// Git remote name
        #[arg(long)]
        remote: Option<String>,

        /// Base branch for the bottom of the stack
        ///
        /// Auto-detected from remote bookmarks if omitted. When your stack
        /// builds on a coworker's branch, jjpr targets that branch automatically.
        /// Use this flag to override (e.g., when the branch isn't pushed yet).
        #[arg(long)]
        base: Option<String>,

        /// How to sync the remaining stack after each merge (overrides config file)
        ///
        /// "rebase" (default): rebases downstream commits onto the new base.
        /// "merge": creates merge commits on downstream branches.
        #[arg(long, value_enum)]
        reconcile_strategy: Option<ReconcileStrategy>,

        /// Deprecated: use `jjpr watch` instead
        #[arg(long, hide = true)]
        watch: bool,

        /// Timeout in minutes for --watch mode
        #[arg(long, value_name = "MINUTES", requires = "watch", hide = true)]
        timeout: Option<u64>,

        /// Mark draft PRs as ready before merging
        #[arg(long)]
        ready: bool,
    },
    /// Watch your stack and auto-manage PRs from draft to merge
    #[command(long_about = "\
Watch your stack and auto-manage PRs from draft through merge.

jjpr watch is an always-on assistant for your stack. It runs in a loop, \
polling every 30 seconds, and handles the full PR lifecycle:

  1. Creates draft PRs for bookmarks that don't have PRs yet
  2. Marks draft PRs as ready when CI passes
  3. Merges ready PRs (bottom-up) when approved and mergeable
  4. Syncs the remaining stack after each merge

If a PR needs review approval but has no reviewers, watch will tell you.

Stack comments (showing position in the stack) are added automatically when \
the stack has 2 or more PRs. A single-PR stack looks like a normal PR.

Press Ctrl+C to exit. Use --timeout to set a maximum watch duration.

--dry-run is not supported with watch; the loop is always live. Use \
`jjpr submit --dry-run` for a one-shot preview.

Examples:
    jjpr watch                          # watch the stack under your working copy
    jjpr watch auth                     # watch the stack ending at bookmark 'auth'
    jjpr watch --timeout 60             # stop after 60 minutes
    jjpr watch --no-ci-check            # merge without waiting for CI")]
    Watch {
        /// Bookmark to watch (inferred from working copy if omitted)
        bookmark: Option<String>,

        /// Reviewers to request (comma-separated). Watch will request on
        /// the segment selected by --reviewer-scope. As the stack drains,
        /// the next iteration's bottom (or leaf) gets the request.
        #[arg(long, value_delimiter = ',')]
        reviewer: Vec<String>,

        /// Which PRs in the stack receive reviewer requests:
        /// `bottom` (default) only the bottommost live PR;
        /// `leaf` only the topmost; `all` every PR.
        #[arg(long, value_enum, default_value_t = ReviewerScope::Bottom)]
        reviewer_scope: ReviewerScope,

        /// Create new PRs as ready instead of drafts (skips the
        /// draft-then-promote step). Useful when CI is fast and you
        /// don't need a hold-back-from-review window.
        #[arg(long)]
        ready: bool,

        /// Git remote name
        #[arg(long)]
        remote: Option<String>,

        /// Base branch for the bottom of the stack
        #[arg(long)]
        base: Option<String>,

        /// Merge method (overrides config file)
        #[arg(long, value_enum)]
        merge_method: Option<MergeMethod>,

        /// Required approvals before merging (overrides config file)
        #[arg(long)]
        required_approvals: Option<u32>,

        /// Skip CI check requirement
        #[arg(long)]
        no_ci_check: bool,

        /// How to sync the remaining stack after each merge (overrides config file)
        #[arg(long, value_enum)]
        reconcile_strategy: Option<ReconcileStrategy>,

        /// Timeout in minutes (default: no timeout)
        #[arg(long, value_name = "MINUTES")]
        timeout: Option<u64>,
    },
    /// Check out a pull request by number or URL
    #[command(long_about = crate::checkout::LONG_ABOUT)]
    Checkout {
        /// Pull request number or URL
        pr: String,
        /// Local bookmark name override (defaults to branch name for same-repo PRs, or `pr-<N>` for forks)
        #[arg(long)]
        bookmark: Option<String>,
        /// Git remote name
        #[arg(long)]
        remote: Option<String>,
    },
    /// Take back the last jjpr command: the local repo and what it changed on the forge
    #[command(after_help = "\
Examples:
  jjpr undo --dry-run    What it would take back, and anything in the way
  jjpr undo              Take back the last jjpr command, or change nothing and say why
  jjpr undo --force      The same, also closing the PRs the command opened
  jjpr undo --list       The commands it can take back, newest first
  jjpr redo              Put back what the last undo took back")]
    Undo {
        /// Also close PRs it opened, and write over what others changed since. Undo lists each of these first; it never changes anything else
        #[arg(long)]
        force: bool,

        /// List the recorded commands instead
        #[arg(long)]
        list: bool,
    },
    /// Put back the last command `jjpr undo` took back
    #[command(after_help = "\
Examples:
  jjpr redo --dry-run    What it would put back, and anything in the way
  jjpr redo              Put back what the last undo took back
  jjpr undo              Take it back again")]
    Redo {
        /// Write over what others changed since the undo. Redo lists each of these first; it never changes anything else
        #[arg(long)]
        force: bool,
    },
    /// Manage forge authentication
    #[command(long_about = "\
Manage forge authentication.

jjpr authenticates via token environment variables or CLI credential stores:

  GitHub:          GITHUB_TOKEN or GH_TOKEN (fallback: `gh auth login`)
  GitLab:          GITLAB_TOKEN            (fallback: `glab auth login`)
  Forgejo/Codeberg: FORGEJO_TOKEN

Use `jjpr auth test` to verify credentials, `jjpr auth setup` for full \
setup instructions.")]
    Auth {
        #[command(subcommand)]
        command: AuthCommands,
    },
    /// Manage jjpr configuration
    #[command(long_about = "\
Manage jjpr configuration.

jjpr uses an optional TOML config file for merge settings. Global config \
lives at ~/.config/jjpr/config.toml (or $XDG_CONFIG_HOME/jjpr/config.toml).

A repo-local config at .jj/jjpr.toml overrides global settings, which \
is useful for setting forge type and token env var for self-hosted instances.

Use `jjpr config init` to create the global config with defaults, or \
`jjpr config init --repo` for repo-local config. CLI flags always override \
config file values.")]
    Config {
        #[command(subcommand)]
        command: ConfigCommands,
    },
}

#[derive(Subcommand)]
pub enum AuthCommands {
    /// Test forge authentication and show the authenticated user
    Test {
        /// Git remote name (required when the repo has more than one forge remote)
        #[arg(long)]
        remote: Option<String>,
    },
    /// Show authentication setup instructions for the detected forge
    Setup {
        /// Git remote name (required when the repo has more than one forge remote)
        #[arg(long)]
        remote: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum ConfigCommands {
    /// Create a default config file at ~/.config/jjpr/config.toml
    Init {
        /// Create repo-local config at .jj/jjpr.toml instead of global config
        #[arg(long)]
        repo: bool,
    },
}
